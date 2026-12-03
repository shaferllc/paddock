//! `paddock mail spam` — how spammy does a captured message look?
//!
//! Two engines. SpamAssassin, when it is installed, gives the real answer (run
//! offline with `-L`, so it never touches DNSBLs or Razor). Without it a small
//! built-in heuristic gives an *estimate*: it catches the mistakes a developer
//! makes in a template (no Date, HTML with no text part, a wall of links), not
//! the content scoring a real filter does. The report says which one ran.
//!
//! The message is only ever piped to a local process on stdin, and only when the
//! user asked for the score.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::mail::{self, Message};

/// Messages larger than this are not fed to a scorer.
const MAX_BYTES: usize = 5 * 1024 * 1024;
const SA_TIMEOUT: Duration = Duration::from_secs(30);
/// SpamAssassin's own default `required_score`.
const THRESHOLD: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Rule {
    pub name: String,
    pub points: f64,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Report {
    /// `spamassassin`, `spamc` or `builtin`.
    pub engine: String,
    /// True for the built-in heuristic: a rough guide, not a filter verdict.
    pub estimate: bool,
    pub score: f64,
    pub threshold: f64,
    pub spam: bool,
    pub rules: Vec<Rule>,
    /// Why SpamAssassin was not used, when it was not.
    pub note: Option<String>,
}

// ------------------------------------------------------------ built-in scorer

const SHORTENERS: &[&str] = &[
    "bit.ly",
    "t.co",
    "tinyurl.com",
    "goo.gl",
    "ow.ly",
    "is.gd",
    "buff.ly",
    "rebrand.ly",
    "cutt.ly",
    "tiny.cc",
    "shorturl.at",
];

fn header<'a>(m: &'a Message, name: &str) -> Option<&'a str> {
    m.headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The host part of an `http(s)` URL, lowercased, without userinfo or port.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn is_ip_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
}

/// Count `<img` tags.
fn count_images(html: &str) -> usize {
    html.to_ascii_lowercase().matches("<img").count()
}

/// Anchors whose visible text is itself a URL on a different host than the
/// `href` — the classic phishing tell, and an accident in badly built templates.
fn href_mismatches(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let mut n = 0;
    let mut from = 0;
    while let Some(i) = lower[from..].find("<a ") {
        let start = from + i;
        let Some(gt) = lower[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + gt];
        let body_start = start + gt + 1;
        let end = lower[body_start..]
            .find("</a")
            .map_or(lower.len(), |e| body_start + e);
        let text = html[body_start..end].trim();
        from = end.max(start + 1);

        let href = tag.to_ascii_lowercase().find("href=").and_then(|p| {
            let rest = &tag[p + 5..];
            let (q, rest) = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => (q, &rest[1..]),
                _ => (' ', rest),
            };
            rest.find(q).map(|e| rest[..e].to_string())
        });
        if let (Some(href), true) = (href, text.starts_with("http")) {
            let shown = text.split_whitespace().next().unwrap_or("");
            if let (Some(a), Some(b)) = (host_of(shown), host_of(&href)) {
                if a != b {
                    n += 1;
                }
            }
        }
    }
    n
}

fn letters_all_caps(s: &str) -> bool {
    let letters: Vec<char> = s.chars().filter(|c| c.is_alphabetic()).collect();
    letters.len() >= 6 && letters.iter().all(|c| c.is_uppercase())
}

