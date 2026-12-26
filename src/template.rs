//! Placeholder expansion. Plan time expands `{matrix.KEY}`, `{opt.NAME}`, and `{root}`;
//! dispatch time expands `{cpus}` and `{tmp}`. `{{`/`}}` are literal braces.

use anyhow::{Context, anyhow, bail};
use indexmap::IndexMap;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

/// The placeholders with fixed names: `{root}`, `{cpus}`, `{tmp}` and `{posargs}`.
pub(crate) const VARS: [&str; 4] = [ROOT, CPUS, TMP, POSARGS];
const ROOT: &str = "root";
const CPUS: &str = "cpus";
const TMP: &str = "tmp";
const POSARGS: &str = "posargs";
/// The placeholders that name a matrix key or an option: `{matrix.KEY}` and `{opt.NAME}`.
#[cfg(test)]
pub(crate) const PREFIXES: [&str; 2] = [MATRIX, OPT];
const MATRIX: &str = "matrix.";
const OPT: &str = "opt.";

/// Plan-time values for one matrix cell.
pub struct Vars<'a> {
    pub matrix: &'a BTreeMap<String, String>,
    /// Resolved option values; a flag's is `true` or `false`.
    pub options: &'a BTreeMap<String, String>,
    pub root: &'a Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `cwd`, `packages`, `python`, `depends_on`: fully expanded and unescaped at plan time.
    Final,
    /// `argv` tokens: `{cpus}`, `{tmp}`, `{posargs}`, and escapes survive until dispatch.
    Argv,
    /// `env` values: `{cpus}`, `{tmp}` and escapes survive until dispatch; `{posargs}` is an
    /// error.
    Env,
}

enum Tok<'a> {
    Text(&'a str),
    Open,
    Close,
    Var(&'a str),
}

fn scan(s: &str) -> anyhow::Result<Vec<Tok<'_>>> {
    let mut toks = Vec::new();
    let (mut rest, mut start) = (s, 0);
    while let Some(i) = rest.find(['{', '}']) {
        if i > 0 {
            toks.push(Tok::Text(&rest[..i]));
        }
        let tail = &rest[i..];
        let used = if tail.starts_with("{{") {
            toks.push(Tok::Open);
            2
        } else if tail.starts_with("}}") {
            toks.push(Tok::Close);
            2
        } else if tail.starts_with('}') {
            bail!(
                "unmatched '}}' at byte {} in {s:?} (write '}}}}' for a literal brace)",
                start + i
            );
        } else {
            match tail[1..].find(['{', '}']) {
                Some(j) if tail.as_bytes()[1 + j] == b'}' => {
                    toks.push(Tok::Var(&tail[1..1 + j]));
                    j + 2
                }
                _ => bail!(
                    "unmatched '{{' at byte {} in {s:?} (write '{{{{' for a literal brace)",
                    start + i
                ),
            }
        };
        start += i + used;
        rest = &tail[used..];
    }
    if !rest.is_empty() {
        toks.push(Tok::Text(rest));
    }
    Ok(toks)
}

/// A config string parsed once, for the mode it was validated in: its placeholders name matrix
/// keys and options in scope, in a field that allows them.
#[derive(Debug, Clone)]
pub struct Template {
    src: String,
    mode: Mode,
    parts: Vec<Part>,
}

#[derive(Debug, Clone)]
enum Part {
    /// Literal text, braces unescaped.
    Text(String),
    Root,
    Cpus,
    Tmp,
    Posargs,
    Matrix(String),
    Opt(String),
}

impl Template {
    /// Checks `s` for syntax, for the matrix keys and options declared where it is written
    /// (`None` allows none; only their names matter), and for `mode`: `{cpus}` and `{tmp}` only in
    /// argv and env values, `{posargs}` only as a whole argv token.
    pub fn parse<O>(
        s: &str,
        mode: Mode,
        matrix: Option<&IndexMap<String, Vec<String>>>,
        options: Option<&IndexMap<String, O>>,
    ) -> anyhow::Result<Template> {
        let mut parts = Vec::new();
        for tok in scan(s)? {
            let part = match tok {
                Tok::Text(t) => Part::Text(t.into()),
                Tok::Open => Part::Text("{".into()),
                Tok::Close => Part::Text("}".into()),
                Tok::Var(ROOT) => Part::Root,
                Tok::Var(CPUS) if mode != Mode::Final => Part::Cpus,
                Tok::Var(CPUS) => bail!("{{cpus}} is only allowed in argv and env values: {s:?}"),
                Tok::Var(TMP) if mode != Mode::Final => Part::Tmp,
                Tok::Var(TMP) => return Err(misplaced_tmp(s)),
                Tok::Var(POSARGS) if mode == Mode::Argv && s == "{posargs}" => Part::Posargs,
                Tok::Var(POSARGS) if mode == Mode::Argv => {
                    bail!("{{posargs}} must be a whole argv token, not part of {s:?}")
                }
                Tok::Var(POSARGS) => {
                    bail!("{{posargs}} is only allowed as a whole argv token: {s:?}")
                }
                Tok::Var(name) => match (name.strip_prefix(MATRIX), name.strip_prefix(OPT)) {
                    (Some(k), _) if matrix.is_some_and(|m| m.contains_key(k)) => {
                        Part::Matrix(k.into())
                    }
                    (Some(k), _) => bail!("unknown matrix key {k:?} in {s:?}"),
                    (_, Some(o)) if options.is_some_and(|d| d.contains_key(o)) => {
                        Part::Opt(o.into())
                    }
                    (_, Some(o)) => bail!("unknown option {o:?} in {s:?}"),
                    _ => bail!("unknown placeholder {{{name}}} in {s:?}"),
                },
            };
            match (parts.last_mut(), part) {
                (Some(Part::Text(prev)), Part::Text(t)) => prev.push_str(&t),
                (_, part) => parts.push(part),
            }
        }
        Ok(Template {
            src: s.into(),
            mode,
            parts,
        })
    }

