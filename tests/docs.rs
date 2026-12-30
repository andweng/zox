//! Checks that keep the public docs true to zox as built.

use std::path::{Path, PathBuf};

#[allow(dead_code)]
mod common;

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Every file under `repo()/dir` with one of `exts`, sorted. Development notes, build output
/// and dot-directories are skipped, and a missing directory has no files.
fn files(dir: &str, exts: &[&str]) -> Vec<PathBuf> {
    fn walk(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy();
            if path.is_dir() {
                let skip =
                    name.starts_with('.') || name == "target" || path.ends_with("docs/superpowers");
                if !skip {
                    walk(&path, exts, out);
                }
            } else if path
                .extension()
                .is_some_and(|x| exts.contains(&x.to_string_lossy().as_ref()))
            {
                out.push(path);
            }
        }
    }
    let mut out = vec![];
    walk(&repo().join(dir), exts, &mut out);
    out.sort();
    out
}

#[test]
fn nothing_points_at_the_private_spec() {
    let spec = concat!("design", ".md");
    let mut found = vec![];
    for dir in ["src", "tests", "benchmarks", "docs"] {
        found.extend(files(dir, &["rs", "py", "toml", "md", "tape", "yml", "js"]));
    }
    found.push(repo().join("README.md"));
    let mut hits = vec![];
    for f in found {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue; // README.md, before it exists
        };
        for (n, line) in text.lines().enumerate() {
            if line.contains('\u{a7}') || line.contains(spec) {
                hits.push(format!("{}:{}: {line}", f.display(), n + 1));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "say what the reference stood for instead:\n{}",
        hits.join("\n")
    );
}

#[test]
fn nothing_published_holds_a_local_path() {
    let exts = [
        "py", "toml", "md", "txt", "mmd", "json", "jsonl", "tape", "patch", "yml",
    ];
    let mut published = vec![repo().join("README.md"), repo().join("zensical.toml")];
    for dir in ["benchmarks", "docs", ".github"] {
        published.extend(files(dir, &exts));
    }
    let capture = repo().join("docs/tools/capture.py");
    let mut hits = vec![];
    for f in published {
        let text = std::fs::read_to_string(&f).unwrap();
        // capture.py works with temp paths, to rewrite them away.
        let marks: &[&str] = match f == capture {
            true => &["/home/", "/Users/"],
            false => &["/home/", "/Users/", "/tmp/"],
        };
        for bad in marks {
            // A local path names someone or something after the slash; capture.py's bare
            // markers, which it scans its own output for, name nothing.
            let named = text
                .match_indices(bad)
                .any(|(i, _)| text[i + bad.len()..].starts_with(|c: char| c.is_alphanumeric()));
            if named {
                hits.push(format!("{}: {bad}", f.display()));
            }
        }
        // The harness must not reach for local clones; capture.py may use the home directory,
        // to rewrite it away.
        if f.starts_with(repo().join("benchmarks")) && text.contains("Path.home()") {
            hits.push(format!("{}: Path.home()", f.display()));
        }
    }
    assert!(hits.is_empty(), "{}", hits.join("\n"));
}

/// Asserts that the file at `repo()/rel` holds `want`.
fn generated(rel: &str, want: &str) {
    let have = std::fs::read_to_string(repo().join(rel)).unwrap_or_default();
    assert!(
        have == want,
        "{rel} is out of date: run `cargo test --test docs bless -- --ignored`"
    );
}

/// Rewrites every generated docs file.
#[test]
#[ignore]
fn bless() {
    std::fs::write(repo().join("docs/snippets/cli.md"), cli_markdown()).unwrap();
    std::fs::create_dir_all(repo().join("docs/snippets/ci")).unwrap();
    for (rel, want) in pipelines() {
        std::fs::write(repo().join(rel), want).unwrap();
    }
    let derived = repo().join("docs/examples/pyproject");
    let _ = std::fs::remove_dir_all(&derived);
    std::fs::create_dir_all(&derived).unwrap();
    for src in examples() {
        let text = std::fs::read_to_string(&src).unwrap();
        std::fs::write(
            derived.join(src.file_name().unwrap()),
            pyproject_form(&text),
        )
        .unwrap();
    }
}

#[test]
fn cli_page_is_current() {
    generated("docs/snippets/cli.md", &cli_markdown());
}

/// The pipelines the CI page shows: what `zox ci` writes for a project with no host tasks.
fn pipelines() -> [(&'static str, String); 2] {
    [
        ("docs/snippets/ci/github.yml", zox::ci::github(&[])),
        ("docs/snippets/ci/gitlab.yml", zox::ci::gitlab(&[])),
    ]
}

#[test]
fn ci_page_pipelines_are_current() {
    for (rel, want) in pipelines() {
        generated(rel, &want);
    }
}

#[test]
fn ci_pins_match_our_workflows() {
    // Dependabot updates our own workflows, and this then asks for the same in src/ci.rs.
    let ours = std::fs::read_to_string(repo().join(".github/workflows/ci.yml")).unwrap();
    let theirs = zox::ci::github(&[]);
    let pins: Vec<&str> = theirs.lines().filter(|l| l.contains("uses:")).collect();
    assert_eq!(pins.len(), 2);
    for pin in pins {
        assert!(
            ours.lines().any(|l| l.trim() == pin.trim()),
            "ci.yml uses another version than src/ci.rs:\n{pin}"
        );
    }
}

#[test]
fn shell_blocks_paste_cleanly() {
    assert!(!pastes_cleanly("$ zox run lint"));
    assert!(!pastes_cleanly("zox run test[python=3.12]"));
    assert!(pastes_cleanly("zox run 'test[python=3.12]'"));
    assert!(pastes_cleanly(
        "zox run \"test[python=3.12]\" -m python=3.12"
    ));
    assert!(pastes_cleanly("zox run test -m python=3.12"));
    let mut pages = files("docs", &["md"]);
    pages.push(repo().join("README.md"));
    let mut bad = vec![];
    for page in pages {
        let Ok(text) = std::fs::read_to_string(&page) else {
            continue;
        };
        let mut shell = false;
        for (n, line) in text.lines().enumerate() {
            let fence = line.trim_start();
            if fence.starts_with("```") {
                let lang = fence.trim_start_matches('`').trim();
                shell = !shell && ["sh", "bash", "shell", "console"].contains(&lang);
            } else if shell && !pastes_cleanly(line.trim_start()) {
                bad.push(format!("{}:{}: {line}", page.display(), n + 1));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Whether a shell line works when copied with the copy button: no prompt, and every `[`
/// that follows a word, as in a task ID, quoted so that zsh does not glob it.
fn pastes_cleanly(line: &str) -> bool {
    if line.starts_with("$ ") || line.starts_with("> ") {
        return false;
    }
    let (mut quote, mut prev) = (None, ' ');
    for c in line.chars() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, '[') if prev.is_alphanumeric() || "_-.".contains(prev) => return false,
            _ => {}
        }
        prev = c;
    }
    true
}

/// The command-line reference: each command's usage and arguments, from clap.
fn cli_markdown() -> String {
    use clap::CommandFactory;
    let mut root = zox::cli::Cli::command();
    root.build();
    let mut out = String::from(
        "<!-- Generated from zox's command line by `cargo test --test docs bless -- --ignored`. -->\n",
    );
    cli_section(&mut root, "zox", &mut out);
    out
}

/// `c`'s section of the command-line reference, then its subcommands' sections. A command with
/// subcommands lists them, not its arguments: `zox`'s own are `zox run`'s.
fn cli_section(c: &mut clap::Command, path: &str, out: &mut String) {
    // clap drops a doc comment's final period; the page writes sentences.
    let plain = |s: Option<&clap::builder::StyledStr>| {
        let s = s.map(|s| s.to_string()).unwrap_or_default();
        format!("{}.", s.trim_end_matches('.'))
    };
    let u = c.render_usage().to_string();
    let u = u.trim_start_matches("Usage:").trim();
    // clap indents the alternatives under "Usage: "; keep them aligned with the first line.
    let usage = u.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    *out += &format!(
        "\n## `{path}`\n\n{}\n\n```text\n{usage}\n```\n",
        plain(c.get_about())
    );
    let subs: Vec<String> = c
        .get_subcommands()
        .map(|s| s.get_name().to_string())
        .filter(|n| n != "help")
        .collect();
    if !subs.is_empty() {
        *out += "\n";
        for name in &subs {
            let about = plain(c.find_subcommand(name).unwrap().get_about());
            let anchor = format!("{path} {name}").replace(' ', "-");
            *out += &format!("- [`{path} {name}`](#{anchor}): {about}\n");
        }
        for name in &subs {
            cli_section(
                c.find_subcommand_mut(name).unwrap(),
                &format!("{path} {name}"),
                out,
            );
        }
        return;
    }
    let args: Vec<_> = c
        .get_arguments()
        .filter(|a| !a.is_hide_set() && !["help", "version"].contains(&a.get_id().as_str()))
        .collect();
    if !args.is_empty() {
        *out += "\n";
    }
    for a in args {
        let values: Vec<String> = a
            .get_value_names()
            .map(|v| v.iter().map(ToString::to_string).collect())
            .unwrap_or_else(|| vec![a.get_id().as_str().to_uppercase()]);
        let takes = a.get_action().takes_values();
        let flag = match (a.get_short(), a.get_long()) {
            _ if a.is_positional() => values.join(" "),
            (Some(s), Some(l)) => format!("-{s}, --{l}"),
            (Some(s), None) => format!("-{s}"),
            (None, Some(l)) => format!("--{l}"),
            (None, None) => unreachable!("an option has a short or long name"),
        };
        let flag = if takes && !a.is_positional() {
            format!("{flag} {}", values.join(" "))
        } else {
            flag
        };
        let mut line = format!("- `{flag}`: {}", plain(a.get_long_help().or(a.get_help())));
        let defaults: Vec<String> = a
            .get_default_values()
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect();
        if takes && !defaults.is_empty() {
            line += &format!(" Default: `{}`.", defaults.join(" "));
        }
        let possible: Vec<String> = a
            .get_possible_values()
            .iter()
            .map(|v| format!("`{}`", v.get_name()))
            .collect();
        if takes && !possible.is_empty() {
            line += &format!(" Values: {}.", possible.join(", "));
        }
        *out += &line;
        *out += "\n";
    }
}

/// The config examples, in their `zox.toml` form: `docs/examples/*.toml`. Their `pyproject.toml`
/// forms are derived into `docs/examples/pyproject/`, and other tools' configs live under
/// `docs/examples/other/`.
fn examples() -> Vec<PathBuf> {
    let dir = repo().join("docs/examples");
    files("docs/examples", &["toml"])
        .into_iter()
        .filter(|f| f.parent() == Some(dir.as_path()))
        .collect()
}

#[test]
fn pyproject_forms_are_current() {
    let mut want = vec![];
    for src in examples() {
        let name = src.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&src).unwrap();
        generated(
            &format!("docs/examples/pyproject/{name}"),
            &pyproject_form(&text),
        );
        want.push(name);
    }
    let have: Vec<String> = files("docs/examples/pyproject", &["toml"])
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let orphans: Vec<_> = have.iter().filter(|h| !want.contains(h)).collect();
    assert!(
        orphans.is_empty(),
        "derived forms without a source: {orphans:?}; run `cargo test --test docs bless -- --ignored`"
    );
}

#[test]
fn pyproject_forms_are_toml_1_0() {
    // The parser really is TOML 1.0, which keeps inline tables on one line.
    assert!(toml10::from_str::<toml10::Table>("a = { b = 1,\n c = 2 }").is_err());
    for f in files("docs/examples/pyproject", &["toml"]) {
        let text = std::fs::read_to_string(&f).unwrap();
        if let Err(e) = toml10::from_str::<toml10::Table>(&text) {
            panic!("{} is not TOML 1.0: {e}", f.display());
        }
    }
}

#[test]
fn pyproject_form_prefixes_only_table_headers() {
    let src = "[env]\nA = \"1\"\n\n[tasks.t]\ncommands = [\n  [\"x\"],\n]\n\n[[x.y]]\n";
    assert_eq!(
        pyproject_form(src),
        "[tool.zox.env]\nA = \"1\"\n\n[tool.zox.tasks.t]\ncommands = [\n  [\"x\"],\n]\n\n[[tool.zox.x.y]]\n"
    );
}

#[test]
fn examples_resolve() {
    let examples = examples();
    assert!(!examples.is_empty());
    // Every group and extra the examples name.
    let pyproject = format!(
        "{}[project.optional-dependencies]\ncpu = []\nopencv = []\nonnx = []\n\
         [dependency-groups]\ndev = []\nlint = []\ntype = []\ntest = []\ndocs = []\n",
        common::PYPROJECT
    );
    for src in examples {
        let name = src.display();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), &pyproject).unwrap();
        std::fs::copy(&src, dir.path().join("zox.toml")).unwrap();
        std::fs::write(dir.path().join("uv.lock"), "").unwrap();
        let p = zox::config::parse(dir.path()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        // Every family and set, as `zox run NAME` would plan it.
        for target in p.names() {
            let plan = zox::select::request(std::slice::from_ref(target), vec![], vec![], &p)
                .and_then(|r| zox::select::plan(&p, &r, &zox::cond::Host::current()))
                .and_then(|g| zox::config::require_inputs(&g, dir.path()));
            if let Err(e) = plan {
                panic!("{name}, {target}: {e:#}");
            }
        }
        let (host, mut seen) = (zox::cond::Host::current(), Default::default());
        let cli = std::collections::BTreeMap::new();
        zox::options::resolve(p.dev_options(), &cli, dir.path(), &host, &mut seen)
            .and_then(|opts| p.dev_task(opts, &host, &mut seen))
            .unwrap_or_else(|e| panic!("{name}, [dev]: {e:#}"));
    }
}

/// Whether every link and image target in `markdown` is an `https://` URL. PyPI and crates.io
/// show the README away from the repo, where a relative path leads nowhere.
fn absolute_links_only(markdown: &str) -> bool {
    let after = |pat: &'static str| {
        markdown
            .match_indices(pat)
            .map(move |(i, _)| &markdown[i + pat.len()..])
    };
    after("](")
        .chain(after("src=\""))
        .all(|target| target.starts_with("https://"))
}

