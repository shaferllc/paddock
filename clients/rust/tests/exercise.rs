// Posts one of everything; clients/test.sh points it at a capture server via DUMPS_PORT.
use paddock_client as p;
use std::time::Duration;

#[test]
fn exercise() {
    if std::env::var("PADDOCK_EXERCISE").as_deref() == Ok("log") {
        #[cfg(feature = "tracing")]
        {
            use tracing_subscriber::layer::SubscriberExt;
            let sub = tracing_subscriber::registry().with(p::TracingLayer);
            tracing::subscriber::with_default(sub, || tracing::warn!(target: "t", "remote slow 12 password=hunter2"));
        }
        #[cfg(not(feature = "tracing"))]
        p::log("warning", "remote slow 12 password=hunter2");
        p::flush();
        return;
    }
    p::dump!(vec![("a", 1)], "lbl", "green");
    {
        let _t = p::measure("work");
    }
    p::query("select * from users where id = ?", &["1"], Duration::from_millis(12));
    p::request("GET", "/hello?x=1", 201, Duration::from_micros(3500));
    p::install_panic_hook();
    let _ = std::panic::catch_unwind(|| panic!("boom"));
    #[cfg(feature = "tracing")]
    {
        use tracing_subscriber::layer::SubscriberExt;
        let sub = tracing_subscriber::registry().with(p::TracingLayer);
        tracing::subscriber::with_default(sub, || tracing::warn!(ms = 12, "slow"));
    }
    p::flush();
}
