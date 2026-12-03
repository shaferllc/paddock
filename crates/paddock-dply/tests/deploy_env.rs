//! `$DPLY_TOKEN` must never be sent to a host that only a committed file named.
//! Its own test binary, because it sets a process-wide environment variable.

mod common;

use common::{home_with_token, serve};
use paddock_core::deploy::provider::Provider;
use paddock_core::deploy::Target;
use paddock_dply::deploy::open;

#[test]
fn env_token_goes_only_to_the_users_own_host() {
    std::env::remove_var("DPLY_HOST");
    std::env::set_var("DPLY_TOKEN", "env_TOKEN_must_stay_home_123");
    let fake = serve(|_| (200, r#"{"data":{"operator":{"name":"Tom"}}}"#.into()));

    // The user's default host is somewhere else; paddock.toml names the fake.
    let home = home_with_token("envtok", "https://dply.io", "stored_for_dply_io_123");
    let t = Target {
        name: "p".into(),
        provider: "dply".into(),
        remote: "s".into(),
        branch: None,
        host: Some(fake.base.clone()),
    };
    let p = open(&t, None, Some(home)).unwrap();
    assert!(!p.authenticated(), "no token was stored for that host");
    assert!(p.whoami().is_err());
    assert!(
        fake.requests().is_empty(),
        "nothing may be sent without a token for this host"
    );

    // A token the user stored for that exact host is used, and it is the stored
    // one, not the environment's.
    let home = home_with_token("envtok2", &fake.base, "stored_for_fake_host_123");
    // ...while the user's own default host is a different one.
    paddock_dply::ConfigStore::new(Some(home.clone()))
        .set_host(
            "https://dply.io",
            "x_stored_default_123",
            serde_json::Value::Null,
            true,
        )
        .unwrap();
    let p = open(&t, None, Some(home)).unwrap();
    assert_eq!(p.whoami().unwrap(), "Tom");
    assert_eq!(
        fake.requests()[0].auth.as_deref(),
        Some("Bearer stored_for_fake_host_123")
    );

    // The user's own host (here, the stored default) does honour the variable.
    let home = home_with_token("envtok3", &fake.base, "stored_for_fake_host_123");
    let mut own = t.clone();
    own.host = None;
    let p = open(&own, None, Some(home)).unwrap();
    p.whoami().unwrap();
    assert_eq!(
        fake.requests()[1].auth.as_deref(),
        Some("Bearer env_TOKEN_must_stay_home_123")
    );
}
