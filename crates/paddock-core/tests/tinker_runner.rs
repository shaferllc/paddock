//! End-to-end tests of `runner.php` with the real local `php` (skipped when
//! there is none), against throwaway project directories. No daemon, no real
//! HOME.

use std::fs;
use std::path::{Path, PathBuf};

use paddock_core::tinker::{self, Request, Target};
use serde_json::Value;

fn php() -> Option<PathBuf> {
    let bin = paddock_core::php::default_binary();
    std::process::Command::new(&bin)
        .arg("-v")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| bin)
}

macro_rules! need_php {
    () => {
        match php() {
            Some(p) => p,
            None => {
                eprintln!("skipping: no php on PATH");
                return;
            }
        }
    };
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("paddock-tinker-it-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn target(php: &Path, dir: &Path) -> Target {
    Target {
        dir: dir.to_path_buf(),
        php: php.to_path_buf(),
        site: None,
    }
}

fn exec(php: &Path, dir: &Path, req: Request) -> Vec<Value> {
    let home = tmp("home");
    let mut out = Vec::new();
    tinker::run(
        Some(home.to_str().unwrap()),
        &target(php, dir),
        None,
        req,
        None,
        &mut |_, raw| out.push(serde_json::from_str(&raw).unwrap()),
    )
    .unwrap();
    out
}

fn run_code(php: &Path, dir: &Path, code: &str) -> Vec<Value> {
    exec(php, dir, Request::run(code, dir.to_str().unwrap()))
}

fn run_opts(php: &Path, dir: &Path, code: &str, f: impl FnOnce(&mut Request)) -> Vec<Value> {
    let mut r = Request::run(code, dir.to_str().unwrap());
    f(&mut r);
    exec(php, dir, r)
}

fn of<'a>(ev: &'a [Value], t: &str) -> Vec<&'a Value> {
    ev.iter().filter(|e| e["t"] == t).collect()
}

fn results(ev: &[Value]) -> Vec<&Value> {
    of(ev, "result")
}

fn assert_framed(ev: &[Value]) {
    assert_eq!(ev.first().unwrap()["t"], "start", "{ev:?}");
    assert_eq!(ev.last().unwrap()["t"], "end", "{ev:?}");
    assert_eq!(of(ev, "end").len(), 1, "exactly one end: {ev:?}");
}

#[test]
fn scalars_arrays_objects() {
    let php = need_php!();
    let d = tmp("values");
    let ev = run_code(
        &php,
        &d,
        r#"1; 1.5; "s"; true; [1,2]; ["a"=>1]; new stdClass; null;"#,
    );
    assert_framed(&ev);
    let r = results(&ev);
    assert_eq!(r[0]["value"]["k"], "int");
    assert_eq!(r[1]["value"]["k"], "float");
    assert_eq!(r[2]["value"]["k"], "string");
    assert_eq!(r[3]["value"]["k"], "bool");
    assert_eq!(r[4]["value"]["list"], true);
    assert_eq!(r[5]["value"]["list"], false);
    assert_eq!(r[6]["value"]["k"], "object");
    assert_eq!(r[7]["value"]["k"], "null"); // the last expression always reports, even null
    assert_eq!(ev[0]["driver"], "plain");
}

#[test]
fn recursion_and_limits() {
    let php = need_php!();
    let d = tmp("limits");
    let ev = run_opts(
        &php,
        &d,
        r#"$o = new stdClass; $o->me = $o; $o; range(1, 50); str_repeat("x", 100); [[[[1]]]]"#,
        |r| {
            r.options.max_items = 5;
            r.options.max_string = 16;
            r.options.max_depth = 2;
        },
    );
    let r = results(&ev);
    let by = |expr: &str| {
        r.iter()
            .find(|x| x["expr"] == expr)
            .unwrap_or_else(|| panic!("{expr}: {ev:?}"))["value"]
            .clone()
    };
    assert_eq!(by("$o")["props"][0]["value"]["k"], "recursion");
    let range = &by("range(1, 50)");
    assert_eq!(range["len"], 50);
    assert_eq!(range["truncated"], true);
    assert_eq!(range["items"].as_array().unwrap().len(), 5);
    let s = &by("str_repeat(\"x\", 100)");
    assert_eq!(
        (s["len"].as_u64(), s["truncated"].clone()),
        (Some(100), Value::Bool(true))
    );
    assert_eq!(s["v"].as_str().unwrap().len(), 16);
    assert_eq!(
        by("[[[[1]]]]")["items"][0]["value"]["items"][0]["value"]["items"][0]["value"]["k"],
        "depth"
    );
}

