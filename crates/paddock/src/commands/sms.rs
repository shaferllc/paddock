//! `paddock sms` - read and test the local SMS catcher (`~/.paddock/sms`).
//!
//! The daemon writes one JSON file per captured message; these commands read
//! them directly, so they work (read-only) even with the daemon stopped.

use std::io::{Read, Write};
use std::net::TcpStream;

use anyhow::{Context, Result};
use paddock_core::sms::{self, SmsMessage};

use crate::cli::SmsCmd;

pub fn port() -> u16 {
    sms::port()
}

fn digits(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

fn matches(m: &SmsMessage, to: Option<&str>, contains: Option<&str>) -> bool {
    to.is_none_or(|t| {
        let t = digits(t);
        !t.is_empty() && digits(&m.to).ends_with(&t)
    }) && contains.is_none_or(|c| m.body.to_lowercase().contains(&c.to_lowercase()))
}

fn print_one(m: &SmsMessage, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(m)?);
        return Ok(());
    }
    println!("ID:     {}", m.id);
    println!("Via:    {}", m.provider);
    println!("To:     {}", m.to);
    println!("From:   {}", m.from);
    println!("Date:   {}", m.date);
    println!("Status: {}", m.status);
    if let Some(e) = &m.error_message {
        println!("Error:  {} ({})", e, m.error_code.unwrap_or(0));
    }
    for u in &m.media_urls {
        println!("Media:  {u}");
    }
    println!("\n{}", m.body);
    Ok(())
}

pub fn run(home: Option<&str>, cmd: Option<SmsCmd>, json: bool) -> Result<()> {
    let dir = paddock_core::paths::sms_dir(home)?;
    match cmd.unwrap_or(SmsCmd::List {
        to: None,
        limit: None,
    }) {
        SmsCmd::List { to, limit } => {
            let msgs: Vec<SmsMessage> = sms::load_all(&dir)
                .into_iter()
                .filter(|m| matches(m, to.as_deref(), None))
                .take(limit.unwrap_or(usize::MAX))
                .collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&msgs)?);
                return Ok(());
            }
            if msgs.is_empty() {
                println!(
                    "No captured SMS. Point your app at {} (see `paddock sms config`),\n\
                     or try `paddock sms send`.",
                    sms::base_url(port())
                );
                return Ok(());
            }
            println!("{:<18}  {:<10}  {:<16}  BODY", "ID", "VIA", "TO");
            for m in &msgs {
                let body: String = m.body.split_whitespace().collect::<Vec<_>>().join(" ");
                let body: String = body.chars().take(60).collect();
                let flag = if m.status == "failed" {
                    " [failed]"
                } else {
                    ""
                };
                println!(
                    "{:<18}  {:<10}  {:<16}  {}{}",
                    m.id, m.provider, m.to, body, flag
                );
            }
            Ok(())
        }
        SmsCmd::Show { id } => print_one(&sms::load_one(&dir, &id)?, json),
        SmsCmd::Latest { to } => {
            let m = sms::load_all(&dir)
                .into_iter()
                .find(|m| matches(m, to.as_deref(), None))
                .ok_or_else(|| anyhow::anyhow!("no captured SMS matches"))?;
            print_one(&m, json)
        }
        SmsCmd::Wait {
            to,
            contains,
            timeout,
            new,
        } => {
            let seen: std::collections::HashSet<String> = if new {
                sms::load_all(&dir).into_iter().map(|m| m.id).collect()
            } else {
                Default::default()
            };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                let found = sms::load_all(&dir).into_iter().find(|m| {
                    !seen.contains(&m.id) && matches(m, to.as_deref(), contains.as_deref())
                });
                if let Some(m) = found {
                    return print_one(&m, json);
                }
                if std::time::Instant::now() >= deadline {
                    anyhow::bail!("timed out after {timeout}s waiting for an SMS");
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        SmsCmd::Clear => {
            let n = sms::clear(&dir);
            if json {
                println!("{}", serde_json::json!({ "cleared": n }));
            } else {
                println!("Cleared {n} message(s).");
            }
            Ok(())
        }
        SmsCmd::Config => config(json),
        SmsCmd::FailNext { code, count } => {
            sms::set_fail_next(&dir, code, count.max(1))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "armed": true, "code": code, "count": count.max(1) })
                );
            } else {
                println!(
                    "The next {} message(s) will fail{}.",
                    count.max(1),
                    code.map(|c| format!(" with code {c}")).unwrap_or_default()
                );
            }
            Ok(())
        }
        SmsCmd::Send { to, from, body } => send(&to, &from, &body, json),
    }
}

fn config(json: bool) -> Result<()> {
    let port = port();
    let base = sms::base_url(port);
    let env = serde_json::json!({
        "PADDOCK_SMS_URL": base,
        "TWILIO_ACCOUNT_SID": "ACpaddock00000000000000000000000",
        "TWILIO_AUTH_TOKEN": "paddock",
        "TWILIO_FROM": "+15005550006",
        "VONAGE_KEY": "paddock",
        "VONAGE_SECRET": "paddock",
        "VONAGE_SMS_FROM": "Paddock",
    });
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "port": port,
                "base_url": base,
                "proxy_url": "http://sms.test",
                "endpoints": {
                    "twilio": format!("{base}/2010-04-01/Accounts/{{sid}}/Messages.json"),
                    "vonage": format!("{base}/sms/json"),
                    "vonage_messages": format!("{base}/v1/messages"),
                    "generic": format!("{base}/sms"),
                },
                "env": env,
                "fail_numbers": "recipients ending in 0000",
            }))?
        );
        return Ok(());
    }
    println!("SMS catcher: {base}  (also http://sms.test/ when the daemon proxy is set up)");
    println!("Any credentials are accepted and never stored.\n");
    println!("  Twilio REST      POST {base}/2010-04-01/Accounts/<sid>/Messages.json");
    println!("  Vonage SMS       POST {base}/sms/json");
    println!("  Vonage Messages  POST {base}/v1/messages");
    println!("  Generic          POST {base}/sms   {{\"to\":..,\"from\":..,\"body\":..}}\n");
    if let Some(obj) = env.as_object() {
        for (k, v) in obj {
            println!("{k}={}", v.as_str().unwrap_or(""));
        }
    }
    println!(
        "\nRecipients ending in 0000 always fail; `paddock sms fail-next` fails the next one."
    );
    println!(
        "`paddock wire <site> sms --apply` writes these into a Laravel .env. See docs/sms.md."
    );
    Ok(())
}

/// POST a message to the generic endpoint with a bare HTTP/1.1 request.
fn send(to: &str, from: &str, body: &str, json: bool) -> Result<()> {
    let port = port();
    let mut s = TcpStream::connect(("127.0.0.1", port)).with_context(|| {
        format!("no SMS catcher on 127.0.0.1:{port} - is paddockd running? (`paddock start`)")
    })?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    let payload = serde_json::json!({ "to": to, "from": from, "body": body }).to_string();
    write!(
        s,
        "POST /sms HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )?;
    let mut resp = String::new();
    s.read_to_string(&mut resp)?;
    let status = resp
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("0");
    let reply = resp.split("\r\n\r\n").nth(1).unwrap_or("").trim();
    if json {
        println!("{reply}");
    } else if status.starts_with('2') {
        println!("Sent test SMS to {to}. Run `paddock sms list` to see it.");
    } else {
        println!("Catcher replied {status}: {reply}");
    }
    if status.starts_with('2') {
        Ok(())
    } else {
        anyhow::bail!("the catcher rejected the message ({status})")
    }
}