#[test]
fn readme_links_are_absolute() {
    assert!(!absolute_links_only("[docs](docs/index.md)"));
    assert!(!absolute_links_only("<img src=\"docs/media/home.gif\">"));
    assert!(absolute_links_only(
        "[docs](https://zox.sh/) <img src=\"https://zox.sh/a.gif\">"
    ));
    let readme = std::fs::read_to_string(repo().join("README.md")).unwrap();
    assert!(
        absolute_links_only(&readme),
        "every link and image in README.md must start with https://"
    );
}

#[test]
fn readme_example_is_current() {
    let readme = std::fs::read_to_string(repo().join("README.md")).unwrap();
    let example = std::fs::read_to_string(repo().join("docs/examples/hello.toml")).unwrap();
    let fenced = format!("```toml\n{}```\n", pyproject_form(&example));
    assert!(
        readme.contains(&fenced),
        "README.md must show docs/examples/hello.toml in its pyproject form:\n{fenced}"
    );
}

#[test]
fn getting_started_builds_hello_in_steps() {
    // Getting started adds the lint task, then the test task below it; together they must be
    // the example the home page and README show.
    let read = |name: &str| {
        std::fs::read_to_string(repo().join("docs/examples").join(name))
            .unwrap_or_else(|e| panic!("docs/examples/{name}: {e}"))
    };
    let steps = format!("{}\n{}", read("hello-lint.toml"), read("hello-test.toml"));
    assert_eq!(read("hello.toml"), steps);
}