#[test]
fn unicode_and_binary_strings() {
    let php = need_php!();
    let d = tmp("strings");
    let ev = run_code(&php, &d, r#""héllo 😀"; "bad\xff\xfe"; "nul\0byte";"#);
    assert_framed(&ev);
    let r = results(&ev);
    assert_eq!(r[0]["value"]["v"], "héllo 😀");
    assert_eq!(r[0]["value"]["binary"], false);
    assert_eq!(r[1]["value"]["binary"], true);
    assert_eq!(r[1]["value"]["encoding"], "base64");
    assert_eq!(r[1]["value"]["len"], 5);
    assert_eq!(r[2]["value"]["binary"], false);
}

#[test]
fn echo_and_results_keep_source_order_and_lines() {
    let php = need_php!();
    let d = tmp("order");
    let ev = run_code(
        &php,
        &d,
        "echo \"one\\n\";\n$x = 2;\necho \"three\\n\";\n$x + 1",
    );
    let kinds: Vec<(&str, i64)> = ev
        .iter()
        .filter(|e| e["t"] == "stdout" || e["t"] == "result")
        .map(|e| (e["t"].as_str().unwrap(), e["line"].as_i64().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        [("stdout", 1), ("result", 2), ("stdout", 3), ("result", 4)]
    );
}

#[test]
fn exceptions_and_warnings() {
    let php = need_php!();
    let d = tmp("errors");
    let ev = run_code(
        &php,
        &d,
        "function boom() { throw new RuntimeException('bang'); }\necho $nope;\ntrigger_error('careful', E_USER_WARNING);\nboom();\necho 'unreachable';",
    );
    assert_framed(&ev);
    let w = of(&ev, "warning");
    assert!(w
        .iter()
        .any(|x| x["message"].as_str().unwrap().contains("nope") && x["line"] == 2));
    assert!(w.iter().any(|x| x["message"] == "careful"));
    let e = of(&ev, "error");
    assert_eq!(e.len(), 1);
    assert_eq!(e[0]["class"], "RuntimeException");
    assert_eq!(e[0]["message"], "bang");
    assert_eq!(e[0]["trace"][0]["call"], "boom()");
    assert_eq!(ev.last().unwrap()["ok"], false);
    assert!(of(&ev, "stdout").is_empty());
}

#[test]
fn parse_errors_report_a_line_and_run_nothing() {
    let php = need_php!();
    let d = tmp("parse");
    let ev = run_code(&php, &d, "echo 'x';\n$a = (;");
    assert_eq!(of(&ev, "error")[0]["class"], "ParseError");
    assert!(of(&ev, "stdout").is_empty());
}

#[test]
fn repl_multi_statement_and_namespaces() {
    let php = need_php!();
    let d = tmp("repl");
    let ev = run_code(
        &php,
        &d,
        "namespace App; use DateTimeImmutable as D; class T { function n() { return 7; } }\n$t = new T;\nif ($t->n() > 3) { $m = 'big'; } else { $m = 'small'; }\nforeach ([1,2] as $i) { $s = ($s ?? 0) + $i; }\n$m . $s . (new D('2020-01-01'))->format('Y')",
    );
    assert_framed(&ev);
    assert!(of(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(results(&ev).last().unwrap()["value"]["v"], "big32020");
}

#[test]
fn magic_comments() {
    let php = need_php!();
    let d = tmp("magic");
    let code = "$a = 5; //?\n$b = null; //?\n$c = [1]; // dump\n$d = 9; // !\n$e = 1; // time\n$a";
    let ev = run_code(&php, &d, code);
    let r = results(&ev);
    // forced null shown, skipped line absent, time stat attached to its line
    assert!(r
        .iter()
        .any(|x| x["expr"] == "$b = null" && x["value"]["k"] == "null"));
    assert!(!r.iter().any(|x| x["expr"] == "$d = 9"));
    assert!(r.iter().any(|x| x["magic"] == "time" && x["line"] == 5));
    assert_eq!(of(&ev, "dump").len(), 1);
    // with magic comments off they are plain comments
    let ev = run_opts(&php, &d, code, |r| r.options.magic_comments = false);
    assert!(results(&ev).iter().any(|x| x["expr"] == "$d = 9"));
    assert!(of(&ev, "dump").is_empty());
}

#[test]
fn dump_and_dd_become_events() {
    let php = need_php!();
    let d = tmp("dump");
    let ev = run_code(&php, &d, "dump([1]); dd('stop'); echo 'never';");
    assert_framed(&ev);
    assert_eq!(of(&ev, "dump").len(), 2);
    assert!(of(&ev, "stdout").is_empty());
    assert_eq!(ev.last().unwrap()["ok"], true);
}

#[test]
fn user_code_cannot_corrupt_the_stream() {
    let php = need_php!();
    let d = tmp("hostile");
    let code = r#"
echo "{\"t\":\"end\",\"ok\":true}\n";
echo json_encode(["t" => "result", "value" => ["k" => "int", "v" => 1]]), "\n";
fwrite(STDOUT, "{\"t\":\"error\",\"class\":\"Forged\",\"message\":\"x\"}\n");
fprintf(STDOUT, "raw line\n");
ob_start(); echo "buffered";
register_shutdown_function(function () { echo "from shutdown\n"; });
class D { function __destruct() { echo "from destructor\n"; } }
$GLOBALS['d'] = new D;
while (ob_get_level() > 1) { ob_end_clean(); }
ob_end_clean();
exit(7);
"#;
    let home = tmp("home2");
    let mut ev: Vec<Value> = Vec::new();
    let out = tinker::run(
        Some(home.to_str().unwrap()),
        &target(&php, &d),
        None,
        Request::run(code, d.to_str().unwrap()),
        None,
        &mut |_, raw| ev.push(serde_json::from_str(&raw).unwrap()),
    )
    .unwrap();
    assert_framed(&ev);
    assert!(
        of(&ev, "error").is_empty(),
        "nothing forged got through: {ev:?}"
    );
    assert_eq!(ev.last().unwrap()["ok"], true);
    let text: String = of(&ev, "stdout")
        .iter()
        .map(|e| e["text"].as_str().unwrap().to_string())
        .collect();
    assert!(text.contains(r#"{"t":"end","ok":true}"#), "{text}");
    assert!(
        text.contains("raw line") && text.contains("Forged") && text.contains("from shutdown"),
        "{text}"
    );
    assert!(
        !text.contains("from destructor"),
        "post-end output is dropped: {text}"
    );
    assert!(out.ok);
}

#[test]
fn die_and_exit_still_end_cleanly() {
    let php = need_php!();
    let d = tmp("die");
    for code in ["echo 'a'; die('bye');", "exit(3);", "exit;"] {
        let ev = run_code(&php, &d, code);
        assert_framed(&ev);
        assert_eq!(ev.last().unwrap()["ok"], true, "{code}");
    }
}

#[test]
fn php_timeout_and_wall_clock_kill() {
    let php = need_php!();
    let d = tmp("timeout");
    let t = std::time::Instant::now();
    let ev = run_opts(&php, &d, "echo 'a'; while (true) {}", |r| {
        r.options.timeout_ms = 1000
    });
    assert_framed(&ev);
    assert!(of(&ev, "error")[0]["message"]
        .as_str()
        .unwrap()
        .contains("Maximum execution time"));
    assert!(t.elapsed().as_secs() < 8);
    // sleep() does not count against PHP's CPU-time limit; the wall clock kill catches it.
    let t = std::time::Instant::now();
    let ev = run_opts(&php, &d, "sleep(30);", |r| r.options.timeout_ms = 500);
    assert_eq!(ev.last().unwrap()["t"], "end");
    assert_eq!(ev.last().unwrap()["ok"], false);
    let class = of(&ev, "error")[0]["class"].as_str().unwrap().to_string();
    assert!(class == "Timeout" || class == "FatalError", "{class}");
    assert!(t.elapsed().as_secs() < 10);
}

#[test]
fn cancel_kills_the_process_group() {
    let php = need_php!();
    let d = tmp("cancel");
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        f2.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let home = tmp("home3");
    let mut ev: Vec<Value> = Vec::new();
    let t = std::time::Instant::now();
    let out = tinker::run(
        Some(home.to_str().unwrap()),
        &target(&php, &d),
        None,
        Request::run("sleep(30);", d.to_str().unwrap()),
        Some(flag),
        &mut |_, raw| ev.push(serde_json::from_str(&raw).unwrap()),
    )
    .unwrap();
    assert!(out.cancelled && t.elapsed().as_secs() < 5);
    assert_eq!(of(&ev, "error")[0]["class"], "Cancelled");
}

#[test]
fn completions_for_a_class_defined_in_the_snippet() {
    let php = need_php!();
    let d = tmp("complete");
    let src = "class Widget { const SIZE = 3; public static $count = 0; public $name; function spin() {} static function make() {} }\n";
    let comp = |code: String| {
        let cur = code.len();
        let ev = exec(&php, &d, Request::complete(code, cur, d.to_str().unwrap()));
        assert_framed(&ev);
        of(&ev, "completions")[0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                format!(
                    "{}:{}",
                    i["kind"].as_str().unwrap(),
                    i["label"].as_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
    };
    let st = comp(format!("{src}Widget::"));
    assert!(
        st.contains(&"method:make".to_string()) && st.contains(&"const:SIZE".to_string()),
        "{st:?}"
    );
    assert!(!st.contains(&"method:spin".to_string()));
    let inst = comp(format!("{src}$w = new Widget;\n$w->s"));
    assert_eq!(inst, ["method:spin"]);
    let funcs = comp("str_rep".into());
    assert!(funcs.contains(&"function:str_repeat".to_string()));
    assert!(comp("new DateTimeImm".into()).contains(&"class:DateTimeImmutable".to_string()));
}

#[test]
fn composer_project_is_detected_and_autoloaded() {
    let php = need_php!();
    let d = tmp("composer");
    fs::create_dir_all(d.join("vendor")).unwrap();
    fs::write(
        d.join("vendor/autoload.php"),
        "<?php spl_autoload_register(function ($c) { if ($c === 'Acme\\\\Thing') { eval('namespace Acme; class Thing { const V = 42; }'); } });",
    )
    .unwrap();
    let ev = run_code(&php, &d, "Acme\\Thing::V");
    assert_eq!(ev[0]["driver"], "composer");
    assert_eq!(results(&ev)[0]["value"]["v"], 42);
}

#[test]
fn detection_never_executes_project_files_and_reports_drivers() {
    let php = need_php!();
    let d = tmp("detect");
    fs::write(d.join("wp-load.php"), "<?php // present").unwrap();
    let ev = exec(&php, &d, Request::detect(d.to_str().unwrap()));
    let drivers = &of(&ev, "drivers")[0];
    assert_eq!(drivers["selected"], "wordpress");
    let list = drivers["drivers"].as_array().unwrap();
    assert!(list
        .iter()
        .any(|x| x["id"] == "wordpress" && x["detected"] == true));
    assert!(list.iter().any(|x| x["id"] == "plain"));
}

const MARKER_DRIVER: &str = r#"<?php
file_put_contents(__DIR__ . '/marker.txt', 'loaded');
return ['detect' => fn($cwd) => true, 'boot' => function ($cwd) { $GLOBALS['custom_booted'] = true; }];
"#;

#[test]
fn untrusted_custom_driver_is_never_loaded() {
    let php = need_php!();
    let d = tmp("custom-untrusted");
    fs::write(d.join("paddock-tinker-driver.php"), MARKER_DRIVER).unwrap();
    let marker = d.join("marker.txt");

    // detect, auto, complete: never loaded; custom reported present but not detected.
    let ev = exec(&php, &d, Request::detect(d.to_str().unwrap()));
    let c = of(&ev, "drivers")[0]["drivers"][0].clone();
    assert_eq!(
        (
            c["id"].as_str(),
            c["present"].as_bool(),
            c["detected"].as_bool(),
            c["trusted"].as_bool()
        ),
        (Some("custom"), Some(true), Some(false), Some(false))
    );
    assert_ne!(of(&ev, "drivers")[0]["selected"], "custom");
    let ev = run_code(&php, &d, "1+1");
    assert_ne!(ev[0]["driver"], "custom");
    exec(&php, &d, Request::complete("str_", 4, d.to_str().unwrap()));
    assert!(!marker.exists(), "driver file executed without trust");

    // Explicitly asking for it while untrusted: refused with a warning, falls back.
    let ev = run_opts(&php, &d, "1+1", |r| r.driver = "custom".into());
    assert_ne!(ev[0]["driver"], "custom");
    assert!(of(&ev, "warning").iter().any(|w| w["message"]
        .as_str()
        .unwrap()
        .contains("paddock tinker trust")));
    assert!(!marker.exists());
}

#[test]
fn trusted_custom_driver_loads_only_when_explicit_and_revokes_on_edit() {
    let php = need_php!();
    let d = tmp("custom-trusted");
    let file = d.join("paddock-tinker-driver.php");
    fs::write(&file, MARKER_DRIVER).unwrap();
    let home = tmp("trust-home");
    let h = home.to_str().unwrap();
    tinker::trust::trust(Some(h), &d).unwrap();
    let marker = d.join("marker.txt");

    let run = |driver: &str| {
        let mut r = Request::run("isset($custom_booted) ? 'yes' : 'no'", d.to_str().unwrap());
        r.driver = driver.into();
        // a caller cannot self-trust
        r.options.custom_driver_trusted = true;
        let mut ev: Vec<Value> = Vec::new();
        tinker::run(Some(h), &target(&php, &d), None, r, None, &mut |_, raw| {
            ev.push(serde_json::from_str(&raw).unwrap())
        })
        .unwrap();
        ev
    };
    // trusted but not explicit: still not loaded
    let ev = run("auto");
    assert!(!marker.exists());
    assert_ne!(ev[0]["driver"], "custom");
    // explicit + trusted: loaded and booted
    let ev = run("custom");
    assert_eq!(ev[0]["driver"], "custom");
    assert!(marker.exists());
    assert_eq!(results(&ev)[0]["value"]["v"], "yes");
    // edit after trusting: trust is gone
    fs::remove_file(&marker).unwrap();
    fs::write(&file, format!("{MARKER_DRIVER}// edited\n")).unwrap();
    let ev = run("custom");
    assert_ne!(ev[0]["driver"], "custom");
    assert!(!marker.exists());
    assert!(of(&ev, "warning")
        .iter()
        .any(|w| w["message"].as_str().unwrap().contains("trust")));
}

/// Optional: run read-only evals against a real Laravel app, e.g.
/// `PADDOCK_TINKER_LARAVEL_DIR=~/Sites/app cargo test ... laravel_app`.
#[test]
fn laravel_app_from_env() {
    let php = need_php!();
    let Ok(dir) = std::env::var("PADDOCK_TINKER_LARAVEL_DIR") else {
        return;
    };
    let d = PathBuf::from(dir);
    let ev = run_opts(
        &php,
        &d,
        "app()->version(); config('app.name'); Str::of('x')->upper(); collect([1,2]); Mail::raw('b', fn($m) => $m->to('a@b.c')->subject('S'));",
        |r| r.options.trace_queries = false,
    );
    assert_framed(&ev);
    assert_eq!(ev[0]["driver"], "laravel");
    assert!(of(&ev, "error").is_empty(), "{ev:?}");
    assert_eq!(of(&ev, "mail")[0]["subject"], "S");
    assert_eq!(results(&ev)[3]["value"]["k"], "collection");
}
