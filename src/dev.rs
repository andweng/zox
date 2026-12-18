//! `zox dev`: builds the project's working environment from its `[dev]` table.

use crate::cond::Host;
use crate::ir::{InputProvenance, OptionValue};
use crate::options::{self, Kind, OptDecl, check};
use anyhow::{Context, bail};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// Where `zox dev` keeps the answers it last built with, relative to the project root.
pub const SAVED: &str = ".zox/dev.toml";

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

/// The saved answers, or none if `zox dev` never saved any.
pub fn load(root: &Path) -> anyhow::Result<Saved> {
    match std::fs::read_to_string(root.join(SAVED)) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {SAVED}")),
    }
}

pub(crate) fn parse(text: &str) -> anyhow::Result<Saved> {
    toml::from_str(text)
        .with_context(|| format!("{SAVED} is not what zox dev writes; delete it to be asked again"))
}

/// The values `zox dev` builds with, the names it took from the saved answers, and a note for
/// each saved answer it ignored.
pub struct Answers {
    pub values: BTreeMap<String, OptionValue>,
    pub reused: Vec<String>,
    pub notes: Vec<String>,
}

/// Asks for one option's value, given the value Enter keeps.
pub type Prompt<'a> = &'a mut dyn FnMut(&str, &OptDecl, &OptionValue) -> anyhow::Result<String>;

/// Each option's value: a flag, else a saved answer (unless `ask`), else the prompt's answer,
/// else the option's own default.
#[allow(clippy::too_many_arguments)]
pub fn answers(
    decls: &IndexMap<String, OptDecl>,
    flags: &BTreeMap<String, String>,
    saved: &Saved,
    ask: bool,
    root: &Path,
    host: &Host,
    seen: &mut InputProvenance,
    prompt: Option<Prompt>,
) -> anyhow::Result<Answers> {
    let (mut given, mut reused, mut notes) = (flags.clone(), vec![], vec![]);
    for (name, d) in decls.iter().filter(|_| !ask) {
        let Some(v) = saved
            .options
            .get(name)
            .filter(|_| !flags.contains_key(name))
        else {
            continue;
        };
        match check(&d.kind, v, "saved") {
            Ok(v) => {
                given.insert(name.clone(), v);
                reused.push(name.clone());
            }
            Err(e) => notes.push(format!("ignoring the saved answer {name} = {v:?}: {e}")),
        }
    }
    let mut values = options::resolve(decls, &given, root, host, seen)?;
    for name in &reused {
        values.get_mut(name).expect("resolved").source = "saved".into();
    }
    if let Some(prompt) = prompt {
        for (name, d) in decls {
            if flags.contains_key(name) || reused.contains(name) {
                continue;
            }
            let value = prompt(name, d, &values[name])?;
            values.insert(
                name.clone(),
                OptionValue {
                    value,
                    source: "prompt".into(),
                },
            );
        }
    }
    Ok(Answers {
        values,
        reused,
        notes,
    })
}

/// `name  help [a/b/c] (default, from SOURCE): `.
pub fn prompt_line(name: &str, d: &OptDecl, default: &OptionValue) -> String {
    let mut s = format!("{name}  ");
    if let Some(h) = &d.help {
        s += &format!("{h} ");
    }
    match &d.kind {
        Kind::Choice(c) => s += &format!("[{}] ", c.join("/")),
        Kind::Flag => s += "[true/false] ",
        Kind::Str | Kind::Int => {}
    }
    let from = match default.source.as_str() {
        "default" => String::new(),
        src => format!(", from {}", src.split_once(':').map_or(src, |(_, x)| x)),
    };
    format!("{s}({}{from}): ", default.value)
}

/// Asks on `out` until `input` gives a valid answer; Enter keeps `default`.
pub fn ask(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    name: &str,
    d: &OptDecl,
    default: &OptionValue,
) -> anyhow::Result<String> {
    loop {
        write!(out, "{}", prompt_line(name, d, default))?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            bail!("no answer for {name}");
        }
        match line.trim() {
            "" => return Ok(default.value.clone()),
            a => match check(&d.kind, a, "the answer") {
                Ok(v) => return Ok(v),
                Err(e) => writeln!(out, "  {e}")?,
            },
        }
    }
}

/// `zox dev`'s arguments.
#[derive(Debug, Default, PartialEq)]
pub struct Flags {
    pub options: BTreeMap<String, String>,
    pub ask: bool,
    pub path: Option<PathBuf>,
    pub help: bool,
}

pub fn parse_flags(tokens: &[String], decls: &IndexMap<String, OptDecl>) -> anyhow::Result<Flags> {
    let mut f = Flags::default();
    let mut it = tokens.iter();
    while let Some(tok) = it.next() {
        match tok.as_str() {
            "--ask" => f.ask = true,
            "--help" | "-h" => f.help = true,
            "--path" => f.path = Some(it.next().context("--path needs a folder")?.into()),
            t if t.starts_with("--path=") => f.path = Some(t["--path=".len()..].into()),
            t => match crate::select::option_flag(t, &mut it, decls)? {
                Some((name, value)) => {
                    f.options.insert(name, value);
                }
                None => {
                    let shown = t.split_once('=').map_or(t, |(n, _)| n);
                    bail!("zox dev has no option {shown} (see `zox dev --help`)");
                }
            },
        }
    }
    Ok(f)
}