/// Score a message with the built-in rules.
pub fn builtin(m: &Message) -> Report {
    let mut rules: Vec<Rule> = Vec::new();
    let mut hit = |name: &str, points: f64, description: &str| {
        rules.push(Rule {
            name: name.into(),
            points,
            description: description.into(),
        });
    };

    if header(m, "Date").is_none() {
        hit("MISSING_DATE", 1.0, "No Date: header");
    }
    if header(m, "Message-ID").is_none() {
        hit("MISSING_MID", 1.0, "No Message-ID: header");
    }
    if m.from.is_empty() {
        hit("MISSING_FROM", 1.5, "No From: address");
    }
    if m.subject.trim().is_empty() {
        hit("MISSING_SUBJECT", 1.0, "No subject");
    } else {
        if letters_all_caps(&m.subject) {
            hit("SUBJECT_ALL_CAPS", 1.5, "Subject is entirely upper case");
        }
        if m.subject.matches('!').count() >= 3 || m.subject.contains("$$") {
            hit(
                "SUBJECT_EXCESS_PUNCT",
                0.8,
                "Subject has repeated exclamation marks or `$$`",
            );
        }
    }
    if m.html.is_some() && m.text.is_none() {
        hit("HTML_ONLY", 1.0, "HTML body with no plain-text alternative");
    }
    if m.links.len() > 20 {
        hit(
            "MANY_LINKS",
            1.0,
            &format!("{} links in the message (more than 20)", m.links.len()),
        );
    }
    if let Some(html) = &m.html {
        let imgs = count_images(html);
        if imgs > 10 {
            hit(
                "MANY_IMAGES",
                0.8,
                &format!("{imgs} images in the message (more than 10)"),
            );
        }
        let words = mail::strip_tags(html).split_whitespace().count();
        if imgs > 0 && words < 15 && m.text.is_none() {
            hit("IMAGE_HEAVY", 1.5, "Mostly images with very little text");
        }
        let mismatches = href_mismatches(html);
        if mismatches > 0 {
            hit(
                "HREF_MISMATCH",
                2.0,
                &format!(
                    "{mismatches} link(s) whose text shows a different host than where they go"
                ),
            );
        }
    }
    let hosts: Vec<String> = m.links.iter().filter_map(|l| host_of(l)).collect();
    if let Some(s) = hosts.iter().find(|h| SHORTENERS.contains(&h.as_str())) {
        hit(
            "URL_SHORTENER",
            1.5,
            &format!("Link through the URL shortener {s}"),
        );
    }
    if hosts.iter().any(|h| is_ip_host(h)) {
        hit("IP_LINK", 1.5, "A link points at a bare IP address");
    }
    let bulk = header(m, "Precedence").is_some_and(|p| {
        matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "bulk" | "list" | "junk"
        )
    }) || header(m, "List-Id").is_some();
    if bulk && header(m, "List-Unsubscribe").is_none() {
        hit(
            "MISSING_UNSUBSCRIBE",
            1.0,
            "Bulk/list mail without a List-Unsubscribe: header",
        );
    }

    let score: f64 = (rules.iter().map(|r| r.points).sum::<f64>() * 10.0).round() / 10.0;
    Report {
        engine: "builtin".into(),
        estimate: true,
        score,
        threshold: THRESHOLD,
        spam: score >= THRESHOLD,
        rules,
        note: None,
    }
}

// --------------------------------------------------------------- SpamAssassin