#[test]
fn clips_start_only_from_the_motion_script() {
    // docs/js/motion.js starts a clip unless the visitor asks for less motion. An `autoplay` in
    // the page would start it before that script runs, and always without JavaScript.
    let mut bad = vec![];
    for page in files("docs", &["md"]) {
        let text = std::fs::read_to_string(&page).unwrap();
        for tag in text.split("<video").skip(1) {
            if tag.split('>').next().unwrap().contains("autoplay") {
                bad.push(page.display().to_string());
            }
        }
    }
    assert!(bad.is_empty(), "clips with autoplay: {bad:?}");
}

#[test]
fn families_named_like_commands_are_documented() {
    // `zox NAME` runs the command NAME, not a family of that name, so the configuration page
    // must name every command, clap's own `help` included.
    use clap::CommandFactory;
    let mut cli = zox::cli::Cli::command();
    cli.build();
    let page = std::fs::read_to_string(repo().join("docs/reference/configuration.md")).unwrap();
    let paragraph = page
        .split("\n\n")
        .find(|p| p.contains("`zox run NAME`"))
        .expect("configuration.md says families named like a command run as `zox run NAME`");
    let missing: Vec<_> = cli
        .get_subcommands()
        .map(|c| c.get_name())
        .filter(|name| !paragraph.contains(&format!("`{name}`")))
        .collect();
    assert!(
        missing.is_empty(),
        "commands the page doesn't name: {missing:?}"
    );
}

