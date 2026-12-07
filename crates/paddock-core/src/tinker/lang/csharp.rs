//! C#: a temp console project with top-level statements. A trusted project is
//! referenced through its *built* assemblies (like Java), so nothing is ever
//! written into it and its MSBuild files never run.

use super::*;

/// `(using directives, statements, type declarations)`. The latter two keep the
/// user's line numbers; C# wants usings first and types after the statements.
fn split(code: &str) -> (String, String, String) {
    let (mut usings, mut body, mut types) = (String::new(), String::new(), String::new());
    // Brace depth of the declaration being collected, and whether it opened one.
    let mut decl: Option<(i32, bool)> = None;
    for (i, line) in code.lines().enumerate() {
        let braces = line.matches('{').count() as i32 - line.matches('}').count() as i32;
        if decl.is_none() && is_using(line) {
            usings.push_str(&format!("#line {} \"tinker\"\n{line}\n", i + 1));
            body.push('\n');
            continue;
        }
        if decl.is_none() && is_type(line) {
            types.push_str(&format!("#line {} \"tinker\"\n", i + 1));
            decl = Some((0, false));
        }
        match decl {
            Some((depth, opened)) => {
                let (depth, opened) = (depth + braces, opened || line.contains('{'));
                types.push_str(line);
                types.push('\n');
                body.push('\n');
                let done = depth <= 0 && (opened || line.trim_end().ends_with(';'));
                decl = (!done).then_some((depth, opened));
            }
            None => {
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    (usings, body, types)
}

/// `using System.Text;` or an alias, not `using var x = ...`.
fn is_using(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("using ") else {
        return false;
    };
    let rest = rest.strip_prefix("static ").unwrap_or(rest);
    let name = rest.split(['=', ';']).next().unwrap_or("").trim();
    line.trim_end().ends_with(';') && !name.is_empty() && !name.contains([' ', '('])
}

fn is_type(line: &str) -> bool {
    let mut words = line.split_whitespace().skip_while(|w| {
        [
            "public", "internal", "sealed", "abstract", "static", "partial", "readonly",
        ]
        .contains(w)
    });
    !line.starts_with(char::is_whitespace)
        && words
            .next()
            .is_some_and(|w| ["class", "record", "struct", "enum", "interface"].contains(&w))
}

/// The references a trusted, already built project contributes.
fn references(project: &Path) -> Option<String> {
    let csproj = fs::read_dir(project)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "csproj"))?;
    let xml = fs::read_to_string(&csproj).unwrap_or_default();
    let name = xml
        .split_once("<AssemblyName>")
        .and_then(|(_, r)| r.split_once('<'))
        .map(|(n, _)| n.trim().to_string())
        .unwrap_or_else(|| {
            csproj
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into()
        });
    let dll = format!("{name}.dll");
    // bin/<Configuration>/<framework>/Name.dll, newest build wins.
    let children = |d: PathBuf| {
        fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
    };
    let out = children(project.join("bin"))
        .flat_map(children)
        .filter(|d| d.join(&dll).is_file())
        .max_by_key(|d| fs::metadata(d.join(&dll)).and_then(|m| m.modified()).ok())?;
    let dir = s(&out)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;");
    let web = if xml.contains("Microsoft.NET.Sdk.Web") {
        "<FrameworkReference Include=\"Microsoft.AspNetCore.App\" />"
    } else {
        ""
    };
    Some(format!("<Reference Include=\"{dir}/*.dll\" />{web}"))
}

pub(super) fn run(
    ctx: &Ctx,
    tmp: &Path,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    no_read_only(ctx)?;
    let dotnet = s(&ctx.need("dotnet")?);
    let env = [
        ("DOTNET_NOLOGO", "1".to_string()),
        ("MSBUILDDISABLENODEREUSE", "1".to_string()),
    ];
    let mut version = String::new();
    ctx.exec(
        &ctx.spawn(vec![dotnet.clone(), "--version".into()], tmp, &env),
        None,
        true,
        &mut |ev, _| {
            if let Event::Stdout { text, .. } = ev {
                version.push_str(&text);
            }
        },
    )?;
    let major: u32 = version
        .trim()
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .context("`dotnet --version` gave no version (is an SDK installed?)")?;
    let refs = ctx.trusted.then(|| references(&ctx.project)).flatten();
    fs::write(
        tmp.join("paddock.csproj"),
        format!(
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net{major}.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>disable</Nullable></PropertyGroup><ItemGroup>{}</ItemGroup></Project>\n",
            refs.as_deref().unwrap_or_default()
        ),
    )?;
    // Stop MSBuild from picking these up from a parent of the temp directory.
    for f in ["Directory.Build.props", "Directory.Build.targets"] {
        fs::write(tmp.join(f), "<Project />\n")?;
    }
    fs::write(tmp.join("rt.cs"), include_str!("../runners/PaddockRt.cs"))?;
    let (usings, body, types) = split(&ctx.req.code);
    let compile = ctx.spawn(
        [
            &dotnet,
            "build",
            "-v",
            "q",
            "-o",
            "out",
            // Build servers would keep our stdout open after the build.
            "--disable-build-servers",
            "-nodeReuse:false",
            "-p:UseSharedCompilation=false",
        ]
        .map(String::from)
        .to_vec(),
        tmp,
        &env,
    );
    let mut attempts: Vec<String> = Vec::new();
    attempts.extend(wrap_tail(&body, "PaddockRt.Result(", ");"));
    attempts.push(body.clone());
    let mut failure = None;
    for code in &attempts {
        fs::write(
            tmp.join("Program.cs"),
            format!("{usings}#line default\nPaddockRt.Begin();\ntry {{\n#line 1 \"tinker\"\n{code}\n#line default\n}} catch (System.Exception paddockError) {{ PaddockRt.Fail(paddockError); }}\n{types}"),
        )?;
        failure = build(ctx, &compile)?;
        match &failure {
            Some((_, out)) if !out.timed_out && !out.cancelled => {}
            _ => break,
        }
    }
    if let Some((text, out)) = failure {
        // `.../tinker(2,1): error CS0103: ...`
        let line = first_number_after(&text, "tinker(").unwrap_or(0);
        return Ok(build_failed(ctx, "csharp", &text, out, line, on_event));
    }
    let driver = if refs.is_some() {
        "assemblies"
    } else {
        "plain"
    };
    let spawn = ctx.spawn(
        vec![dotnet, s(&tmp.join("out/paddock.dll"))],
        &ctx.cwd,
        &[
            ("PADDOCK_TINKER_NONCE", ctx.nonce.clone()),
            ("PADDOCK_TINKER_DRIVER", driver.into()),
        ],
    );
    ctx.exec(&spawn, None, false, on_event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usings_and_types_are_moved() {
        let (u, body, types) = split("using System.Text;\nrecord P(int N);\nusing var m = new MemoryStream();\nclass C\n{\n  int a;\n}\nnew P(1)");
        assert!(u.contains("using System.Text;") && !u.contains("MemoryStream"));
        assert!(types.contains("record P") && types.contains("int a;"));
        assert_eq!(
            body,
            "\n\nusing var m = new MemoryStream();\n\n\n\n\nnew P(1)\n"
        );
    }
}
