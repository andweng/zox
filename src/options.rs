//! Task options: typed declarations, and their values resolved from the
//! command line, env vars, files, and literals.

use crate::cond::Host;
use crate::ir::{InputProvenance, OptionValue, sha256_hex};
use anyhow::{Context, anyhow, bail};
use indexmap::IndexMap;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptDecl {
    pub kind: Kind,
    /// Tried in order; empty only for a flag, which then defaults to `false`.
    pub default: Vec<Source>,
    pub help: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Flag,
    Str,
    Int,
    Choice(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Normalized text: `true`/`false`, a decimal integer, or the string.
    Lit(String),
    Env(String),
    /// Project-relative, without `..`.
    File(PathBuf),
    /// The answer `zox dev` saved for this `[dev]` option.
    Dev(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawOpt {
    #[serde(rename = "type")]
    kind: Option<RawKind>,
    choices: Option<Vec<String>>,
    default: Option<toml::Value>,
    help: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RawKind {
    Flag,
    Str,
    Int,
    Choice,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawSource {
    env: Option<String>,
    file: Option<PathBuf>,
    dev: Option<String>,
}

/// Parses a task's `options` table.
pub fn decls(raw: &IndexMap<String, toml::Value>) -> anyhow::Result<IndexMap<String, OptDecl>> {
    raw.iter()
        .map(|(name, v)| {
            Ok((
                name.clone(),
                decl(name, v).with_context(|| format!("in option {name}"))?,
            ))
        })
        .collect()
}

fn decl(name: &str, v: &toml::Value) -> anyhow::Result<OptDecl> {
    let lower = |c: char| c.is_ascii_lowercase();
    if !name.starts_with(lower)
        || !name
            .chars()
            .all(|c| lower(c) || c.is_ascii_digit() || c == '-')
        || name == "help"
        || name.starts_with("no-")
    {
        bail!(
            "option name {name:?} must be lowercase letters, digits, and -, start with a letter, \
             and not be help or start with no-"
        );
    }
    let raw: RawOpt = v.clone().try_into()?;
    let kind = match (raw.kind, raw.choices) {
        (None | Some(RawKind::Choice), Some(c)) if c.is_empty() => bail!("choices is empty"),
        (None | Some(RawKind::Choice), Some(c)) => Kind::Choice(c),
        (Some(RawKind::Choice), None) => bail!("type = \"choice\" needs choices"),
        (Some(_), Some(_)) => bail!("choices requires type = \"choice\""),
        (None | Some(RawKind::Str), None) => Kind::Str,
        (Some(RawKind::Int), None) => Kind::Int,
        (Some(RawKind::Flag), None) => Kind::Flag,
    };
    let entries = match raw.default {
        None => vec![],
        Some(toml::Value::Array(a)) => a,
        Some(v) => vec![v],
    };
    let default = entries
        .iter()
        .map(|e| source(&kind, e))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if default.is_empty() && kind != Kind::Flag {
        bail!("needs a default");
    }
    Ok(OptDecl {
        kind,
        default,
        help: raw.help,
    })
}

fn source(kind: &Kind, v: &toml::Value) -> anyhow::Result<Source> {
    let toml::Value::Table(_) = v else {
        return Ok(Source::Lit(literal(kind, v, "default")?));
    };
    let raw: RawSource = v.clone().try_into()?;
    match (raw.env, raw.file, raw.dev) {
        (Some(name), None, None) => Ok(Source::Env(name)),
        // Only plain names: no `..`, no root such as `/x`, and on Windows no drive such as `C:x`.
        (None, Some(p), None)
            if p.components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) =>
        {
            bail!("file {} must be a path inside the project", p.display())
        }
        (None, Some(p), None) => Ok(Source::File(p)),
        (None, None, Some(name)) => Ok(Source::Dev(name)),
        _ => bail!(
            "a default source is {{ env = \"NAME\" }}, {{ file = \"PATH\" }} or {{ dev = \"NAME\" }}"
        ),
    }
}

/// A literal value for an option of `kind`, normalized; `what` names it in errors.
pub(crate) fn literal(kind: &Kind, v: &toml::Value, what: &str) -> anyhow::Result<String> {
    match (kind, v) {
        (Kind::Flag, toml::Value::Boolean(b)) => Ok(b.to_string()),
        (Kind::Flag, _) => bail!("a flag's {what} must be true or false, not {v}"),
        (Kind::Int, toml::Value::Integer(n)) => Ok(n.to_string()),
        (Kind::Int, _) => bail!("an int option's {what} must be an integer, not {v}"),
        (Kind::Str | Kind::Choice(_), toml::Value::String(s)) if names_placeholder(s) => bail!(
            "{what} {s:?} is not expanded: option values never are, so write the placeholder \
             where the option is read, as \"{{root}}/{{opt.NAME}}\""
        ),
        (Kind::Choice(c), toml::Value::String(s)) if !c.contains(s) => {
            bail!("{what} {s:?} is not one of {}", c.join(", "))
        }
        (Kind::Str | Kind::Choice(_), toml::Value::String(s)) => Ok(s.clone()),
        (Kind::Str | Kind::Choice(_), _) => bail!("{what} must be a string, not {v}"),
    }
}

/// Each option's value: from `given` (declared names, flags as `"true"`/`"false"`, each with
/// its source: `cli`, or the set that pinned it), else the first default source that yields
/// one. A bad value is an error, never a fall-through.
pub fn resolve(
    decls: &IndexMap<String, OptDecl>,
    given: &BTreeMap<String, OptionValue>,
    root: &Path,
    host: &Host,
    seen: &mut InputProvenance,
) -> anyhow::Result<BTreeMap<String, OptionValue>> {
    resolve_with(decls, given, root, host, seen, false)
}

/// As `resolve`, leaving out each option that no source gives a value, for `zox dev` to ask.
pub fn resolve_known(
    decls: &IndexMap<String, OptDecl>,
    given: &BTreeMap<String, OptionValue>,
    root: &Path,
    host: &Host,
    seen: &mut InputProvenance,
) -> anyhow::Result<BTreeMap<String, OptionValue>> {
    resolve_with(decls, given, root, host, seen, true)
}

fn resolve_with(
    decls: &IndexMap<String, OptDecl>,
    given: &BTreeMap<String, OptionValue>,
    root: &Path,
    host: &Host,
    seen: &mut InputProvenance,
    known_only: bool,
) -> anyhow::Result<BTreeMap<String, OptionValue>> {
    let mut out = BTreeMap::new();
    for (name, d) in decls {
        let found = value(d, given.get(name), root, host, seen)
            .and_then(|v| match v {
                None if !known_only => {
                    bail!("no value: every default source is unset, empty, or missing")
                }
                v => Ok(v),
            })
            .with_context(|| format!("option {name}"))?;
        if let Some((value, source)) = found {
            out.insert(name.clone(), OptionValue { value, source });
        }
    }
    Ok(out)
}

/// The option's value and its source, or `None` when no source gives one.
fn value(
    d: &OptDecl,
    given: Option<&OptionValue>,
    root: &Path,
    host: &Host,
    seen: &mut InputProvenance,
) -> anyhow::Result<Option<(String, String)>> {
    if let Some(v) = given {
        return Ok(Some((
            check(&d.kind, &v.value, &v.source)?,
            v.source.clone(),
        )));
    }
    for s in &d.default {
        let (raw, label) = match s {
            Source::Lit(v) => return Ok(Some((v.clone(), "default".into()))),
            Source::Env(name) => match host.var(name, seen) {
                Some(v) if !v.is_empty() => {
                    let v = v
                        .to_str()
                        .with_context(|| format!("env {name} is not UTF-8"))?;
                    (v.to_string(), format!("env:{name}"))
                }
                _ => continue,
            },
            // A flag tests only that the file exists, so its content is never read.
            Source::File(p) if d.kind == Kind::Flag => match locate(root, p, seen)? {
                Some(_) => {
                    // Keeps a content hash another option's read already recorded.
                    seen.files.entry(p.clone()).or_insert(Some(String::new()));
                    return Ok(Some(("true".into(), format!("file:{}", p.display()))));
                }
                None => continue,
            },
            // An empty file falls through, as an empty env var does.
            Source::File(p) => match read(root, p, seen)? {
                Some(text) if !text.is_empty() => (text, format!("file:{}", p.display())),
                _ => continue,
            },
            // ponytail: each dev source re-reads the file; read it once per plan if that shows up.
            Source::Dev(name) => match read(root, Path::new(crate::dev::SAVED), seen)? {
                Some(text) => match crate::dev::parse(&text)?.options.remove(name) {
                    Some(v) if !v.is_empty() => (v, format!("dev:{name}")),
                    _ => continue,
                },
                None => continue,
            },
        };
        // A source that yields anything sets a flag, except a saved answer, which is the value.
        let v = match (&d.kind, s) {
            (Kind::Flag, Source::Env(_) | Source::File(_)) => "true".into(),
            (_, Source::Dev(_)) => check(&d.kind, &raw, &label).map_err(|e| {
                anyhow!("{e}; `zox dev` saved it, so run `zox dev` to choose again")
            })?,
            _ => check(&d.kind, &raw, &label)?,
        };
        return Ok(Some((v, label)));
    }
    Ok((d.kind == Kind::Flag).then(|| ("false".into(), "default".into())))
}

pub(crate) fn check(kind: &Kind, v: &str, label: &str) -> anyhow::Result<String> {
    match kind {
        Kind::Str => Ok(v.into()),
        Kind::Flag if v == "true" || v == "false" => Ok(v.into()),
        Kind::Flag => bail!("{v:?} from {label} is not true or false"),
        Kind::Int => v
            .parse::<i64>()
            .map(|n| n.to_string())
            .map_err(|_| anyhow!("{v:?} from {label} is not an integer")),
        Kind::Choice(c) if c.iter().any(|x| x == v) => Ok(v.into()),
        Kind::Choice(c) => bail!("{v:?} from {label} is not one of {}", c.join(", ")),
    }
}

/// Whether `s` holds a placeholder that would expand were it a template: `{root}`, `{cpus}`,
/// `{tmp}`, `{posargs}`, `{matrix.KEY}`, or `{opt.NAME}`. Other braces, as in JSON, are plain text.
fn names_placeholder(s: &str) -> bool {
    s.split('{')
        .skip(1)
        .filter_map(|p| p.split_once('}'))
        .any(|(name, _)| {
            crate::template::VARS.contains(&name)
                || name.starts_with("matrix.")
                || name.starts_with("opt.")
        })
}

/// A `file` source's real path, or `None` if missing. A path that resolves outside the project
/// root, through a symlink, is an error rather than a read.
fn locate(root: &Path, rel: &Path, seen: &mut InputProvenance) -> anyhow::Result<Option<PathBuf>> {
    let path = root.join(rel);
    let real = match crate::sys::real_path(&path) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            seen.files.insert(rel.to_path_buf(), None);
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    if !real.starts_with(crate::sys::real_path(root)?) {
        bail!(
            "file {} resolves outside the project, to {}",
            rel.display(),
            real.display()
        );
    }
    Ok(Some(real))
}

/// A `file` source's trimmed content, or `None` if missing.
fn read(root: &Path, rel: &Path, seen: &mut InputProvenance) -> anyhow::Result<Option<String>> {
    let Some(real) = locate(root, rel, seen)? else {
        return Ok(None);
    };
    let bytes = std::fs::read(&real).with_context(|| format!("cannot read {}", real.display()))?;
    seen.files
        .insert(rel.to_path_buf(), Some(sha256_hex(&bytes)));
    let text =
        String::from_utf8(bytes).map_err(|_| anyhow!("file {} is not UTF-8", rel.display()))?;
    Ok(Some(text.trim().to_string()))
}

/// One line per option, as `zox run TASK --help` and `zox list` print them.
pub fn usage(decls: &IndexMap<String, OptDecl>) -> Vec<String> {
    decls
        .iter()
        .map(|(name, d)| {
            let mut s = format!("--{name}");
            match &d.kind {
                Kind::Flag => s = format!("--[no-]{name}"),
                Kind::Str => s.push_str(" <str>"),
                Kind::Int => s.push_str(" <int>"),
                Kind::Choice(c) => s.push_str(&format!(" <{}>", c.join("|"))),
            }
            if let Some(h) = &d.help {
                s.push_str(&format!("  {h}"));
            }
            if !d.default.is_empty() {
                let parts: Vec<String> = d
                    .default
                    .iter()
                    .map(|x| match x {
                        Source::Lit(v) => v.clone(),
                        Source::Env(n) => format!("env {n}"),
                        Source::File(p) => format!("file {}", p.display()),
                        Source::Dev(n) => format!("dev {n}"),
                    })
                    .collect();
                s.push_str(&format!(" [default: {}]", parts.join(", ")));
            }
            s
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cond::Host;
    use crate::ir::{InputProvenance, OptionValue, sha256_hex};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn raw(toml: &str) -> IndexMap<String, toml::Value> {
        toml::from_str(toml).unwrap()
    }

    fn decl(toml: &str) -> IndexMap<String, OptDecl> {
        decls(&raw(toml)).unwrap()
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

    type Resolved = (
        anyhow::Result<BTreeMap<String, OptionValue>>,
        InputProvenance,
    );

    fn run(
        d: &IndexMap<String, OptDecl>,
        cli: &[(&str, &str)],
        env: &[(&str, &str)],
        root: &Path,
    ) -> Resolved {
        let cli = cli
            .iter()
            .map(|(k, v)| {
                let (value, source) = (v.to_string(), "cli".into());
                (k.to_string(), OptionValue { value, source })
            })
            .collect();
        let mut seen = InputProvenance::default();
        (resolve(d, &cli, root, &host(env), &mut seen), seen)
    }

    fn val(r: Resolved, name: &str) -> (String, String) {
        let v = &r.0.unwrap()[name];
        (v.value.clone(), v.source.clone())
    }

    fn err(r: Resolved) -> String {
        format!("{:#}", r.0.unwrap_err())
    }

    fn pair(v: &str, s: &str) -> (String, String) {
        (v.into(), s.into())
    }

    #[test]
    fn decl_types() {
        let d = decl(
            r#"
f = { type = "flag" }
c = { choices = ["a", "b"], default = "a" }
s = { default = "x" }
i = { type = "int", default = 4 }
"#,
        );
        assert_eq!(d["f"].kind, Kind::Flag);
        assert!(d["f"].default.is_empty());
        assert_eq!(d["c"].kind, Kind::Choice(vec!["a".into(), "b".into()]));
        assert_eq!(d["s"].kind, Kind::Str);
        assert_eq!(d["i"].kind, Kind::Int);
        assert_eq!(d["i"].default, [Source::Lit("4".into())]);
    }

    #[test]
    fn decl_errors() {
        for (toml, fragment) in [
            (r#"Bad = { type = "flag" }"#, "option name"),
            (r#"1x = { type = "flag" }"#, "option name"),
            (r#"help = { type = "flag" }"#, "option name"),
            (r#"no-cache = { type = "flag" }"#, "option name"),
            (r#"x = { type = "str" }"#, "needs a default"),
            (r#"x = { type = "choice" }"#, "choices"),
            (
                r#"x = { type = "str", choices = ["a"], default = "a" }"#,
                "choices",
            ),
            (r#"x = { choices = ["a"], default = "b" }"#, "\"b\""),
            (r#"x = { type = "int", default = "4" }"#, "integer"),
            (r#"x = { type = "flag", default = "yes" }"#, "true or false"),
            (
                r#"x = { default = { file = "../x" } }"#,
                "inside the project",
            ),
            (
                r#"x = { default = { file = "/etc/x" } }"#,
                "inside the project",
            ),
            (r#"x = { default = "a", bogus = 1 }"#, "bogus"),
            (r#"x = { default = "{root}/build" }"#, "not expanded"),
        ] {
            let e = format!("{:#}", decls(&raw(toml)).unwrap_err());
            assert!(e.contains(fragment), "{toml}: {e}");
        }
    }

    #[test]
    fn default_sources_in_order() {
        let d = decl(r#"x = { default = [{ env = "A" }, { file = "f" }, "lit"] }"#);
        let dir = TempDir::new().unwrap();
        let r = run(&d, &[], &[], dir.path());
        assert_eq!(r.1.env["A"], None);
        assert_eq!(r.1.files[Path::new("f")], None);
        assert_eq!(val(r, "x"), pair("lit", "default"));

        fs::write(dir.path().join("f"), "  v \n").unwrap();
        let r = run(&d, &[], &[], dir.path());
        assert_eq!(r.1.files[Path::new("f")], Some(sha256_hex(b"  v \n")));
        assert_eq!(val(r, "x"), pair("v", "file:f"));

        let r = run(&d, &[], &[("A", "x")], dir.path());
        assert_eq!(r.1.env["A"], Some(sha256_hex(b"x")));
        assert!(r.1.files.is_empty());
        assert_eq!(val(r, "x"), pair("x", "env:A"));
    }

    #[test]
    fn empty_env_falls_through() {
        let dir = TempDir::new().unwrap();
        let d = decl(r#"x = { default = [{ env = "A" }, "z"] }"#);
        assert_eq!(
            val(run(&d, &[], &[("A", "")], dir.path()), "x"),
            pair("z", "default")
        );
        let d = decl(r#"check = { type = "flag", default = { env = "CI" } }"#);
        let off = run(&d, &[], &[("CI", "")], dir.path());
        assert_eq!(val(off, "check"), pair("false", "default"));
        let on = run(&d, &[], &[("CI", "false")], dir.path());
        assert_eq!(val(on, "check"), pair("true", "env:CI"));
    }

    #[test]
    fn cli_wins() {
        let dir = TempDir::new().unwrap();
        let d = decl(r#"device = { choices = ["a", "b"], default = [{ env = "D" }, "a"] }"#);
        let r = run(&d, &[("device", "b")], &[("D", "a")], dir.path());
        assert!(r.1.env.is_empty());
        assert_eq!(val(r, "device"), pair("b", "cli"));
    }

    #[test]
    fn bad_values_fail_closed() {
        let dir = TempDir::new().unwrap();
        let d = decl(r#"device = { choices = ["a", "b"], default = "a" }"#);
        let e = err(run(&d, &[("device", "c")], &[], dir.path()));
        assert!(
            e.contains("device") && e.contains("\"c\"") && e.contains("cli"),
            "{e}"
        );

        let d = decl(r#"w = { type = "int", default = [{ env = "W" }, 4] }"#);
        let e = err(run(&d, &[], &[("W", "x")], dir.path()));
        assert!(e.contains("env:W"), "{e}");

        fs::write(dir.path().join("f"), "z\n").unwrap();
        let d = decl(r#"c = { choices = ["a"], default = [{ file = "f" }, "a"] }"#);
        let e = err(run(&d, &[], &[], dir.path()));
        assert!(e.contains("file:f"), "{e}");
    }

    #[test]
    fn flag_file_source_tests_existence_only() {
        let dir = TempDir::new().unwrap();
        let d = decl(r#"m = { type = "flag", default = { file = "marker" } }"#);
        fs::create_dir(dir.path().join("marker")).unwrap();
        let r = run(&d, &[], &[], dir.path());
        assert_eq!(r.1.files[Path::new("marker")], Some(String::new()));
        assert_eq!(val(r, "m"), pair("true", "file:marker"));
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("marker"), [0xff, 0xfe]).unwrap();
        assert_eq!(
            val(run(&d, &[], &[], dir.path()), "m"),
            pair("true", "file:marker")
        );
    }

    #[test]
    fn flag_file_check_keeps_a_recorded_hash() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("marker"), "cpu").unwrap();
        let d = decl(
            r#"
value = { default = { file = "marker" } }
present = { type = "flag", default = { file = "marker" } }
"#,
        );
        let r = run(&d, &[], &[], dir.path());
        assert_eq!(r.1.files[Path::new("marker")], Some(sha256_hex(b"cpu")));
    }

    #[test]
    fn brace_defaults_are_literal_unless_they_name_a_placeholder() {
        for ok in [r#"{"mode":"fast"}"#, "a{2,3}", "{}", "{x}"] {
            let d = decl(&format!("x = {{ default = '{ok}' }}"));
            assert_eq!(d["x"].default, [Source::Lit(ok.into())], "{ok}");
        }
        for bad in [
            "{root}/build",
            "{opt.y}",
            "-n{cpus}",
            "{tmp}/x",
            "{matrix.python}",
            "{posargs}",
        ] {
            let e = format!(
                "{:#}",
                decls(&raw(&format!("x = {{ default = '{bad}' }}"))).unwrap_err()
            );
            assert!(e.contains("not expanded"), "{bad}: {e}");
        }
    }

    #[test]
    fn empty_file_falls_through() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(".cuda-version"), " \n").unwrap();
        let d = decl(
            r#"d = { choices = ["cpu", "cu126"], default = [{ file = ".cuda-version" }, "cpu"] }"#,
        );
        let r = run(&d, &[], &[], dir.path());
        assert_eq!(
            r.1.files[Path::new(".cuda-version")],
            Some(sha256_hex(b" \n"))
        );
        assert_eq!(val(r, "d"), pair("cpu", "default"));
    }

    #[cfg(unix)]
    #[test]
    fn file_source_cannot_leave_root() {
        let (dir, outside) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        fs::write(outside.path().join("secret"), "a").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("f")).unwrap();
        let d = decl(r#"x = { default = [{ file = "f" }, "a"] }"#);
        let e = err(run(&d, &[], &[], dir.path()));
        assert!(e.contains("outside the project"), "{e}");
    }

    #[test]
    fn no_value_errors() {
        let dir = TempDir::new().unwrap();
        let d = decl(r#"x = { default = [{ env = "A" }] }"#);
        let e = err(run(&d, &[], &[], dir.path()));
        assert!(e.contains("no value"), "{e}");
    }

    fn saved(dir: &Path, text: &str) {
        fs::create_dir_all(dir.join(".zox")).unwrap();
        fs::write(dir.join(crate::dev::SAVED), text).unwrap();
    }

    const DEVICE: &str =
        r#"device = { choices = ["cpu", "cu130"], default = [{ dev = "device" }, "cpu"] }"#;

    #[test]
    fn dev_source_reads_saved_answers() {
        let dir = TempDir::new().unwrap();
        saved(dir.path(), "[options]\ndevice = \"cu130\"\n");
        let r = run(&decl(DEVICE), &[], &[], dir.path());
        assert!(r.1.files[Path::new(crate::dev::SAVED)].is_some());
        assert_eq!(val(r, "device"), pair("cu130", "dev:device"));
    }

    #[test]
    fn dev_source_falls_through_when_missing() {
        let dir = TempDir::new().unwrap();
        let r = run(&decl(DEVICE), &[], &[], dir.path());
        assert_eq!(r.1.files[Path::new(crate::dev::SAVED)], None);
        assert_eq!(val(r, "device"), pair("cpu", "default"));
        saved(dir.path(), "[options]\nother = \"x\"\ndevice = \"\"\n");
        assert_eq!(
            val(run(&decl(DEVICE), &[], &[], dir.path()), "device"),
            pair("cpu", "default")
        );
    }

    #[test]
    fn dev_source_flag_reads_false_literally() {
        let dir = TempDir::new().unwrap();
        saved(dir.path(), "[options]\ngpu = \"false\"\n");
        let d = decl(r#"gpu = { type = "flag", default = [{ dev = "gpu" }] }"#);
        assert_eq!(
            val(run(&d, &[], &[], dir.path()), "gpu"),
            pair("false", "dev:gpu")
        );
    }

    #[test]
    fn dev_source_bad_value_fails_closed() {
        let dir = TempDir::new().unwrap();
        saved(dir.path(), "[options]\ndevice = \"cu999\"\n");
        let e = err(run(&decl(DEVICE), &[], &[], dir.path()));
        assert!(e.contains("cu999") && e.contains("dev:device"), "{e}");
        assert!(e.contains("run `zox dev` to choose again"), "{e}");
    }

    #[test]
    fn dev_source_bad_toml_names_the_file() {
        let dir = TempDir::new().unwrap();
        saved(dir.path(), "options = 3\n");
        let e = err(run(&decl(DEVICE), &[], &[], dir.path()));
        assert!(
            e.contains(".zox/dev.toml") && e.contains("delete it to be asked again"),
            "{e}"
        );
    }

    #[test]
    fn usage_lines() {
        let d = decl(
            r#"
check = { type = "flag", default = { env = "CI" }, help = "Check only" }
device = { choices = ["cpu", "cu126"], default = [{ env = "D" }, "cpu"] }
workers = { type = "int", default = 4 }
gpu = { type = "flag", default = { dev = "gpu" } }
"#,
        );
        assert_eq!(
            usage(&d),
            [
                "--[no-]check  Check only [default: env CI]",
                "--device <cpu|cu126> [default: env D, cpu]",
                "--workers <int> [default: 4]",
                "--[no-]gpu [default: dev gpu]",
            ]
        );
    }
}