#[test]
fn clips_have_an_mp4_for_browsers_without_webm() {
    // Some Safari versions, older iOS above all, play no WebM: an H.264 MP4 after it covers them.
    let mut bad = vec![];
    for page in files("docs", &["md"]) {
        let text = std::fs::read_to_string(&page).unwrap();
        for video in text.split("<video").skip(1) {
            let video = video.split("</video>").next().unwrap();
            let webm = video.find("type=\"video/webm\"");
            let mp4 = video.find("type=\"video/mp4\"");
            if !matches!((webm, mp4), (Some(w), Some(m)) if w < m) {
                bad.push(page.display().to_string());
            }
        }
    }
    assert!(
        bad.is_empty(),
        "clips without a WebM source then an MP4 one: {bad:?}"
    );
}

#[test]
fn page_media_paths_resolve() {
    // The site serves docs/x.md at /x/. Zensical rewrites a raw HTML `src` as it does a Markdown
    // link, so it counts from the page's own directory; it leaves `poster` alone, so that counts
    // from the served directory.
    let docs = repo().join("docs");
    let mut bad = vec![];
    for page in files("docs", &["md"]) {
        let text = std::fs::read_to_string(&page).unwrap();
        let rel = page.strip_prefix(&docs).unwrap().with_extension("");
        let served = match rel.file_name() {
            Some(n) if n == "index" => rel.parent().unwrap().to_path_buf(),
            _ => rel,
        };
        for (attr, base) in [
            (" src=\"", page.parent().unwrap().to_path_buf()),
            (" poster=\"", docs.join(&served)),
        ] {
            for piece in text.split(attr).skip(1) {
                let target = piece.split('"').next().unwrap();
                if target.contains("://") {
                    continue;
                }
                let mut path = base.clone();
                for part in Path::new(target).components() {
                    match part {
                        std::path::Component::ParentDir => {
                            path.pop();
                        }
                        p => path.push(p),
                    }
                }
                if !path.is_file() {
                    bad.push(format!("{}: {target}", page.display()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// An example's `pyproject.toml` form: each table header at the start of a line moves under
/// `tool.zox`. Examples indent the lines inside their arrays, so only headers start with `[`.
fn pyproject_form(zox_toml: &str) -> String {
    zox_toml
        .split_inclusive('\n')
        .map(|line| {
            if let Some(rest) = line.strip_prefix("[[") {
                format!("[[tool.zox.{rest}")
            } else if let Some(rest) = line.strip_prefix('[') {
                format!("[tool.zox.{rest}")
            } else {
                line.to_string()
            }
        })
        .collect()
}

/// The text of `## heading` in `page`, up to the next `## `.
fn section<'a>(page: &'a str, heading: &str) -> &'a str {
    let start = page
        .find(&format!("\n## {heading}\n"))
        .unwrap_or_else(|| panic!("no `## {heading}` section"))
        + 1;
    let rest = &page[start..];
    &rest[..rest[3..].find("\n## ").map_or(rest.len(), |i| i + 3)]
}

/// Every key path in `v`: `a.b` for an object's key, `a[]` for an array's items, and `a.*` for
/// the keys of an object listed in `maps`, whose keys are data (task IDs, variable names).
fn paths(
    v: &serde_json::Value,
    at: &str,
    maps: &[&str],
    out: &mut std::collections::BTreeSet<String>,
) {
    match v {
        serde_json::Value::Object(o) => {
            for (k, v) in o {
                let key = if maps.contains(&at) { "*" } else { k.as_str() };
                let p = if at.is_empty() {
                    key.to_string()
                } else {
                    format!("{at}.{key}")
                };
                out.insert(p.clone());
                paths(v, &p, maps, out);
            }
        }
        serde_json::Value::Array(a) => {
            for v in a {
                paths(v, &format!("{at}[]"), maps, out);
            }
        }
        _ => {}
    }
}

/// The name a path's entry on the page goes by: its last key.
fn leaf(path: &str) -> &str {
    path.rsplit('.').next().unwrap().trim_end_matches("[]")
}

/// Objects in `plan.json` keyed by data rather than by field names.
const PLAN_MAPS: &[&str] = &[
    "builds",
    "tasks",
    "provenance.env",
    "provenance.files",
    "tasks.*.params",
    "tasks.*.options",
    "tasks.*.env",
    "tasks.*.commands[].env",
];
/// `plan.json` fields the docs leave out: they may change without notice, and `version` does
/// not cover them. Everything else in the plan is documented.
const PLAN_INTERNAL: &[&str] = &[
    "provenance",
    "tasks.*.interactive",
    "tasks.*.package",
    "tasks.*.env_spec",
    "tasks.*.external",
    "tasks.*.build_dep",
    "tasks.*.cwd",
    "tasks.*.source",
];

/// A config that reaches every kind of plan field: locked, frozen and resolved tasks, wheel and
/// sdist builds, options read from the environment and a file, a matrix, dependencies on a task
/// and on a family, and a command with its own env and cwd.
const SAMPLE: &str = r#"
[tasks.lint]
groups = ["dev"]
commands = [["ruff", "check", "."]]

[tasks.frozen]
env_mode = "frozen"
groups = ["dev"]
external = ["true"]
commands = [["true"]]

[tasks.test]
package = "wheel"
env_mode = "resolved"
resolution = "lowest-direct"
packages = ["pytest"]
matrix = { python = ["3.12", "3.13"] }
depends_on = ["lint", { task = "frozen", when = { env.ZOX_DOCS_SAMPLE = false } }]
env = { A = "1" }
options.workers = { type = "int", default = [{ env = "ZOX_DOCS_SAMPLE" }, 2] }
options.device = { choices = ["cpu", "gpu"], default = [{ file = ".device" }, "cpu"] }
cpus = "{opt.workers}"
commands = [{ argv = ["pytest", "-n", "{cpus}"], env = { B = "2" }, cwd = "tests", success_codes = [0, 5] }]

[tasks.dist]
package = "sdist"
depends_on = ["test[python=3.13]"]
commands = [["true"]]
"#;

#[test]
fn file_formats_are_documented() {
    use std::collections::BTreeSet;
    use zox::exec::{REPORT_VERSION, Report, TaskReport};
    use zox::sched::{Outcome, RunStop};
    let page = std::fs::read_to_string(repo().join("docs/reference/files.md")).unwrap();
    let mut missing = vec![];

    let task = TaskReport {
        id: "test[python=3.13]".into(),
        runtime: zox::ir::Runtime::Python,
        outcome: Outcome::Blocked,
        seconds: 1.5,
        exit_code: Some(1),
        env_id: Some("abc".into()),
        provision_seconds: Some(0.5),
        command_seconds: vec![1.0],
        log: "x.log".into(),
        blocked_by: Some("lint".into()),
        log_error: Some("disk full".into()),
        whole_from: 0,
    };
    let mut report = BTreeSet::new();
    for stop in [
        RunStop::FailFast {
            task: "lint".into(),
        },
        RunStop::Signal {
            signal: zox::sys::StopCause::Interrupt,
        },
    ] {
        let r = Report {
            version: REPORT_VERSION,
            run_id: "1-2".into(),
            seconds: 2.0,
            stop: Some(stop),
            tasks: vec![TaskReport {
                id: task.id.clone(),
                log: task.log.clone(),
                env_id: task.env_id.clone(),
                blocked_by: task.blocked_by.clone(),
                log_error: task.log_error.clone(),
                command_seconds: task.command_seconds.clone(),
                ..task
            }],
            signal: None,
        };
        paths(&serde_json::to_value(&r).unwrap(), "", &[], &mut report);
    }
    let documented = section(&page, "report.json");
    for p in &report {
        if !documented.contains(&format!("`{}`", leaf(p))) {
            missing.push(format!("report.json: `{p}`"));
        }
    }

    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("pyproject.toml"), common::PYPROJECT).unwrap();
    std::fs::write(dir.path().join("zox.toml"), SAMPLE).unwrap();
    std::fs::write(dir.path().join("uv.lock"), "").unwrap();
    std::fs::write(dir.path().join(".device"), "gpu\n").unwrap();
    let p = zox::config::parse(dir.path()).unwrap();
    let mut families: Vec<String> = p.cells().map(|c| c.family.clone()).collect();
    families.dedup();
    let r = zox::select::request(&families, vec![], vec![], &p).unwrap();
    let g = zox::select::plan(&p, &r, &zox::cond::Host::current()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&g.to_json().unwrap()).unwrap();
    let mut plan = BTreeSet::new();
    paths(&json, "", PLAN_MAPS, &mut plan);
    for listed in PLAN_MAPS.iter().chain(PLAN_INTERNAL) {
        assert!(
            plan.contains(*listed),
            "the sample plan has no `{listed}`; extend SAMPLE"
        );
    }
    let documented = section(&page, "plan.json");
    for p in &plan {
        let internal = PLAN_INTERNAL
            .iter()
            .any(|i| p == i || p.starts_with(&format!("{i}.")) || p.starts_with(&format!("{i}[")));
        if !internal && leaf(p) != "*" && !documented.contains(&format!("`{}`", leaf(p))) {
            missing.push(format!("plan.json: `{p}`"));
        }
    }
    assert!(
        missing.is_empty(),
        "docs/reference/files.md lacks, or a new field needs classifying in PLAN_INTERNAL:\n{}",
        missing.join("\n")
    );
}

#[test]
fn variables_are_documented() {
    let page = std::fs::read_to_string(repo().join("docs/reference/files.md")).unwrap();
    let mut names: Vec<String> = zox::uv::SCRUB.iter().map(|s| s.to_string()).collect();
    for f in files("src", &["rs"]) {
        let text = std::fs::read_to_string(&f).unwrap();
        for call in ["var(\"", "var_os(\""] {
            for (i, _) in text.match_indices(call) {
                let rest = &text[i + call.len()..];
                names.push(rest[..rest.find('"').unwrap()].to_string());
            }
        }
    }
    assert!(names.contains(&"ZOX_UV_BIN".to_string()), "{names:?}");
    let missing: Vec<_> = names
        .iter()
        .filter(|n| !page.contains(&format!("`{n}`")))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/reference/files.md lacks {missing:?}"
    );
}

#[test]
fn the_uv_extra_installs_a_uv_zox_accepts() {
    let (x, y, z) = zox::uv::MIN_UV;
    let floor = format!("uv = [\"uv>={x}.{y}.{z}\"]");
    let pyproject = std::fs::read_to_string(repo().join("pyproject.toml")).unwrap();
    assert!(pyproject.contains(&floor), "{floor}");
}