/// The folder to build: `--path` from the working directory, else the host's
/// `UV_PROJECT_ENVIRONMENT` from the project root, as uv reads it, else `.venv`.
pub fn target(flag: Option<&Path>, cwd: &Path, root: &Path, host_venv: Option<&OsStr>) -> PathBuf {
    match (flag, host_venv) {
        (Some(f), _) => cwd.join(f),
        (None, Some(v)) if !v.is_empty() => root.join(v),
        _ => root.join(".venv"),
    }
}

/// Whether `exe` lives in `target`, so rebuilding `target` could delete it.
pub fn running_inside(exe: &Path, target: &Path) -> bool {
    match (crate::sys::real_path(target), crate::sys::real_path(exe)) {
        (Ok(t), Ok(e)) => e.starts_with(t),
        _ => false,
    }
}

/// Writes `python` to `.python-version`, as `uv python pin` does; false if it was already there.
pub fn pin(root: &Path, python: &str) -> anyhow::Result<bool> {
    let file = root.join(".python-version");
    if std::fs::read_to_string(&file).is_ok_and(|s| s.trim() == python) {
        return Ok(false);
    }
    std::fs::write(&file, format!("{python}\n"))
        .with_context(|| format!("cannot write {}", file.display()))?;
    Ok(true)
}

