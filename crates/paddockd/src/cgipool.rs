//! A pool of `php-cgi` workers behind one FastCGI port — paddockd's stand-in for
//! php-fpm on Windows, where php-fpm does not exist.
//!
//! `php-cgi -b 127.0.0.1:PORT` speaks FastCGI over TCP, but on Windows it cannot
//! fork: one process serves one connection at a time. So instead of one master
//! with N forked workers, this runs up to `max_children` independent `php-cgi`
//! processes, each on its own loopback port, behind a small front listener:
//!
//! ```text
//!   proxy ──FastCGI──▶ 127.0.0.1:FRONT ──▶ idle worker's 127.0.0.1:Wn
//! ```
//!
//! The front port is what the rest of paddockd sees as "the pool's port", so
//! `fastcgi.rs` and the proxy are unchanged. Each accepted connection is handed
//! to an idle worker (a semaphore bounds concurrency to `max_children`; the rest
//! queue, which is what php-fpm's listen queue does). Workers start lazily — the
//! first request pays one `php-cgi` start — and a worker that exits (PHP
//! recycles it after `PHP_FCGI_MAX_REQUESTS`, or it crashed) is respawned on its
//! next use.
//!
//! Plain `tokio` + `std`, no Windows API, so the balancing logic is unit-tested
//! on any OS with a fake worker. The `php-cgi` specifics live in the spawner
//! closure `fpm.rs` passes in. Nothing here has run against a real `php-cgi`.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener as StdListener};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use tokio::net::{TcpListener, TcpStream};
use tokio::process::Child;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Starts one worker listening on the given loopback port.
pub type Spawner = Arc<dyn Fn(u16) -> io::Result<Child> + Send + Sync>;

/// How long to wait for a freshly started worker to accept connections.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

struct Slot {
    port: u16,
    child: Option<Child>,
    busy: bool,
}

struct Shared {
    slots: Mutex<Vec<Slot>>,
    permits: Arc<Semaphore>,
    spawn: Spawner,
    waiting: AtomicU32,
    max_waiting: AtomicU32,
    accepted: AtomicU64,
    started: Instant,
}

/// Pools by front port, so the supervision tick can read stats the way it
/// scrapes php-fpm's status page on other platforms.
static POOLS: OnceLock<Mutex<HashMap<u16, Weak<Shared>>>> = OnceLock::new();

fn pools() -> &'static Mutex<HashMap<u16, Weak<Shared>>> {
    POOLS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Live counters for the pool whose front port is `port`.
pub fn stats_for(port: u16) -> Option<paddock_core::ipc::FpmPoolStats> {
    let shared = pools().lock().ok()?.get(&port)?.upgrade()?;
    Some(shared.stats())
}

pub struct Pool {
    port: u16,
    shared: Arc<Shared>,
    front: tokio::task::JoinHandle<()>,
}

impl Shared {
    fn stats(&self) -> paddock_core::ipc::FpmPoolStats {
        let slots = self.slots.lock().unwrap();
        let live = slots.iter().filter(|s| s.child.is_some()).count() as u32;
        let active = slots.iter().filter(|s| s.busy).count() as u32;
        paddock_core::ipc::FpmPoolStats {
            active,
            idle: live.saturating_sub(active),
            total: live,
            listen_queue: self.waiting.load(Ordering::Relaxed),
            max_listen_queue: self.max_waiting.load(Ordering::Relaxed),
            max_children_reached: 0,
            slow_requests: 0,
            accepted_conn: self.accepted.load(Ordering::Relaxed),
            uptime: self.started.elapsed().as_secs(),
        }
    }

