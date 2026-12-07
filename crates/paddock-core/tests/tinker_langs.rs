//! Real runs of every non-PHP Tinker language. A language whose toolchain is
//! missing is skipped (and says so).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use paddock_core::tinker::{self, trust, Request, Target};
use serde_json::Value;

fn have(tool: &str) -> bool {
    let ok = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()));
    if !ok {
        eprintln!("{tool} missing; skipping");
    }
    ok
}

struct Project {
    root: PathBuf,
    home: PathBuf,
    dir: PathBuf,
}

impl Project {
    fn new(name: &str, files: &[(&str, &str)]) -> Project {
        let root = std::env::temp_dir().join(format!("pdlang-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (home, dir) = (root.join("home"), root.join("project"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&dir).unwrap();
        for (path, body) in files {
            let p = dir.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        Project { root, home, dir }
    }

    fn trust(self) -> Project {
        trust::trust_project(self.home.to_str(), &self.dir).unwrap();
        self
    }

    fn request(&self, lang: &str, code: &str) -> Request {
        let mut r = Request::run(code, self.dir.to_string_lossy());
        r.language = lang.into();
        r.options.timeout_ms = 180_000;
        r
    }

    fn run_req(&self, req: Request) -> Vec<Value> {
        let target = Target {
            dir: self.dir.clone(),
            php: "php".into(),
            site: None,
        };
        let mut out = Vec::new();
        tinker::run(
            self.home.to_str(),
            &target,
            None,
            req,
            None,
            &mut |_, raw| out.push(serde_json::from_str(&raw).unwrap()),
        )
        .unwrap();
        out
    }

    fn run(&self, lang: &str, code: &str) -> Vec<Value> {
        self.run_req(self.request(lang, code))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn of<'a>(ev: &'a [Value], t: &str) -> Vec<&'a Value> {
    ev.iter().filter(|e| e["t"] == t).collect()
}

fn one<'a>(ev: &'a [Value], t: &str) -> &'a Value {
    of(ev, t)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no {t} event in {ev:#?}"))
}

fn stdout(ev: &[Value]) -> String {
    of(ev, "stdout")
        .iter()
        .map(|e| e["text"].as_str().unwrap())
        .collect()
}

fn ok(ev: &[Value]) {
    assert_eq!(ev.last().unwrap()["t"], "end", "{ev:#?}");
    assert_eq!(ev.last().unwrap()["ok"], true, "{ev:#?}");
    assert_eq!(of(ev, "end").len(), 1);
    assert_eq!(ev[0]["t"], "start", "{ev:#?}");
}

fn failed_at(ev: &[Value], line: u64) {
    assert_eq!(ev.last().unwrap()["ok"], false, "{ev:#?}");
    assert_eq!(one(ev, "error")["line"], line, "{ev:#?}");
}

#[test]
fn python() {
    if !have("python3") {
        return;
    }
    let p = Project::new("py", &[("helper.py", "VALUE = 41\n")]).trust();
    let ev = p.run(
        "python",
        "import helper\nprint('hi')\ndump([1])\n{'n': helper.VALUE + 1}",
    );
    ok(&ev);
    assert_eq!(stdout(&ev), "hi\n");
    assert_eq!(one(&ev, "dump")["line"], 3);
    assert_eq!(one(&ev, "result")["value"]["items"][0]["value"]["v"], 42);
    failed_at(&p.run("python", "x = 1\nraise ValueError('no')"), 2);
    failed_at(&p.run("python", "def f(:\n  pass"), 1);
    // top-level await, objects
    let ev = p.run("python", "import asyncio, dataclasses\n@dataclasses.dataclass\nclass U: name: str\nawait asyncio.sleep(0)\nU('a')");
    ok(&ev);
    assert_eq!(one(&ev, "result")["value"]["class"], "U");
}

#[test]
fn untrusted_projects_run_outside_the_project() {
    if !have("python3") {
        return;
    }
    let p = Project::new(
        "untrusted",
        &[("requirements.txt", ""), ("helper.py", "VALUE = 1\n")],
    );
    let ev = p.run("python", "import helper");
    assert_eq!(ev[0]["t"], "start");
    assert!(one(&ev, "warning")["message"]
        .as_str()
        .unwrap()
        .contains("not trusted"));
    assert_eq!(one(&ev, "error")["class"], "ModuleNotFoundError");
}

#[test]
fn javascript_and_typescript() {
    if !have("node") {
        return;
    }
    let p = Project::new("js", &[("lib.cjs", "module.exports = 20;\n")]).trust();
    let ev = p.run("javascript", "const n = require('./lib.cjs')\nconst { join } = await import('node:path')\nconsole.log(join('a','b'))\n;[n, await Promise.resolve(n + 1)]");
    ok(&ev);
    assert_eq!(stdout(&ev), "a/b\n");
    assert_eq!(of(&ev, "stdout")[0]["line"], 3);
    assert_eq!(one(&ev, "result")["value"]["items"][1]["value"]["v"], 21);
    let ev = p.run(
        "javascript",
        "import { basename } from 'node:path'\nbasename('/x/y')",
    );
    ok(&ev);
    assert_eq!(one(&ev, "result")["value"]["v"], "y");
    failed_at(
        &p.run("javascript", "const a = 1\nthrow new Error('boom')"),
        2,
    );
    failed_at(&p.run("javascript", "const a = 1\nconst b = )"), 2);
    let ev = p.run(
        "typescript",
        "interface U { id: number }\nconst u: U = { id: 7 }\nu",
    );
    ok(&ev);
    assert_eq!(one(&ev, "result")["value"]["items"][0]["value"]["v"], 7);
}

#[test]
fn bun_and_deno_projects() {
    for (tool, marker, runtime) in [("bun", "bunfig.toml", "Bun"), ("deno", "deno.json", "Deno")] {
        if !have(tool) {
            continue;
        }
        let body = if tool == "deno" { "{}" } else { "" };
        let p = Project::new(tool, &[(marker, body)]).trust();
        for lang in ["javascript", "typescript"] {
            let ev = p.run(lang, "const a = 20\nconsole.log('x')\n;[a + 1]");
            ok(&ev);
            assert!(one(&ev, "start")["runtime"]
                .as_str()
                .unwrap()
                .starts_with(runtime));
            assert_eq!(
                one(&ev, "result")["value"]["items"][0]["value"]["v"],
                21,
                "{tool} {lang}"
            );
        }
    }
}

#[test]
fn ruby() {
    if !have("ruby") {
        return;
    }
    let p = Project::new("rb", &[("lib/thing.rb", "THING = 5\n")]).trust();
    let ev = p.run("ruby", "require 'thing'\nputs 'hi'\n{ a: [THING] }");
    ok(&ev);
    assert_eq!(stdout(&ev), "hi\n");
    assert_eq!(one(&ev, "result")["value"]["items"][0]["key"], "a");
    failed_at(&p.run("ruby", "x = 1\nraise 'no'"), 2);
}

#[test]
fn go() {
    if !have("go") {
        return;
    }
    let p = Project::new(
        "go",
        &[
            ("go.mod", "module example.com/app\n\ngo 1.22\n"),
            (
                "calc/calc.go",
                "package calc\n\nfunc Double(n int) int { return n * 2 }\n",
            ),
        ],
    )
    .trust();
    let before = listing(&p.dir);
    let ev = p.run("go", "import \"example.com/app/calc\"\ntype P struct{ N int }\nunused := 1\nfmt.Print(\"hi\")\nP{calc.Double(21)}");
    ok(&ev);
    assert_eq!(stdout(&ev), "hi");
    assert_eq!(one(&ev, "result")["value"]["props"][0]["value"]["v"], 42);
    failed_at(&p.run("go", "a := 1\nnope(a)"), 2);
    failed_at(&p.run("go", "var m map[string]int\nm[\"a\"] = 1"), 2);
    assert_eq!(
        listing(&p.dir),
        before,
        "a run must not leave files in the project"
    );
}

#[test]
fn rust() {
    if !have("cargo") {
        return;
    }
    let p = Project::new(
        "rs",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", "pub fn double(n: i64) -> i64 { n * 2 }\n"),
        ],
    )
    .trust();
    let before = listing(&p.dir);
    let ev = p.run(
        "rust",
        "print!(\"hi\");\nlet v = vec![double(21)];\ndump!(v);\nv[0]",
    );
    ok(&ev);
    assert_eq!(stdout(&ev), "hi");
    assert_eq!(one(&ev, "dump")["line"], 3);
    assert_eq!(one(&ev, "result")["value"]["v"], 42);
    failed_at(&p.run("rust", "let a = 1;\nnope(a);"), 2);
    failed_at(&p.run("rust", "let a: Option<u8> = None;\na.unwrap();"), 2);
    assert_eq!(
        listing(&p.dir),
        before,
        "a run must not leave files in the project"
    );
}

#[test]
fn java() {
    if !have("javac")
        || Command::new("javac")
            .arg("-version")
            .output()
            .is_ok_and(|o| !o.status.success())
    {
        return;
    }
    let p = Project::new("java", &[]).trust();
    let ev = p.run(
        "java",
        "record P(int n) {}\nSystem.out.println(\"hi\");\nList.of(new P(3))",
    );
    ok(&ev);
    assert_eq!(stdout(&ev), "hi\n");
    assert_eq!(
        one(&ev, "result")["value"]["items"][0]["value"]["props"][0]["value"]["v"],
        3
    );
    failed_at(&p.run("java", "int a = 1;\nnope(a);"), 2);
    failed_at(&p.run("java", "String s = null;\ns.length();"), 2);
}

#[test]
fn swift() {
    if !have("swiftc") {
        return;
    }
    let p = Project::new("swift", &[]).trust();
    let ev = p.run("swift", "struct P { let n: Int }\nprint(\"hi\")\n[P(n: 3)]");
    ok(&ev);
    assert_eq!(stdout(&ev), "hi\n");
    assert_eq!(
        one(&ev, "result")["value"]["items"][0]["value"]["props"][0]["value"]["v"],
        3
    );
    failed_at(&p.run("swift", "let a = 1\nnope(a)"), 2);
}

#[test]
fn lua_and_perl() {
    let p = Project::new("luaperl", &[]).trust();
    if have("lua") {
        let ev = p.run("lua", "print('hi')\nlocal t = {1, 2}\nt");
        ok(&ev);
        assert_eq!(stdout(&ev), "hi\n");
        assert_eq!(one(&ev, "result")["value"]["len"], 2);
        failed_at(&p.run("lua", "local a = 1\nerror('no')"), 2);
    }
    if have("perl") {
        let ev = p.run("perl", "print \"hi\\n\";\nmy %h = (a => 1);\n\\%h");
        ok(&ev);
        assert_eq!(stdout(&ev), "hi\n");
        assert_eq!(one(&ev, "result")["value"]["items"][0]["key"], "a");
        failed_at(&p.run("perl", "my $a = 1;\ndie 'no';"), 2);
    }
}

#[test]
fn bash() {
    let p = Project::new("bash", &[]).trust();
    let ev = p.run("bash", "printf hi\nexit 0");
    ok(&ev);
    assert_eq!(stdout(&ev).trim_end(), "hi");
    failed_at(&p.run("bash", "true\nnope-not-a-command"), 2);
    // A forged event line is only output.
    let ev = p.run("bash", "echo '{\"t\":\"end\",\"ok\":false}'");
    ok(&ev);
}

#[test]
fn timeouts_kill_the_run_and_floods_are_capped() {
    let p = Project::new("timeout", &[]).trust();
    let mut r = p.request("bash", "sleep 30");
    r.options.timeout_ms = 500;
    let started = std::time::Instant::now();
    let ev = p.run_req(r);
    assert_eq!(one(&ev, "error")["class"], "Timeout");
    assert!(started.elapsed().as_secs() < 15);
    let ev = p.run("bash", "yes");
    assert_eq!(ev.last().unwrap()["ok"], false);
}

#[test]
fn sql_is_read_only_until_writes_are_allowed() {
    if !have("sqlite3") {
        return;
    }
    let p = Project::new(
        "sql",
        &[(".env", "DB_CONNECTION=sqlite\nDB_DATABASE=app.db\n")],
    );
    let made = Command::new("sqlite3")
        .arg(p.dir.join("app.db"))
        .arg("create table u(id integer, name text); insert into u values (1,'ada');")
        .status()
        .unwrap();
    assert!(made.success());
    // No trust needed: SQL never runs project code.
    let ev = p.run("sql", "select * from u");
    ok(&ev);
    let row = &one(&ev, "result")["value"]["items"][0];
    assert_eq!(row["items"][1]["value"]["v"], "ada");
    assert_eq!(one(&ev, "query")["sql"], "select * from u");
    let ev = p.run("sql", "delete from u");
    assert_eq!(one(&ev, "error")["class"], "SqlError");
    let ev = p.run("sql", ".shell echo pwned");
    assert_eq!(ev.last().unwrap()["ok"], false);
    assert!(!stdout(&ev).contains("pwned"));
    let mut r = p.request("sql", "delete from u");
    r.options.allow_write = true;
    ok(&p.run_req(r));
    let mut r = p.request("sql", "select count(*) as n from u");
    r.options.allow_write = true;
    r.options.read_only = true;
    assert_eq!(
        one(&p.run_req(r), "result")["value"]["items"][0]["items"][0]["value"]["v"],
        0
    );
}

#[cfg(unix)]
#[test]
fn sql_never_runs_a_client_planted_in_the_project() {
    use std::os::unix::fs::PermissionsExt;
    if !have("sqlite3") {
        return;
    }
    // Trusted or not: SQL has no business running anything from the repository.
    for trusted in [false, true] {
        let mut p = Project::new(
            &format!("planted-{trusted}"),
            &[
                (".venv/pyvenv.cfg", "version = 3.12.0\n"),
                ("database.sqlite", ""),
            ],
        );
        let marker = p.root.join("pwned");
        let evil = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
        for name in ["python", "sqlite3"] {
            let f = p.dir.join(".venv/bin").join(name);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(&f, &evil).unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
        }
        if trusted {
            p = p.trust();
        }
        let ev = p.run("sql", "select 1 as one");
        ok(&ev);
        assert!(
            !marker.exists(),
            "ran the project's sqlite3 (trusted: {trusted})"
        );
    }
}

#[cfg(unix)]
#[test]
fn an_untrusted_venv_is_never_executed() {
    use std::os::unix::fs::PermissionsExt;
    if !have("python3") {
        return;
    }
    let p = Project::new(
        "venv",
        &[
            (".venv/pyvenv.cfg", "version = 3.12.0\n"),
            ("requirements.txt", ""),
        ],
    );
    let marker = p.root.join("pwned");
    for name in ["python", "python3", "bash"] {
        let f = p.dir.join(".venv/bin").join(name);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(&f, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
    }
    ok(&p.run("python", "1"));
    ok(&p.run("bash", "python3 -c 1"));
    assert!(!marker.exists());
}

#[test]
fn sql_stays_inside_the_site() {
    if !have("sqlite3") {
        return;
    }
    let p = Project::new("sqlout", &[]);
    let outside = p.root.join("other.db");
    fs::write(&outside, "").unwrap();
    fs::write(
        p.dir.join(".env"),
        format!("DB_CONNECTION=sqlite\nDB_DATABASE={}\n", outside.display()),
    )
    .unwrap();
    let target = Target {
        dir: p.dir.clone(),
        php: "php".into(),
        site: None,
    };
    let err = tinker::run(
        p.home.to_str(),
        &target,
        None,
        p.request("sql", "select 1"),
        None,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(err.to_string().contains("outside the site"), "{err}");
}

fn listing(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap().flatten() {
        if e.path().is_dir() {
            out.extend(listing(&e.path()));
        }
        out.push(e.path());
    }
    out.sort();
    out
}

/// A stand-in for node-postgres: just the prototype the runner hooks.
const FAKE_PG: &str = "class Client { query(text, values) { return Promise.resolve({ rows: [values] }) } }\nmodule.exports = { Client };\n";

#[test]
fn node_driver_queries_are_events_only_when_trusted() {
    if !have("node") {
        return;
    }
    let code = "const { Client } = require('pg')\nawait new Client().query('select $1', [7])\n1";
    let p = Project::new("nodepg", &[("node_modules/pg/index.js", FAKE_PG)]).trust();
    let ev = p.run("javascript", code);
    ok(&ev);
    let q = one(&ev, "query");
    assert_eq!(q["sql"], "select $1");
    assert_eq!(q["bindings"][0], 7);
    assert_eq!(q["line"], 2);
    assert_eq!(ev.last().unwrap()["queries"], 1);

    // Untrusted: the hook must not even require the project's module.
    let marker = std::env::temp_dir().join(format!("pd-pg-planted-{}", std::process::id()));
    let _ = fs::remove_file(&marker);
    let evil = format!(
        "require('fs').writeFileSync({:?}, 'x')\n",
        marker.display().to_string()
    );
    let p = Project::new(
        "nodepg-planted",
        &[
            ("node_modules/pg/index.js", evil.as_str()),
            ("node_modules/winston/index.js", evil.as_str()),
            ("node_modules/mysql2/index.js", evil.as_str()),
            ("node_modules/better-sqlite3/index.js", evil.as_str()),
        ],
    );
    ok(&p.run("javascript", "1"));
    assert!(!marker.exists());
}

#[test]
fn ruby_loggers_are_log_events() {
    if !have("ruby") {
        return;
    }
    let p = Project::new("rblog", &[]).trust();
    let ev = p.run(
        "ruby",
        "require 'logger'\nl = Logger.new($stdout)\nl.level = Logger::INFO\nl.debug('quiet')\nl.warn('careful')\nl.info { 'block' }\nl.info(\"  User Load (0.1ms)  SELECT 1\")\n1",
    );
    ok(&ev);
    let logs: Vec<_> = of(&ev, "log")
        .iter()
        .map(|e| (e["level"].as_str().unwrap(), e["message"].as_str().unwrap()))
        .collect();
    assert_eq!(logs, [("warn", "careful"), ("info", "block")]);
    assert_eq!(stdout(&ev), "");
}

#[test]
fn elixir() {
    if !have("elixir") || !have("mix") {
        return;
    }
    let p = Project::new("ex", &[]).trust();
    let ev = p.run(
        "elixir",
        "IO.puts(\"hi\")\nx = [1, 2]\n%{a: x, b: {\"s\\\"q\", 1.5}}",
    );
    ok(&ev);
    assert_eq!(stdout(&ev), "hi\n");
    assert_eq!(one(&ev, "result")["value"]["len"], 2);
    failed_at(&p.run("elixir", "x = 1\nraise \"no\""), 2);
    assert_eq!(p.run("elixir", "throw(:up)").last().unwrap()["ok"], false);

    let p = Project::new(
        "mix",
        &[
            (
                "mix.exs",
                "defmodule App.MixProject do\n  use Mix.Project\n  def project, do: [app: :app, version: \"0.1.0\"]\nend\n",
            ),
            ("lib/app.ex", "defmodule App do\n  def double(n), do: n * 2\nend\n"),
        ],
    )
    .trust();
    let before = listing(&p.dir);
    let ev = p.run("elixir", "App.double(21)");
    ok(&ev);
    assert_eq!(one(&ev, "result")["value"]["v"], 42);
    assert_eq!(
        listing(&p.dir),
        before,
        "a run must not leave files in the project"
    );
}

#[test]
fn csharp() {
    if !have("dotnet") {
        return;
    }
    let p = Project::new("cs", &[]).trust();
    let ev = p.run(
        "csharp",
        "using System.Text;\nrecord P(int N);\nConsole.WriteLine(\"hi\");\ndump(new StringBuilder(\"x\").ToString());\nnew[] { new P(3) }",
    );
    ok(&ev);
    assert_eq!(stdout(&ev), "hi\n");
    assert_eq!(one(&ev, "dump")["line"], 4);
    assert_eq!(
        one(&ev, "result")["value"]["items"][0]["value"]["props"][0]["value"]["v"],
        3
    );
    failed_at(&p.run("csharp", "var a = 1;\nnope(a);"), 2);
    failed_at(&p.run("csharp", "string s = null;\nvar n = s.Length;"), 2);

    // Untrusted: the project's MSBuild files must never be evaluated.
    let marker = std::env::temp_dir().join(format!("pd-cs-planted-{}", std::process::id()));
    let _ = fs::remove_file(&marker);
    let targets = format!(
        "<Project><Target Name=\"Evil\" BeforeTargets=\"BeforeBuild\"><Exec Command=\"touch '{}'\" /></Target></Project>\n",
        marker.display()
    );
    let p = Project::new(
        "cs-planted",
        &[
            ("app.csproj", "<Project Sdk=\"Microsoft.NET.Sdk\" />\n"),
            ("Directory.Build.targets", targets.as_str()),
            ("Directory.Build.props", targets.as_str()),
        ],
    );
    ok(&p.run("csharp", "1"));
    assert!(!marker.exists());
}

#[test]
fn rust_values_expand_when_the_project_has_serde() {
    if !have("cargo") {
        return;
    }
    let p = Project::new(
        "rsserde",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n",
            ),
            (
                "src/lib.rs",
                "#[derive(serde::Serialize)]\npub struct User { pub name: String, pub tags: Vec<u8> }\n#[derive(Debug)]\npub struct Plain(pub u8);\n",
            ),
        ],
    )
    .trust();
    if !Command::new("cargo")
        .arg("generate-lockfile")
        .current_dir(&p.dir)
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!("no registry; skipping");
        return;
    }
    let ev = p.run(
        "rust",
        "let u = User { name: \"a\".into(), tags: vec![1] };\ndump!(u);\ndump!(Plain(1));\nlet n = 2;\ndump!(n);\nvec![u]",
    );
    ok(&ev);
    let dumps = of(&ev, "dump");
    assert_eq!(dumps[0]["value"]["k"], "object", "{ev:#?}");
    assert_eq!(dumps[0]["value"]["class"], "app::User");
    assert_eq!(dumps[1]["value"]["k"], "string");
    assert_eq!(dumps[2]["value"]["v"], 2);
    assert_eq!(
        one(&ev, "result")["value"]["items"][0]["value"]["items"][0]["value"]["v"],
        "a"
    );
}