    /// The text for the IR, in the mode it was parsed for: raw in `Final`; in `Argv` and `Env`,
    /// text and values escaped, and `{cpus}`, `{tmp}` and `{posargs}` kept for later. `v` must
    /// hold every matrix key and option this template was validated against: a missing one panics.
    pub fn render(&self, v: &Vars) -> String {
        let mut out = String::new();
        for p in &self.parts {
            let value: Cow<str> = match p {
                Part::Text(t) => t.into(),
                Part::Root => v.root.to_string_lossy(),
                Part::Matrix(k) => v.matrix[k].as_str().into(),
                Part::Opt(o) => v.options[o].as_str().into(),
                Part::Cpus => "{cpus}".into(),
                Part::Tmp => "{tmp}".into(),
                Part::Posargs => "{posargs}".into(),
            };
            match (self.mode, p) {
                (_, Part::Cpus | Part::Tmp | Part::Posargs) | (Mode::Final, _) => {
                    out.push_str(&value)
                }
                _ => out.push_str(&escape(&value)),
            }
        }
        out
    }

    /// The options this template reads, in order; a name read twice appears twice.
    pub fn options(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|p| match p {
            Part::Opt(o) => Some(o.as_str()),
            _ => None,
        })
    }

    pub fn reads_option(&self) -> bool {
        self.options().next().is_some()
    }

    /// Whether this is exactly the `{posargs}` token, which splices the posargs.
    pub fn is_posargs(&self) -> bool {
        matches!(self.parts.as_slice(), [Part::Posargs])
    }

    /// An error if this names `{tmp}`, for commands that run in no task.
    pub fn check_no_tmp(&self) -> anyhow::Result<()> {
        match self.parts.iter().any(|p| matches!(p, Part::Tmp)) {
            true => Err(misplaced_tmp(&self.src)),
            false => Ok(()),
        }
    }

    pub fn src(&self) -> &str {
        &self.src
    }
}

fn misplaced_tmp(s: &str) -> anyhow::Error {
    anyhow!("{{tmp}} is only allowed in a task's argv and env values: {s:?}")
}

/// Doubles every brace, so the text passes through a later expansion unchanged.
pub fn escape(s: &str) -> String {
    s.replace('{', "{{").replace('}', "}}")
}