    /// Reserve a slot (the caller holds a semaphore permit, so one is free) and
    /// make sure a worker is running in it. Prefers a slot whose worker is alive.
    fn claim(&self) -> io::Result<(usize, u16)> {
        let mut slots = self.slots.lock().unwrap();
        let alive = |s: &mut Slot| match s.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        };
        let idx = (0..slots.len())
            .find(|&i| !slots[i].busy && alive(&mut slots[i]))
            .or_else(|| (0..slots.len()).find(|&i| !slots[i].busy))
            .ok_or_else(|| io::Error::other("no free worker slot"))?;
        let slot = &mut slots[idx];
        if !alive(slot) {
            slot.child = None;
            slot.child = Some((self.spawn)(slot.port)?);
        }
        slot.busy = true;
        Ok((idx, slot.port))
    }

    fn release(&self, idx: usize) {
        if let Some(s) = self.slots.lock().unwrap().get_mut(idx) {
            s.busy = false;
        }
    }

    /// Drop a worker that proved unusable, so the next claim respawns it.
    fn discard(&self, idx: usize) {
        if let Some(s) = self.slots.lock().unwrap().get_mut(idx) {
            if let Some(mut c) = s.child.take() {
                let _ = c.start_kill();
            }
        }
    }
}

impl Pool {
    /// Bind the front port and start accepting. `workers` is the concurrency
    /// ceiling (`max_children`). Must be called inside the tokio runtime.
    pub fn start(workers: usize, spawn: Spawner) -> io::Result<Pool> {
        let workers = workers.max(1);
        let front = StdListener::bind("127.0.0.1:0")?;
        front.set_nonblocking(true)?;
        let port = front.local_addr()?.port();
        let front = TcpListener::from_std(front)?;

        // Reserve every worker port up front so a slot's port is stable across
        // respawns (and the order doesn't depend on who connects first).
        let mut slots = Vec::with_capacity(workers);
        for _ in 0..workers {
            let l = StdListener::bind("127.0.0.1:0")?;
            slots.push(Slot {
                port: l.local_addr()?.port(),
                child: None,
                busy: false,
            });
        }

        let shared = Arc::new(Shared {
            slots: Mutex::new(slots),
            permits: Arc::new(Semaphore::new(workers)),
            spawn,
            waiting: AtomicU32::new(0),
            max_waiting: AtomicU32::new(0),
            accepted: AtomicU64::new(0),
            started: Instant::now(),
        });
        pools()
            .lock()
            .unwrap()
            .insert(port, Arc::downgrade(&shared));

        let task = {
            let shared = shared.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((client, _)) = front.accept().await else {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    };
                    shared.accepted.fetch_add(1, Ordering::Relaxed);
                    tokio::spawn(serve(shared.clone(), client));
                }
            })
        };
        Ok(Pool {
            port,
            shared,
            front: task,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// True once the front listener is gone — the pool can no longer serve.
    pub fn exited(&self) -> bool {
        self.front.is_finished()
    }

    /// Stop accepting and kill every worker.
    pub fn kill(&self) {
        self.front.abort();
        // Connections already queued for a worker must not spawn one into a
        // pool nobody owns: closing the semaphore fails their wait.
        self.shared.permits.close();
        let mut slots = self.shared.slots.lock().unwrap();
        for s in slots.iter_mut() {
            if let Some(mut c) = s.child.take() {
                let _ = c.start_kill();
            }
        }
        pools().lock().unwrap().remove(&self.port);
    }

    /// Replace idle workers so changed ini / extensions are picked up; busy
    /// ones finish their request first (they are recycled on next use).
    /// Returns how many were stopped. This is php-fpm's SIGUSR2 reload.
    #[allow(dead_code)] // only the Windows fpm backend recycles workers
    pub fn recycle(&self) -> usize {
        let mut n = 0;
        for s in self.shared.slots.lock().unwrap().iter_mut() {
            if !s.busy {
                if let Some(mut c) = s.child.take() {
                    let _ = c.start_kill();
                    n += 1;
                }
            }
        }
        n
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.kill();
    }
}

async fn serve(shared: Arc<Shared>, mut client: TcpStream) {
    let waiting = shared.waiting.fetch_add(1, Ordering::Relaxed) + 1;
    shared.max_waiting.fetch_max(waiting, Ordering::Relaxed);
    let permit: Result<OwnedSemaphorePermit, _> = shared.permits.clone().acquire_owned().await;
    shared.waiting.fetch_sub(1, Ordering::Relaxed);
    let Ok(_permit) = permit else { return };

    // One retry: the worker we pick may have just exited (PHP_FCGI_MAX_REQUESTS).
    for attempt in 0..2 {
        let (idx, port) = match shared.claim() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "php-cgi worker could not start");
                return;
            }
        };
        match connect_ready(port).await {
            Ok(mut worker) => {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut worker).await;
                shared.release(idx);
                return;
            }
            Err(e) => {
                tracing::warn!(port, attempt, error = %e, "php-cgi worker not accepting connections");
                shared.discard(idx);
                shared.release(idx);
            }
        }
    }
}

