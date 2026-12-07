//! "Open in…": the allow-list of apps Paddock can launch, which are installed,
//! and the argv that launches each one. Planning only; the CLI runs it.
//!
//! Every launch is an argv array (no shell, no AppleScript). Mechanisms follow
//! each vendor's documentation; see `docs/open-in.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::dburl::DbUrl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Editor,
    Terminal,
    Database,
    Git,
    Browser,
    Files,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::Editor,
        Category::Terminal,
        Category::Database,
        Category::Git,
        Category::Browser,
        Category::Files,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Category::Editor => "editor",
            Category::Terminal => "terminal",
            Category::Database => "db",
            Category::Git => "git",
            Category::Browser => "browser",
            Category::Files => "files",
        }
    }
    pub fn parse(s: &str) -> Option<Category> {
        Category::ALL.into_iter().find(|c| c.id() == s)
    }
}

/// How an app is handed its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// `open -a <app> <path or URL>`
    Open,
    /// The command-line tool inside the bundle (falls back to `Open`).
    Cli(&'static str),
    /// `open -na <app> --args <dir>` (JetBrains).
    NewArgs,
    Ghostty,
    Kitty,
    Warp,
    GitHubDesktop,
    DBeaver,
    Compass,
    RedisInsight,
    /// No documented way to pass anything: just bring the app up.
    AppOnly,
    Finder,
}

#[derive(Debug, PartialEq, Eq)]
pub struct App {
    pub id: &'static str,
    pub label: &'static str,
    pub category: Category,
    /// Bundle names without `.app`, preferred first.
    bundles: &'static [&'static str],
    how: How,
    /// Database apps only: the engines it takes.
    engines: &'static [&'static str],
}

impl App {
    /// False for apps that can only be launched, not pointed at anything.
    pub fn connects(&self) -> bool {
        self.how != How::AppOnly
    }
    pub fn takes(&self, engine: &str) -> bool {
        self.engines.contains(&engine)
    }
}

const fn app(
    id: &'static str,
    label: &'static str,
    category: Category,
    bundles: &'static [&'static str],
    how: How,
) -> App {
    App {
        id,
        label,
        category,
        bundles,
        how,
        engines: &[],
    }
}

const fn db(
    id: &'static str,
    label: &'static str,
    bundles: &'static [&'static str],
    how: How,
    engines: &'static [&'static str],
) -> App {
    App {
        id,
        label,
        category: Category::Database,
        bundles,
        how,
        engines,
    }
}

use Category::{Browser, Editor, Files, Git, Terminal};