/// Dispatch-time pass over an `Argv` or `Env` string: expands `{cpus}` and `{tmp}`, the task's
/// temp directory, and unescapes braces.
pub fn dispatch(s: &str, cpus: usize, tmp: Option<&str>) -> anyhow::Result<String> {
    let mut out = String::with_capacity(s.len());
    for tok in scan(s)? {
        match tok {
            Tok::Text(t) => out.push_str(t),
            Tok::Open => out.push('{'),
            Tok::Close => out.push('}'),
            Tok::Var(CPUS) => out.push_str(&cpus.to_string()),
            Tok::Var(TMP) => out.push_str(tmp.context("{tmp} needs a task")?),
            Tok::Var(name) => bail!("{{{name}}} cannot be expanded at dispatch: {s:?}"),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses `s` where matrix keys `django` and `k` and option `dir` are declared.
    fn parsed(s: &str, mode: Mode) -> anyhow::Result<Template> {
        let matrix = IndexMap::from([
            ("django".to_string(), vec!["5.0".to_string()]),
            ("k".into(), vec!["a{b".into()]),
        ]);
        let options = IndexMap::from([("dir".to_string(), ())]);
        Template::parse(s, mode, Some(&matrix), Some(&options))
    }

    fn template(s: &str, mode: Mode) -> Template {
        parsed(s, mode).unwrap()
    }

    fn render(s: &str, mode: Mode) -> String {
        let matrix = BTreeMap::from([
            ("django".to_string(), "5.0".to_string()),
            ("k".into(), "a{b".into()),
        ]);
        let options = BTreeMap::from([("dir".to_string(), "x{y}".to_string())]);
        template(s, mode).render(&Vars {
            matrix: &matrix,
            options: &options,
            root: Path::new("/p{q"),
        })
    }

    fn parse_err(s: &str, mode: Mode) -> String {
        parsed(s, mode).unwrap_err().to_string()
    }

    #[test]
    fn render_escapes_values_by_mode() {
        assert_eq!(render("{matrix.k}", Mode::Argv), "a{{b");
        assert_eq!(render("{matrix.k}", Mode::Final), "a{b");
        assert_eq!(render("{opt.dir}", Mode::Env), "x{{y}}");
        assert_eq!(render("--dir={opt.dir}", Mode::Final), "--dir=x{y}");
        assert_eq!(render("{root}/x", Mode::Argv), "/p{{q/x");
        assert_eq!(render("{root}/x", Mode::Final), "/p{q/x");
        assert_eq!(render("{{x}}", Mode::Argv), "{{x}}");
        assert_eq!(render("{{x}}", Mode::Final), "{x}");
        assert_eq!(render("-n{cpus}", Mode::Argv), "-n{cpus}");
        assert_eq!(render("{cpus}", Mode::Env), "{cpus}");
        assert_eq!(render("--dir={tmp}/x", Mode::Argv), "--dir={tmp}/x");
        assert_eq!(render("{tmp}", Mode::Env), "{tmp}");
        assert_eq!(
            render("django~={matrix.django}.0", Mode::Final),
            "django~=5.0.0"
        );
    }

    #[test]
    fn parse_rejects_by_mode_and_scope() {
        for (s, mode, frag) in [
            ("{matrix.nope}", Mode::Final, "unknown matrix key"),
            ("{opt.nope}", Mode::Final, "unknown option \"nope\""),
            ("{bogus}", Mode::Argv, "unknown placeholder"),
            ("a{b", Mode::Final, "unmatched"),
            ("a}b", Mode::Final, "unmatched"),
            ("-n{cpus}", Mode::Final, "{cpus}"),
            (
                "{tmp}/x",
                Mode::Final,
                "{tmp} is only allowed in a task's argv and env values",
            ),
            ("{posargs}", Mode::Env, "whole argv token"),
            ("{posargs}", Mode::Final, "whole argv token"),
            ("--x={posargs}", Mode::Argv, "must be a whole argv token"),
        ] {
            let e = parse_err(s, mode);
            assert!(e.contains(frag), "{s}: {e}");
        }
        let bare = |s: &str| Template::parse::<()>(s, Mode::Env, None, None);
        let e = |s: &str| bare(s).unwrap_err().to_string();
        assert!(e("{matrix.django}").contains("unknown matrix key"));
        assert!(e("{opt.dir}").contains("unknown option"));
        let ok = bare("{root}-{cpus}").unwrap();
        assert_eq!(ok.src(), "{root}-{cpus}");
    }

    #[test]
    fn reads_option_is_exact() {
        assert!(template("{opt.dir}", Mode::Final).reads_option());
        assert!(!template("{{opt.dir}}", Mode::Final).reads_option());
        assert!(!template("a{matrix.k}", Mode::Final).reads_option());
    }

    #[test]
    fn is_posargs_only_for_the_token() {
        assert!(template("{posargs}", Mode::Argv).is_posargs());
        assert!(!template("{{posargs}}", Mode::Argv).is_posargs());
        assert!(!template("x", Mode::Argv).is_posargs());
        assert_eq!(render("{posargs}", Mode::Argv), "{posargs}");
        assert_eq!(render("{{posargs}}", Mode::Argv), "{{posargs}}");
        assert_eq!(render("{{posargs}}", Mode::Env), "{{posargs}}");
    }

    #[test]
    fn dispatch_expands_cpus_and_tmp_and_unescapes() {
        let tmp = Some("/c/{t}");
        assert_eq!(dispatch("-n{cpus}", 4, tmp).unwrap(), "-n4");
        assert_eq!(dispatch("{{cpus}}", 4, tmp).unwrap(), "{cpus}");
        assert_eq!(dispatch("case[{{a}}]", 1, None).unwrap(), "case[{a}]");
        assert_eq!(dispatch("-d={tmp}/x", 1, tmp).unwrap(), "-d=/c/{t}/x");
        assert_eq!(dispatch("{{tmp}}", 1, tmp).unwrap(), "{tmp}");
        assert!(dispatch("{tmp}", 1, None).is_err());
        assert!(dispatch("{root}", 1, tmp).is_err());
    }

    #[test]
    fn escape_doubles_braces() {
        assert_eq!(escape("a{b}c"), "a{{b}}c");
    }
}