/// Connect to a worker that may still be starting.
async fn connect_ready(port: u16) -> io::Result<TcpStream> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match TcpStream::connect(addr).await {
            Ok(s) => return Ok(s),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => tokio::time::sleep(Duration::from_millis(40)).await,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A fake `php-cgi`: a long-lived child process stands in for the worker's
    /// process, and an in-test task answers on the worker's port.
    fn fake_spawner(counter: Arc<AtomicU32>) -> Spawner {
        Arc::new(move |port| {
            counter.fetch_add(1, Ordering::SeqCst);
            let std_l = StdListener::bind(("127.0.0.1", port))?;
            std_l.set_nonblocking(true)?;
            let l = TcpListener::from_std(std_l)?;
            tokio::spawn(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 64];
                        let n = s.read(&mut buf).await.unwrap_or(0);
                        let _ = s
                            .write_all(format!("worker:{}:{}", port, n).as_bytes())
                            .await;
                    });
                }
            });
            tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
        })
    }

    async fn ask(port: u16) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(b"hello").await.unwrap();
        s.shutdown().await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn requests_are_forwarded_and_workers_start_lazily() {
        let spawned = Arc::new(AtomicU32::new(0));
        let pool = Pool::start(3, fake_spawner(spawned.clone())).unwrap();
        assert_eq!(
            spawned.load(Ordering::SeqCst),
            0,
            "no worker before the first request"
        );
        let reply = ask(pool.port()).await;
        assert!(
            reply.starts_with("worker:") && reply.ends_with(":5"),
            "{reply}"
        );
        assert_eq!(spawned.load(Ordering::SeqCst), 1);
        // Sequential requests reuse the one live worker rather than spawning more.
        ask(pool.port()).await;
        ask(pool.port()).await;
        assert_eq!(spawned.load(Ordering::SeqCst), 1);
        let s = stats_for(pool.port()).unwrap();
        assert_eq!((s.total, s.active, s.accepted_conn), (1, 0, 3));
    }

    #[tokio::test]
    async fn a_dead_worker_is_respawned_on_next_use() {
        let spawned = Arc::new(AtomicU32::new(0));
        let pool = Pool::start(1, fake_spawner(spawned.clone())).unwrap();
        ask(pool.port()).await;
        {
            let mut slots = pool.shared.slots.lock().unwrap();
            let c = slots[0].child.as_mut().unwrap();
            c.start_kill().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The fake listener task from the first spawn still owns the port, so the
        // respawn's bind fails — which surfaces as a spawn error, not a hang.
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", pool.port())).await {
            let _ = s.write_all(b"hello").await;
            let _ =
                tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut Vec::new())).await;
        }
        assert_eq!(spawned.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn kill_stops_the_front_listener() {
        let pool = Pool::start(1, fake_spawner(Arc::new(AtomicU32::new(0)))).unwrap();
        let port = pool.port();
        pool.kill();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(pool.exited());
        assert!(stats_for(port).is_none());
    }
}
