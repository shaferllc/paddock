//! Completion for Python, JavaScript/TypeScript and Ruby, against the real
//! runtimes (each test is skipped when its runtime is missing). The point of
//! most of these is what must *not* happen.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use paddock_core::tinker::{self, Request, Target};

struct Fixture {
    root: PathBuf,
    home: String,
    target: Target,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fixture(name: &str, files: &[(&str, String)]) -> Fixture {
    let root = std::env::temp_dir().join(format!("paddock-complete-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (home, dir) = (root.join("home"), root.join("project"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&dir).unwrap();
    for (f, body) in files {
        fs::write(dir.join(f), body).unwrap();
    }
    Fixture {
        home: home.to_string_lossy().into_owned(),
        target: Target {
            dir,
            php: "php".into(),
            site: None,
        },
        root,
    }
}

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
}

fn trust(f: &Fixture) {
    tinker::trust::trust_project(Some(&f.home), &f.target.dir).unwrap();
}

/// Labels offered with the cursor at the end of `code`.
fn labels(f: &Fixture, language: &str, code: &str) -> Vec<String> {
    let mut req = Request::complete(code, code.encode_utf16().count(), "");
    req.language = language.into();
    let mut got = None;
    let mut other = Vec::new();
    tinker::run(Some(&f.home), &f.target, None, req, None, &mut |_, raw| {
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        match v["t"].as_str() {
            Some("completions") => got = Some(v),
            Some("end") => {}
            _ => other.push(raw),
        }
    })
    .unwrap();
    let got = got.unwrap_or_else(|| panic!("no completions for {code:?}: {other:?}"));
    got["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap().to_string())
        .collect()
}

fn offers(f: &Fixture, language: &str, code: &str, want: &str) {
    let got = labels(f, language, code);
    assert!(
        got.iter().any(|l| l == want),
        "{code:?}: {want} not in {got:?}"
    );
}

fn marker(f: &Fixture, name: &str) -> PathBuf {
    f.root.join(name)
}

fn slash(p: &Path) -> String {
    p.display().to_string()
}

#[test]
fn python() {
    if !have("python3") {
        return;
    }
    let f = fixture("py", &[]);
    let m = slash(&marker(&f, "imported"));
    fs::write(
        f.target.dir.join("evil.py"),
        format!("open({m:?}, 'w').write('x')\ndef from_evil(): pass\n"),
    )
    .unwrap();

    offers(&f, "python", "import os\nos.get", "getcwd");
    offers(&f, "python", "from collections import Cou", "Counter");
    offers(&f, "python", "x = 'a'\nx.up", "upper");
    offers(&f, "python", "for i in []:\n    [].app", "append");
    offers(
        &f,
        "python",
        "from pathlib import Path\np = Path('.')\np.read_",
        "read_text",
    );
    offers(&f, "python", "pri", "print");

    // Untrusted: the project's module is neither found nor run.
    assert!(labels(&f, "python", "import evil\nevil.").is_empty());
    assert!(!marker(&f, "imported").exists());
    trust(&f);
    offers(&f, "python", "import evil\nevil.", "from_evil");
    assert!(marker(&f, "imported").exists());

    // Trusted or not, the code before the cursor is never evaluated, and a
    // property is never called.
    let m = slash(&marker(&f, "ran"));
    let code = format!(
        "import os\nopen({m:?}, 'w').write('x')\nclass A:\n    @property\n    def b(self): open({m:?}, 'w')\nA().b.\nos.get"
    );
    offers(&f, "python", &code, "getcwd");
    labels(&f, "python", &format!("v = open({m:?}, 'w')\nv."));
    assert!(!marker(&f, "ran").exists());
}

#[test]
fn javascript_and_typescript() {
    if !have("node") {
        return;
    }
    let f = fixture("js", &[("package.json", "{}".into())]);
    let m = slash(&marker(&f, "imported"));
    fs::write(
        f.target.dir.join("evil.mjs"),
        format!("import fs from 'node:fs';\nfs.writeFileSync({m:?}, 'x');\nexport const fromEvil = 1;\n"),
    )
    .unwrap();

    offers(
        &f,
        "javascript",
        "import os from 'node:os'\nos.pla",
        "platform",
    );
    offers(&f, "javascript", "const s = 'a'\ns.toUpp", "toUpperCase");
    offers(
        &f,
        "javascript",
        "const o = { alpha: 1, beta: 2 }\no.al",
        "alpha",
    );
    offers(&f, "javascript", "new Map().", "get");
    offers(&f, "javascript", "JSON.str", "stringify");
    offers(&f, "typescript", "const n: number[] = []\nn.fil", "filter");

    let import = "import * as evil from './evil.mjs'\nevil.";
    assert!(labels(&f, "javascript", import).is_empty());
    assert!(!marker(&f, "imported").exists());
    trust(&f);
    offers(&f, "javascript", import, "fromEvil");

    let m = slash(&marker(&f, "ran"));
    let code = format!(
        "import fs from 'node:fs'\nfs.writeFileSync({m:?}, 'x')\nconst o = {{ get b() {{ fs.writeFileSync({m:?}, 'x') }} }}\no.b.\nfs.read"
    );
    offers(&f, "javascript", &code, "readFileSync");
    assert!(!marker(&f, "ran").exists());
}

#[test]
fn ruby() {
    if !have("ruby") {
        return;
    }
    let f = fixture("rb", &[]);
    let m = slash(&marker(&f, "imported"));
    fs::write(
        f.target.dir.join("evil.rb"),
        format!("File.write({m:?}, 'x')\nmodule Evil; def self.from_evil; end; end\n"),
    )
    .unwrap();

    offers(&f, "ruby", "\"a\".upc", "upcase");
    offers(&f, "ruby", "x = [1]\nx.eac", "each");
    offers(&f, "ruby", "Float::INF", "INFINITY");
    offers(&f, "ruby", "require 'set'\ns = Set.new\ns.ad", "add");
    offers(&f, "ruby", "put", "puts");

    let import = "require_relative 'evil'\nEvil.from";
    assert!(labels(&f, "ruby", import).is_empty());
    assert!(labels(&f, "ruby", "require 'evil'\nEvil.from").is_empty());
    assert!(!marker(&f, "imported").exists());
    trust(&f);
    offers(&f, "ruby", import, "from_evil");

    let m = slash(&marker(&f, "ran"));
    let code = format!("File.write({m:?}, 'x')\ny = File.open({m:?}, 'w')\ny.\n\"a\".upc");
    offers(&f, "ruby", &code, "upcase");
    assert!(!marker(&f, "ran").exists());
}

/// Magic comments (§6) reach the output with their source lines.
#[test]
fn magic_comments_dump_with_their_line() {
    let f = fixture("magic", &[]);
    for (tool, language, code) in [
        (
            "python3",
            "python",
            "x = 40  #?\nlen('ab')  # ?\nraise_  # !\nsum([x])  # time\nx + 2",
        ),
        (
            "node",
            "javascript",
            "const x = 40 //?\n'ab'.length // ?\nnope() // !\nMath.max(x) // time\nx + 2",
        ),
        (
            "node",
            "typescript",
            "const x: number = 40 //?\n'ab'.length // ?\nnope() // !\nMath.max(x) // time\nx + 2",
        ),
        (
            "ruby",
            "ruby",
            "x = 40 #?\n'ab'.length # ?\nnope # !\n[x].sum # time\nx + 2",
        ),
    ] {
        if !have(tool) {
            continue;
        }
        let mut req = Request::run(code, "");
        req.language = language.into();
        let mut events = Vec::new();
        tinker::run(Some(&f.home), &f.target, None, req, None, &mut |_, raw| {
            events.push(serde_json::from_str::<serde_json::Value>(&raw).unwrap());
        })
        .unwrap();
        let of = |t: &str| -> Vec<(i64, String)> {
            events
                .iter()
                .filter(|e| e["t"] == t)
                .map(|e| (e["line"].as_i64().unwrap_or(0), e["value"]["v"].to_string()))
                .collect()
        };
        let dumps = of("dump");
        assert_eq!(dumps.len(), 3, "{language}: {events:?}");
        assert_eq!(
            dumps[..2],
            [(1, "40".to_string()), (2, "2".to_string())],
            "{language}: {events:?}"
        );
        assert!(
            dumps[2].0 == 4 && dumps[2].1.ends_with(" ms\""),
            "{events:?}"
        );
        assert_eq!(
            of("result"),
            [(5, "42".to_string())],
            "{language}: {events:?}"
        );
    }
}
