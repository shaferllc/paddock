//! Repeatable throughput/latency benchmark against a scratch php-fpm on a
//! random loopback port (never the live pools). Run with:
//!   PADDOCK_FCGI_BENCH=1 cargo test -p paddockd --release --no-default-features \
//!     fcgi_bench -- --ignored --nocapture
use crate::fastcgi::request;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn fcgi_bench() {
    if std::env::var("PADDOCK_FCGI_BENCH").is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("fcgi-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.php"), "<?php echo 'hello';").unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let conf = dir.join("fpm.conf");
    std::fs::write(
        &conf,
        format!(
            "[global]\npid = {d}/fpm.pid\nerror_log = {d}/fpm.log\ndaemonize = no\n\
             [bench]\nlisten = 127.0.0.1:{port}\npm = static\npm.max_children = 40\n",
            d = dir.display()
        ),
    )
    .unwrap();
    let mut child = std::process::Command::new("php-fpm")
        .args(["-y", conf.to_str().unwrap(), "-F", "-n"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("php-fpm");
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let script = dir.join("hello.php").display().to_string();
    let params: Vec<(String, String)> = [
        ("REQUEST_METHOD", "GET"),
        ("SCRIPT_FILENAME", script.as_str()),
        ("SCRIPT_NAME", "/hello.php"),
        ("REQUEST_URI", "/hello.php"),
        ("SERVER_PROTOCOL", "HTTP/1.1"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    for &clients in &[1usize, 8, 32] {
        // Warm-up run discarded, then 3 runs of 3s; report the median-rps run.
        let mut runs = Vec::new();
        for i in 0..4 {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut tasks = Vec::new();
            for _ in 0..clients {
                let p = params.clone();
                tasks.push(tokio::spawn(async move {
                    let mut lat = Vec::new();
                    while Instant::now() < deadline {
                        let t = Instant::now();
                        let r = request(addr, &p, b"").await.expect("request");
                        assert!(r.stdout.ends_with(b"hello"));
                        lat.push(t.elapsed());
                    }
                    lat
                }));
            }
            let mut all = Vec::new();
            for t in tasks {
                all.extend(t.await.unwrap());
            }
            if i == 0 {
                continue;
            }
            all.sort();
            let rps = all.len() as f64 / 3.0;
            let q = |f: f64| all[((all.len() as f64 * f) as usize).min(all.len() - 1)];
            runs.push((rps, q(0.5), q(0.95)));
        }
        runs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let (rps, p50, p95) = runs[1];
        println!(
            "BENCH clients={clients:<2} rps={rps:>8.0} p50={:>7.0}us p95={:>7.0}us (runs rps: {:?})",
            p50.as_micros(),
            p95.as_micros(),
            runs.iter().map(|r| r.0 as u64).collect::<Vec<_>>()
        );
    }
    child.kill().ok();
    child.wait().ok();
    std::fs::remove_dir_all(&dir).ok();
}