/// The allow-list, in the order a category picks its fallback.
pub static APPS: &[App] = &[
    app(
        "cursor",
        "Cursor",
        Editor,
        &["Cursor"],
        How::Cli("Contents/Resources/app/bin/cursor"),
    ),
    app(
        "vscode",
        "VS Code",
        Editor,
        &["Visual Studio Code", "Visual Studio Code - Insiders"],
        How::Cli("Contents/Resources/app/bin/code"),
    ),
    app(
        "zed",
        "Zed",
        Editor,
        &["Zed", "Zed Preview"],
        How::Cli("Contents/MacOS/cli"),
    ),
    app("phpstorm", "PhpStorm", Editor, &["PhpStorm"], How::NewArgs),
    app(
        "intellij",
        "IntelliJ IDEA",
        Editor,
        &["IntelliJ IDEA", "IntelliJ IDEA CE", "IntelliJ IDEA OSS"],
        How::NewArgs,
    ),
    app("webstorm", "WebStorm", Editor, &["WebStorm"], How::NewArgs),
    app(
        "pycharm",
        "PyCharm",
        Editor,
        &["PyCharm", "PyCharm CE", "PyCharm OSS"],
        How::NewArgs,
    ),
    app("goland", "GoLand", Editor, &["GoLand"], How::NewArgs),
    app("rubymine", "RubyMine", Editor, &["RubyMine"], How::NewArgs),
    app(
        "rustrover",
        "RustRover",
        Editor,
        &["RustRover"],
        How::NewArgs,
    ),
    app("clion", "CLion", Editor, &["CLion"], How::NewArgs),
    app("rider", "Rider", Editor, &["Rider"], How::NewArgs),
    app(
        "sublime",
        "Sublime Text",
        Editor,
        &["Sublime Text"],
        How::Cli("Contents/SharedSupport/bin/subl"),
    ),
    app("nova", "Nova", Editor, &["Nova"], How::Open),
    app("xcode", "Xcode", Editor, &["Xcode"], How::Open),
    app("ghostty", "Ghostty", Terminal, &["Ghostty"], How::Ghostty),
    app("iterm", "iTerm", Terminal, &["iTerm"], How::Open),
    app("warp", "Warp", Terminal, &["Warp"], How::Warp),
    app("kitty", "kitty", Terminal, &["kitty"], How::Kitty),
    app("terminal", "Terminal", Terminal, &["Terminal"], How::Open),
    db(
        "tableplus",
        "TablePlus",
        &["TablePlus"],
        How::Open,
        &["postgres", "mysql", "redis", "mongodb", "sqlite"],
    ),
    db(
        "sequel-ace",
        "Sequel Ace",
        &["Sequel Ace"],
        How::Open,
        &["mysql"],
    ),
    db(
        "postico",
        "Postico",
        &["Postico 2", "Postico"],
        How::Open,
        &["postgres"],
    ),
    db(
        "dbeaver",
        "DBeaver",
        &["DBeaver", "DBeaverEE", "DBeaverUltimate", "DBeaverLite"],
        How::DBeaver,
        &["postgres", "mysql"],
    ),
    db(
        "compass",
        "MongoDB Compass",
        &["MongoDB Compass"],
        How::Compass,
        &["mongodb"],
    ),
    db(
        "redis-insight",
        "Redis Insight",
        &["Redis Insight"],
        How::RedisInsight,
        &["redis"],
    ),
    db(
        "datagrip",
        "DataGrip",
        &["DataGrip"],
        How::AppOnly,
        &["postgres", "mysql", "sqlite"],
    ),
    db("medis", "Medis", &["Medis"], How::AppOnly, &["redis"]),
    db(
        "dbngin",
        "DBngin",
        &["DBngin"],
        How::AppOnly,
        &["postgres", "mysql", "redis"],
    ),
    app(
        "tower",
        "Tower",
        Git,
        &["Tower"],
        How::Cli("Contents/Helpers/gittower"),
    ),
    app("fork", "Fork", Git, &["Fork"], How::Open),
    app(
        "github-desktop",
        "GitHub Desktop",
        Git,
        &["GitHub Desktop"],
        How::GitHubDesktop,
    ),
    app("sourcetree", "Sourcetree", Git, &["Sourcetree"], How::Open),
    app("safari", "Safari", Browser, &["Safari"], How::Open),
    app(
        "chrome",
        "Google Chrome",
        Browser,
        &["Google Chrome"],
        How::Open,
    ),
    app("firefox", "Firefox", Browser, &["Firefox"], How::Open),
    app("arc", "Arc", Browser, &["Arc"], How::Open),
    app(
        "edge",
        "Microsoft Edge",
        Browser,
        &["Microsoft Edge"],
        How::Open,
    ),
    app("brave", "Brave", Browser, &["Brave Browser"], How::Open),
    app("finder", "Finder", Files, &[], How::Finder),
];

/// The app with this id; punctuation and case don't matter (`Sequel Ace`).
pub fn find(id: &str) -> Option<&'static App> {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let want = norm(id);
    APPS.iter().find(|a| norm(a.id) == want)
}

/// Where apps live. Terminal.app is under the system Utilities folder.
pub fn app_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = crate::dbtools::app_roots(home);
    roots.push("/System/Applications/Utilities".into());
    roots
}

/// The installed bundle for `app` under `roots`.
pub fn installed(app: &App, roots: &[PathBuf]) -> Option<PathBuf> {
    if app.how == How::Finder {
        return Some("/System/Library/CoreServices/Finder.app".into());
    }
    app.bundles.iter().find_map(|name| {
        roots
            .iter()
            .map(|r| r.join(format!("{name}.app")))
            .find(|p| p.is_dir())
    })
}

/// A database to hand to a client.
#[derive(Clone, PartialEq, Eq)]
pub struct Db {
    /// `postgres` | `mysql` | `redis` | `mongodb` | `sqlite`.
    pub engine: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    /// Database name; the file for SQLite.
    pub database: String,
}

impl Db {
    /// The password, only for a database on this machine.
    fn local_password(&self) -> Option<&str> {
        matches!(self.host.as_str(), "127.0.0.1" | "localhost" | "::1")
            .then_some(self.password.as_deref())
            .flatten()
            .filter(|p| !p.is_empty())
    }

    /// A percent-encoded connection URL.
    pub fn url(&self) -> String {
        let (scheme, database) = match self.engine.as_str() {
            "postgres" => ("postgresql", self.database.as_str()),
            "mysql" => ("mysql", self.database.as_str()),
            // Redis and Mongo get the server; their paths mean other things.
            other => (other, ""),
        };
        DbUrl {
            scheme: scheme.into(),
            user: self.user.clone(),
            password: self.local_password().map(str::to_string),
            host: self.host.clone(),
            port: Some(self.port),
            database: database.into(),
            query: String::new(),
        }
        .render()
    }
}