/// Find `name` on PATH or in the usual Homebrew locations.
fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        dirs.push(PathBuf::from(extra));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// Parse SpamAssassin's text report (`spamassassin -t`, or `spamc -R`).
///
/// ```text
/// Content analysis details:   (1.1 points, 5.0 required)
///
///  pts rule name              description
/// ---- ---------------------- ----------------------------------
///  0.0 HTML_MESSAGE           BODY: HTML included in message
///  1.1 MISSING_MID            Missing Message-Id: header
/// ```
/// `spamc -R` starts with a `score/threshold` line and then the same table.
pub fn parse_sa_report(text: &str, engine: &str) -> Option<Report> {
    let mut score: Option<f64> = None;
    let mut threshold = THRESHOLD;
    for line in text.lines() {
        if let Some(i) = line.find("Content analysis details:") {
            let rest = &line[i..];
            if let (Some(a), Some(b)) = (rest.find('('), rest.find(" points")) {
                score = rest[a + 1..b].trim().parse().ok();
            }
            if let (Some(c), Some(d)) = (rest.find(", "), rest.find(" required")) {
                if c + 2 <= d {
                    threshold = rest[c + 2..d].trim().parse().unwrap_or(THRESHOLD);
                }
            }
            break;
        }
    }
    if score.is_none() {
        // spamc -R: first line is `score/threshold`.
        if let Some((a, b)) = text.lines().next().and_then(|l| l.trim().split_once('/')) {
            score = a.trim().parse().ok();
            threshold = b.trim().parse().unwrap_or(THRESHOLD);
        }
    }
    let score = score?;

    let mut rules: Vec<Rule> = Vec::new();
    let mut in_table = false;
    for line in text.lines() {
        if line.trim_start().starts_with("pts rule name") {
            in_table = true;
            continue;
        }
        if !in_table || line.trim_start().starts_with("----") {
            continue;
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let mut it = t.splitn(3, char::is_whitespace);
        let first = it.next().unwrap_or("");
        match first.parse::<f64>() {
            Ok(points) => {
                let name = it.next().unwrap_or("").to_string();
                if name.is_empty() {
                    continue;
                }
                rules.push(Rule {
                    name,
                    points,
                    description: it.next().unwrap_or("").trim().to_string(),
                });
            }
            // A wrapped description line belongs to the previous rule.
            Err(_) => {
                if let Some(last) = rules.last_mut() {
                    last.description.push(' ');
                    last.description.push_str(t);
                }
            }
        }
    }
    Some(Report {
        engine: engine.into(),
        estimate: false,
        score,
        threshold,
        spam: score >= threshold,
        rules,
        note: None,
    })
}

/// Run `cmd` with `input` on stdin; kill it after `timeout`. stdin is fed from
/// a thread so a large message cannot deadlock against a full stdout pipe.
fn run_with_timeout(mut cmd: Command, input: Vec<u8>, timeout: Duration) -> Result<String> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting the spam scorer")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let feeder = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let mut stdout = child.stdout.take().context("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take(4 * 1024 * 1024).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait()? {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("timed out after {}s", timeout.as_secs());
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let _ = feeder.join();
    let out = reader.join().unwrap_or_default();
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn spamassassin(raw: &[u8]) -> Result<Report> {
    if std::env::var("PADDOCK_SPAM_ENGINE").is_ok_and(|v| v == "builtin") {
        anyhow::bail!("PADDOCK_SPAM_ENGINE=builtin");
    }
    if let Some(sa) = find_tool("spamassassin") {
        let mut cmd = Command::new(sa);
        // -L: local tests only (no DNSBL/Razor/Pyzor lookups); -t: test mode.
        cmd.args(["-L", "-t"]);
        let out = run_with_timeout(cmd, raw.to_vec(), SA_TIMEOUT)?;
        return parse_sa_report(&out, "spamassassin")
            .context("could not read SpamAssassin's report");
    }
    if let Some(spamc) = find_tool("spamc") {
        let mut cmd = Command::new(spamc);
        cmd.arg("-R");
        let out = run_with_timeout(cmd, raw.to_vec(), SA_TIMEOUT)?;
        return parse_sa_report(&out, "spamc")
            .context("spamc returned no report (is spamd running?)");
    }
    anyhow::bail!("SpamAssassin is not installed")
}

/// Score `path`: SpamAssassin if available, else the built-in estimate.
pub fn score(path: &Path, m: &Message) -> Result<Report> {
    let raw = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    if raw.len() > MAX_BYTES {
        let mut r = builtin(m);
        r.note = Some(format!(
            "message is over {} MB; built-in estimate only",
            MAX_BYTES >> 20
        ));
        return Ok(r);
    }
    match spamassassin(&raw) {
        Ok(r) => Ok(r),
        Err(e) => {
            let mut r = builtin(m);
            r.note = Some(format!("{e:#}; showing the built-in estimate"));
            Ok(r)
        }
    }
}

pub fn run(home: Option<&str>, id: &str, json: bool) -> Result<()> {
    let dir = paddock_core::paths::mail_dir(home)?;
    let path = mail::path_for(&dir, id);
    let m = mail::parse(&path).with_context(|| format!("no message {id}"))?;
    let r = score(&path, &m)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    println!(
        "{} {:.1} / {:.1}  ({}{})",
        if r.spam { "SPAM" } else { "OK  " },
        r.score,
        r.threshold,
        r.engine,
        if r.estimate { ", estimate" } else { "" }
    );
    for rule in &r.rules {
        println!(
            "{:>5.1}  {:<24} {}",
            rule.points, rule.name, rule.description
        );
    }
    if r.rules.is_empty() {
        println!("No rules triggered.");
    }
    if r.estimate {
        println!("\nThis is a rough built-in estimate. Install SpamAssassin for a real score.");
    }
    if let Some(n) = &r.note {
        println!("Note: {n}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(raw: &str) -> Message {
        let dir = std::env::temp_dir().join(format!("paddock-spam-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-{}.eml", raw.len(), raw.as_ptr() as usize));
        std::fs::write(&path, raw).unwrap();
        let m = mail::parse(&path).unwrap();
        std::fs::remove_file(&path).ok();
        m
    }

    const GOOD: &str = "From: a@b.test\nTo: c@d.test\nSubject: Welcome aboard\nDate: Tue, 1 Dec 2026 10:00:00 +0000\nMessage-ID: <1@b.test>\nContent-Type: text/plain\n\nHello there, this is a normal message.\n";

    fn names(r: &Report) -> Vec<&str> {
        r.rules.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn a_clean_message_scores_zero() {
        let r = builtin(&msg(GOOD));
        assert!(r.rules.is_empty(), "{:?}", r.rules);
        assert_eq!(r.score, 0.0);
        assert!(r.estimate && !r.spam);
        assert_eq!(r.engine, "builtin");
    }

    #[test]
    fn missing_headers_are_flagged() {
        let r = builtin(&msg("From: a@b.test\nSubject: Hi there\n\nbody\n"));
        assert!(names(&r).contains(&"MISSING_DATE"));
        assert!(names(&r).contains(&"MISSING_MID"));
        assert_eq!(r.score, 2.0);
    }

    #[test]
    fn all_caps_and_punctuation_subjects() {
        let m = msg("From: a@b.test\nDate: x\nMessage-ID: <1>\nSubject: BUY NOW!!!\n\nbody\n");
        let r = builtin(&m);
        assert!(names(&r).contains(&"SUBJECT_ALL_CAPS"));
        assert!(names(&r).contains(&"SUBJECT_EXCESS_PUNCT"));
        // Short or mixed-case subjects are fine.
        assert!(!letters_all_caps("OK"));
        assert!(!letters_all_caps("Hello WORLD"));
        assert!(letters_all_caps("FREE MONEY"));
    }

    #[test]
    fn html_only_is_flagged_but_multipart_is_not() {
        let html_only = msg(&format!(
            "{}\n<p>Hi</p>\n",
            GOOD.replace("text/plain", "text/html")
                .trim_end_matches("Hello there, this is a normal message.\n")
        ));
        assert!(names(&builtin(&html_only)).contains(&"HTML_ONLY"));
        let multi = msg("From: a@b.test\nDate: x\nMessage-ID: <1>\nSubject: Hello folks\nMIME-Version: 1.0\nContent-Type: multipart/alternative; boundary=b\n\n--b\nContent-Type: text/plain\n\nhi there friends of mine, this is plenty of text for a message\n--b\nContent-Type: text/html\n\n<p>hi there friends of mine, this is plenty of text for a message</p>\n--b--\n");
        assert!(!names(&builtin(&multi)).contains(&"HTML_ONLY"));
    }

    #[test]
    fn shorteners_ip_links_and_mismatches() {
        let html = "<a href=\"https://bit.ly/x\">go</a> <a href=\"http://10.0.0.1/p\">ip</a> \
                    <a href=\"https://evil.test/\">https://bank.test/login</a>";
        let m = msg(&format!(
            "From: a@b.test\nDate: x\nMessage-ID: <1>\nSubject: Hello folks\nContent-Type: text/html\n\n{html}\n"
        ));
        let r = builtin(&m);
        let n = names(&r);
        assert!(n.contains(&"URL_SHORTENER"), "{n:?}");
        assert!(n.contains(&"IP_LINK"), "{n:?}");
        assert!(n.contains(&"HREF_MISMATCH"), "{n:?}");
    }

    #[test]
    fn matching_anchor_text_is_not_a_mismatch() {
        assert_eq!(
            href_mismatches("<a href=\"https://a.test/x\">https://a.test/x</a>"),
            0
        );
        assert_eq!(
            href_mismatches("<a href=\"https://a.test/x\">Click here</a>"),
            0
        );
    }

    #[test]
    fn bulk_mail_needs_list_unsubscribe() {
        let bulk = msg(&format!("Precedence: bulk\n{GOOD}"));
        assert!(names(&builtin(&bulk)).contains(&"MISSING_UNSUBSCRIBE"));
        let ok = msg(&format!(
            "Precedence: bulk\nList-Unsubscribe: <mailto:u@b.test>\n{GOOD}"
        ));
        assert!(!names(&builtin(&ok)).contains(&"MISSING_UNSUBSCRIBE"));
        // Transactional mail is not bulk.
        assert!(!names(&builtin(&msg(GOOD))).contains(&"MISSING_UNSUBSCRIBE"));
    }

    #[test]
    fn many_links_and_images() {
        let mut body = String::new();
        for i in 0..25 {
            body.push_str(&format!(
                "<a href=\"https://x.test/{i}\">l{i}</a><img src=\"data:image/gif;base64,AA\"> "
            ));
        }
        let m = msg(&format!(
            "From: a@b.test\nDate: x\nMessage-ID: <1>\nSubject: Hello folks\nContent-Type: text/html\n\n{body}\n"
        ));
        let r = builtin(&m);
        assert!(names(&r).contains(&"MANY_LINKS"));
        assert!(names(&r).contains(&"MANY_IMAGES"));
    }

    #[test]
    fn score_crossing_the_threshold_is_spam() {
        let m = msg("Subject: FREE MONEY!!!\nContent-Type: text/html\n\n<a href=\"https://bit.ly/x\">https://paypal.test</a>\n");
        let r = builtin(&m);
        assert!(r.spam, "{r:?}");
        assert!(r.score >= r.threshold);
    }

    #[test]
    fn host_of_handles_userinfo_ports_and_v6() {
        assert_eq!(
            host_of("https://User:pw@Example.COM:8443/a?b#c").as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("http://[::1]:80/").as_deref(), Some("::1"));
        assert_eq!(host_of("ftp://x.test"), None);
        assert_eq!(host_of("https:///x"), None);
    }

    #[test]
    fn parses_a_spamassassin_report() {
        let text = "Spam detection software, running on the system...\n\n\
Content analysis details:   (6.3 points, 5.0 required)\n\n \
pts rule name              description\n\
---- ---------------------- --------------------------------------------------\n \
2.5 URIBL_BLOCKED          ADMINISTRATOR NOTICE: The query to URIBL was blocked.\n                            See http://wiki.apache.org/spamassassin/DnsBlocklists\n \
0.0 HTML_MESSAGE           BODY: HTML included in message\n\
-1.0 SOMETHING_GOOD         A bonus\n";
        let r = parse_sa_report(text, "spamassassin").unwrap();
        assert_eq!(r.score, 6.3);
        assert_eq!(r.threshold, 5.0);
        assert!(r.spam && !r.estimate);
        assert_eq!(r.rules.len(), 3);
        assert_eq!(r.rules[0].name, "URIBL_BLOCKED");
        assert!(
            r.rules[0].description.contains("DnsBlocklists"),
            "wrapped line joins"
        );
        assert_eq!(r.rules[2].points, -1.0);
    }

    #[test]
    fn parses_spamc_r_output() {
        let text = "0.8/5.0\nSpam detection software\n\n pts rule name              description\n---- ---------------------- --------\n 0.8 MISSING_MID            Missing Message-Id: header\n";
        let r = parse_sa_report(text, "spamc").unwrap();
        assert_eq!((r.score, r.threshold), (0.8, 5.0));
        assert!(!r.spam);
        assert_eq!(r.rules[0].name, "MISSING_MID");
    }

    #[test]
    fn garbage_is_not_a_report() {
        assert!(parse_sa_report("hello world", "spamc").is_none());
        assert!(parse_sa_report("", "spamc").is_none());
    }
}