/// Writes the answers through a temporary file, so a crash never leaves half a file.
pub fn store(root: &Path, s: &Saved) -> anyhow::Result<()> {
    let dir = crate::uv::ensure_zox_dir(root)?;
    let (tmp, path) = (dir.join("dev.toml.tmp"), dir.join("dev.toml"));
    let text = format!(
        "# Written by `zox dev`: the answers it last built with. Delete it to be asked again.\n{}",
        toml::to_string(s)?
    );
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cond::Host;
    use crate::ir::{InputProvenance, OptionValue};
    use crate::options::OptDecl;
    use indexmap::IndexMap;
    use std::ffi::{OsStr, OsString};
    use tempfile::TempDir;

    const DEVICE: &str = r#"device = { choices = ["cpu", "cu126", "cu130"], default = [{ env = "D" }, "cpu"], help = "PyTorch build" }"#;

    fn decls() -> IndexMap<String, OptDecl> {
        crate::options::decls(&toml::from_str(DEVICE).unwrap()).unwrap()
    }

    fn host(env: &[(&str, &str)]) -> Host {
        Host {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), OsString::from(v)))
                .collect(),
            os: "linux".into(),
            arch: "x86_64".into(),
        }
    }

    fn map(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn run(
        flags: &[(&str, &str)],
        saved: &[(&str, &str)],
        ask: bool,
        prompt: Option<Prompt>,
    ) -> Answers {
        let dir = TempDir::new().unwrap();
        let saved = Saved {
            options: map(saved),
        };
        let mut seen = InputProvenance::default();
        answers(
            &decls(),
            &map(flags),
            &saved,
            ask,
            dir.path(),
            &host(&[]),
            &mut seen,
            prompt,
        )
        .unwrap()
    }

    fn got(a: &Answers) -> (&str, &str) {
        let v = &a.values["device"];
        (v.value.as_str(), v.source.as_str())
    }

    fn never(_: &str, _: &OptDecl, _: &OptionValue) -> anyhow::Result<String> {
        panic!("no prompt expected")
    }

    #[test]
    fn answers_take_flag_then_saved_then_prompt_then_default() {
        let a = run(
            &[("device", "cu126")],
            &[("device", "cu130")],
            false,
            Some(&mut never),
        );
        assert_eq!(got(&a), ("cu126", "cli"));
        let a = run(&[], &[("device", "cu130")], false, Some(&mut never));
        assert_eq!(got(&a), ("cu130", "saved"));
        assert_eq!(a.reused, ["device"]);
        let a = run(&[], &[], false, Some(&mut |_, _, _| Ok("cu126".into())));
        assert_eq!(got(&a), ("cu126", "prompt"));
        let a = run(&[], &[], false, None);
        assert_eq!(got(&a), ("cpu", "default"));
    }

    #[test]
    fn answers_with_ask_skip_saved() {
        let mut offered = None;
        let mut prompt = |_: &str, _: &OptDecl, v: &OptionValue| {
            offered = Some(v.value.clone());
            Ok("cu126".to_string())
        };
        let a = run(&[], &[("device", "cu130")], true, Some(&mut prompt));
        assert_eq!(got(&a), ("cu126", "prompt"));
        assert!(a.reused.is_empty());
        assert_eq!(offered.as_deref(), Some("cpu"));
    }

    #[test]
    fn answers_ignore_a_stale_saved_answer() {
        let a = run(&[], &[("device", "cu999")], false, None);
        assert_eq!(got(&a), ("cpu", "default"));
        assert_eq!(a.notes.len(), 1);
        assert!(a.notes[0].contains("cu999"), "{:?}", a.notes);
    }

    #[test]
    fn prompt_line_shows_choices_and_source() {
        let d = decls();
        let default = OptionValue {
            value: "cpu".into(),
            source: "default".into(),
        };
        assert_eq!(
            prompt_line("device", &d["device"], &default),
            "device  PyTorch build [cpu/cu126/cu130] (cpu): "
        );
        let dir = TempDir::new().unwrap();
        let mut seen = InputProvenance::default();
        let v = crate::options::resolve(
            &d,
            &BTreeMap::new(),
            dir.path(),
            &host(&[("D", "cu130")]),
            &mut seen,
        )
        .unwrap();
        assert_eq!(
            prompt_line("device", &d["device"], &v["device"]),
            "device  PyTorch build [cpu/cu126/cu130] (cu130, from D): "
        );
    }

    #[test]
    fn ask_takes_enter_as_default_and_reasks_on_a_bad_answer() {
        let d = decls();
        let default = OptionValue {
            value: "cpu".into(),
            source: "default".into(),
        };
        let ask_with = |input: &str| {
            let mut out = Vec::new();
            let r = ask(
                &mut input.as_bytes(),
                &mut out,
                "device",
                &d["device"],
                &default,
            );
            (r, String::from_utf8(out).unwrap())
        };
        assert_eq!(ask_with("\n").0.unwrap(), "cpu");
        let (r, out) = ask_with("cu999\ncu126\n");
        assert_eq!(r.unwrap(), "cu126");
        assert!(out.contains("not one of"), "{out}");
        let e = format!("{:#}", ask_with("").0.unwrap_err());
        assert!(e.contains("no answer for device"), "{e}");
    }

    #[test]
    fn parse_flags_takes_any_order() {
        let toks = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let a = parse_flags(
            &toks(&["--device", "cu126", "--ask", "--path", "x"]),
            &decls(),
        )
        .unwrap();
        let b = parse_flags(&toks(&["--path=x", "--ask", "--device=cu126"]), &decls()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.options, map(&[("device", "cu126")]));
        assert!(a.ask && !a.help);
        assert_eq!(a.path.as_deref(), Some(Path::new("x")));
        let e = format!(
            "{:#}",
            parse_flags(&toks(&["--nope"]), &decls()).unwrap_err()
        );
        assert!(e.contains("zox dev has no option --nope"), "{e}");
    }

    #[test]
    fn target_order() {
        let p = Path::new("p");
        let abs = std::env::temp_dir().join("venv");
        assert_eq!(
            target(
                Some(Path::new("x")),
                &p.join("sub"),
                p,
                Some(OsStr::new("rel"))
            ),
            p.join("sub").join("x")
        );
        assert_eq!(
            target(None, &p.join("sub"), p, Some(OsStr::new("rel"))),
            p.join("rel")
        );
        assert_eq!(target(None, p, p, Some(abs.as_os_str())), abs);
        assert_eq!(target(None, p, p, Some(OsStr::new(""))), p.join(".venv"));
        assert_eq!(target(None, p, p, None), p.join(".venv"));
    }

    #[test]
    fn running_inside_compares_real_paths() {
        let dir = TempDir::new().unwrap();
        let (t, u) = (dir.path().join("t"), dir.path().join("u"));
        std::fs::create_dir_all(t.join("bin")).unwrap();
        std::fs::create_dir_all(&u).unwrap();
        std::fs::write(t.join("bin").join("zox"), "").unwrap();
        std::fs::write(u.join("zox"), "").unwrap();
        assert!(running_inside(&t.join("bin").join("zox"), &t));
        assert!(!running_inside(&u.join("zox"), &t));
        assert!(!running_inside(&u.join("zox"), &dir.path().join("missing")));
    }

    #[test]
    fn pin_writes_only_a_change() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join(".python-version");
        assert!(pin(dir.path(), "3.13").unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "3.13\n");
        assert!(!pin(dir.path(), "3.13").unwrap());
        std::fs::write(&file, "3.12\n").unwrap();
        assert!(pin(dir.path(), "3.13").unwrap());
    }

    #[test]
    fn saved_round_trips() {
        let dir = TempDir::new().unwrap();
        let s = Saved {
            options: [("device".to_string(), "cu130".to_string())].into(),
        };
        store(dir.path(), &s).unwrap();
        assert_eq!(load(dir.path()).unwrap(), s);
        let text = std::fs::read_to_string(dir.path().join(SAVED)).unwrap();
        assert!(text.starts_with("# Written by"), "{text}");
        assert_eq!(
            load(TempDir::new().unwrap().path()).unwrap(),
            Saved::default()
        );
    }
}