pub enum Target {
    /// An absolute project directory.
    Dir(PathBuf),
    /// An http(s) URL, for browsers.
    Web(String),
    Db(Db),
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The argv that opens `target` in `app`, installed at `bundle`.
/// `argv[0]` is `open` or a program inside the bundle.
pub fn plan(app: &App, bundle: &Path, target: &Target) -> Result<Vec<String>, String> {
    let b = bundle.to_string_lossy().into_owned();
    let value = match target {
        Target::Dir(d) => {
            if matches!(app.category, Category::Database | Category::Browser) {
                return Err(format!("{} doesn't open folders", app.label));
            }
            if !d.is_absolute() || !d.is_dir() {
                return Err(format!("{} isn't a folder", d.display()));
            }
            d.to_string_lossy().into_owned()
        }
        Target::Web(u) => {
            if app.category != Category::Browser {
                return Err(format!("{} isn't a browser", app.label));
            }
            if !(u.starts_with("http://") || u.starts_with("https://")) {
                return Err("only http(s) addresses open in a browser".into());
            }
            u.clone()
        }
        Target::Db(d) => {
            if !app.takes(&d.engine) {
                return Err(format!("{} can't open a {} database", app.label, d.engine));
            }
            if d.engine == "sqlite" {
                if !Path::new(&d.database).is_absolute() {
                    return Err("the SQLite path isn't absolute".into());
                }
                d.database.clone()
            } else {
                d.url()
            }
        }
    };
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let open = v(&["open", "-a", &b, &value]);
    Ok(match app.how {
        How::Open => open,
        How::Finder => v(&["open", &value]),
        How::AppOnly => v(&["open", "-a", &b]),
        How::Cli(rel) => {
            let cli = bundle.join(rel);
            if cli.is_file() {
                vec![cli.to_string_lossy().into_owned(), value]
            } else {
                open
            }
        }
        How::NewArgs => v(&["open", "-na", &b, "--args", &value]),
        How::Ghostty => v(&[
            "open",
            "-na",
            &b,
            "--args",
            &format!("--working-directory={value}"),
        ]),
        How::Kitty => v(&[&format!("{b}/Contents/MacOS/kitty"), "--directory", &value]),
        How::Warp => v(&[
            "open",
            &format!("warp://action/new_window?path={}", encode(&value)),
        ]),
        How::GitHubDesktop => v(&["open", "-n", &b, "--args", &format!("--cli-open={value}")]),
        How::Compass => v(&[&format!("{b}/Contents/MacOS/MongoDB Compass"), &value]),
        How::RedisInsight => v(&[
            "open",
            &format!(
                "redisinsight://databases/connect?redisUrl={}",
                encode(&value)
            ),
        ]),
        How::DBeaver => {
            let Target::Db(d) = target else {
                return Err("DBeaver needs a database".into());
            };
            let driver = if d.engine == "postgres" {
                "postgresql"
            } else {
                "mysql"
            };
            let port = d.port.to_string();
            let mut spec = format!("driver={driver}");
            // `|` separates DBeaver's fields, so no value may carry one.
            for (k, val) in [
                ("host", d.host.as_str()),
                ("port", &port),
                ("database", &d.database),
                ("user", &d.user),
                ("password", d.local_password().unwrap_or("")),
            ] {
                if val.contains('|') {
                    return Err(format!("DBeaver can't take a `|` in the {k}"));
                }
                if !val.is_empty() {
                    spec.push_str(&format!("|{k}={val}"));
                }
            }
            spec.push_str("|connect=true");
            // The bundled binary: `open --args` is ignored by a running DBeaver.
            v(&[&format!("{b}/Contents/MacOS/dbeaver"), "-con", &spec])
        }
    })
}

/// Saved default app id per category id.
pub type Defaults = BTreeMap<String, String>;

fn defaults_file(home: Option<&str>) -> crate::Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("open-defaults.json"))
}

pub fn load_defaults(home: Option<&str>) -> Defaults {
    defaults_file(home)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn set_default(home: Option<&str>, app: &App) -> std::io::Result<()> {
    let mut all = load_defaults(home);
    all.insert(app.category.id().into(), app.id.into());
    let path = defaults_file(home).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(&all)?)
}

/// The app a category means: the saved default if it fits and is installed,
/// else the first installed one that fits and can actually be handed something.
pub fn pick(
    category: Category,
    engine: Option<&str>,
    defaults: &Defaults,
    roots: &[PathBuf],
) -> Option<&'static App> {
    let fits = |a: &App| {
        a.category == category && engine.is_none_or(|e| a.takes(e)) && installed(a, roots).is_some()
    };
    defaults
        .get(category.id())
        .and_then(|id| find(id))
        .filter(|a| fits(a))
        .or_else(|| APPS.iter().find(|a| a.connects() && fits(a)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("paddock-openin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn argv(id: &str, t: &Target) -> Vec<String> {
        plan(find(id).unwrap(), Path::new("/A/X.app"), t).unwrap()
    }

    fn pg(host: &str) -> Db {
        Db {
            engine: "postgres".into(),
            host: host.into(),
            port: 5432,
            user: "me".into(),
            password: Some("p@ss w/rd".into()),
            database: "a?b".into(),
        }
    }

    #[test]
    fn folders_travel_as_one_argument() {
        let d = tmp("a b; $(x)");
        let s = d.to_string_lossy().into_owned();
        let t = Target::Dir(d);
        assert_eq!(argv("terminal", &t), ["open", "-a", "/A/X.app", &s]);
        assert_eq!(
            argv("phpstorm", &t),
            ["open", "-na", "/A/X.app", "--args", &s]
        );
        assert_eq!(argv("kitty", &t)[2], s);
        assert!(argv("ghostty", &t)[4].starts_with("--working-directory=/"));
        let warp = &argv("warp", &t)[1];
        assert!(warp.starts_with("warp://action/new_window?path=%2F") && !warp.contains(' '));
        // A missing bundled CLI falls back to `open -a`.
        assert_eq!(argv("vscode", &t)[0], "open");
        let refused = |id: &str, t: Target| plan(find(id).unwrap(), Path::new("/A"), &t).is_err();
        assert!(refused("vscode", Target::Dir("-rf".into())));
        assert!(refused("safari", Target::Dir("/".into())));
        assert!(refused("safari", Target::Web("file:///etc".into())));
    }

    #[test]
    fn urls_are_encoded_and_only_local_ones_carry_passwords() {
        assert_eq!(
            pg("127.0.0.1").url(),
            "postgresql://me:p%40ss%20w%2Frd@127.0.0.1:5432/a%3Fb"
        );
        assert_eq!(
            pg("db.example.com").url(),
            "postgresql://me@db.example.com:5432/a%3Fb"
        );
        let remote = argv("dbeaver", &Target::Db(pg("db.example.com")));
        assert!(!remote.join(" ").contains("password"));
        assert_eq!(remote[0], "/A/X.app/Contents/MacOS/dbeaver");
        let mut piped = pg("localhost");
        piped.database = "x|password=1".into();
        assert!(plan(
            find("dbeaver").unwrap(),
            Path::new("/A"),
            &Target::Db(piped)
        )
        .is_err());
        let mut redis = pg("127.0.0.1");
        redis.engine = "redis".into();
        assert!(argv("redis-insight", &Target::Db(redis))[1].contains("redisUrl=redis%3A%2F%2F"));
        // App-only clients are never handed the URL.
        assert_eq!(
            argv("datagrip", &Target::Db(pg("127.0.0.1"))),
            ["open", "-a", "/A/X.app"]
        );
    }

    #[test]
    fn engines() {
        let takes = |id: &str, e: &str| find(id).unwrap().takes(e);
        assert!(takes("sequel-ace", "mysql") && !takes("sequel-ace", "postgres"));
        assert!(takes("postico", "postgres") && !takes("postico", "mysql"));
        assert!(takes("tableplus", "redis") && !takes("dbeaver", "redis"));
    }

    #[test]
    fn only_listed_installed_apps_and_saved_defaults_win() {
        assert!(find("rm").is_none() && find("../x").is_none());
        assert_eq!(find("Sequel Ace").unwrap().id, "sequel-ace");
        let apps = tmp("apps");
        for n in ["Cursor", "Zed", "Postico 2", "DBngin"] {
            std::fs::create_dir_all(apps.join(format!("{n}.app"))).unwrap();
        }
        let roots = vec![apps.clone()];
        assert!(installed(find("vscode").unwrap(), &roots).is_none());
        assert_eq!(
            installed(find("postico").unwrap(), &roots),
            Some(apps.join("Postico 2.app"))
        );

        let home = tmp("home");
        let h = Some(home.to_str().unwrap());
        let id = |c, e| pick(c, e, &load_defaults(h), &roots).map(|a| a.id);
        assert_eq!(id(Category::Editor, None), Some("cursor"));
        set_default(h, find("zed").unwrap()).unwrap();
        assert_eq!(id(Category::Editor, None), Some("zed"));
        // A default that isn't installed, or doesn't fit the engine, is passed over.
        set_default(h, find("vscode").unwrap()).unwrap();
        assert_eq!(id(Category::Editor, None), Some("cursor"));
        set_default(h, find("postico").unwrap()).unwrap();
        assert_eq!(id(Category::Database, Some("postgres")), Some("postico"));
        // DBngin takes mysql but can't be handed a connection, so it is never the fallback.
        assert_eq!(id(Category::Database, Some("mysql")), None);
    }
}
