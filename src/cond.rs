//! Conditions: `when`/`unless` tables that keep or drop a config element, and
//! the host facts they and option defaults read.

use crate::ir::{InputProvenance, sha256_hex};
use crate::options::{Kind, OptDecl};
use crate::template::{Mode, Template};
use anyhow::{Context, bail};
use indexmap::IndexMap;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

/// The groups a condition key starts with: `opt.NAME`, `matrix.KEY`, `env.NAME`, `host.os`.
pub(crate) const GROUPS: [&str; 4] = [OPT, MATRIX, ENV, HOST];
const OPT: &str = "opt";
const MATRIX: &str = "matrix";
const ENV: &str = "env";
const HOST: &str = "host";
/// The keys under `host`.
#[cfg(test)]
pub(crate) const HOST_KEYS: [&str; 2] = [OS, ARCH];
const OS: &str = "os";
const ARCH: &str = "arch";
/// The condition key that tests whether arguments were given after `--`.
pub(crate) const POSARGS: &str = "posargs";
/// The keys of a conditional list item, `{ add, when, unless, else }`; a gate's `when` and
/// `unless` apply to every conditional element.
#[cfg(test)]
pub(crate) const ITEM_KEYS: [&str; 4] = [ADD, ELSE, WHEN, UNLESS];
const ADD: &str = "add";
const ELSE: &str = "else";
const WHEN: &str = "when";
const UNLESS: &str = "unless";

/// Values `std::env::consts` can report, so a typo such as `darwin` or `arm64` is an error
/// rather than a condition that never matches.
pub(crate) const OSES: [&str; 11] = [
    "linux",
    "macos",
    "windows",
    "ios",
    "android",
    "freebsd",
    "netbsd",
    "openbsd",
    "dragonfly",
    "solaris",
    "illumos",
];
pub(crate) const ARCHES: [&str; 13] = [
    "x86",
    "x86_64",
    "arm",
    "aarch64",
    "loongarch64",
    "m68k",
    "mips",
    "mips64",
    "powerpc",
    "powerpc64",
    "riscv64",
    "s390x",
    "sparc64",
];

/// The host facts a plan may read. Tests build one directly instead of changing the process env.
pub struct Host {
    pub env: BTreeMap<String, OsString>,
    pub os: String,
    pub arch: String,
}

impl Host {
    pub fn current() -> Host {
        Host {
            env: std::env::vars_os()
                .filter_map(|(k, v)| Some((crate::sys::env_name(k.to_str()?).into_owned(), v)))
                .collect(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
        }
    }

    /// An env var's value, recording its SHA-256, or `None` if unset, as provenance.
    pub fn var(&self, name: &str, seen: &mut InputProvenance) -> Option<&OsStr> {
        let v = self
            .env
            .get(&*crate::sys::env_name(name))
            .map(OsString::as_os_str);
        seen.env
            .insert(name.into(), v.map(|v| sha256_hex(v.as_encoded_bytes())));
        v
    }
}

/// What a condition may test where it is written; `None` (or `posargs: false`) rejects that key.
pub struct Scope<'a> {
    pub options: Option<&'a IndexMap<String, OptDecl>>,
    pub matrix: Option<&'a IndexMap<String, Vec<String>>>,
    pub posargs: bool,
}

/// The values one task's conditions are evaluated against.
pub struct Facts<'a> {
    pub host: &'a Host,
    pub seen: &'a mut InputProvenance,
    pub matrix: &'a BTreeMap<String, String>,
    pub options: &'a BTreeMap<String, String>,
    pub posargs: bool,
}

enum Key {
    Opt(String),
    Matrix(String),
    Env(String),
    Os,
    Arch,
    Posargs,
}

enum Want {
    /// `env.NAME = true`/`false`: set (even to an empty value) or unset.
    Set(bool),
    /// An exact value; flags and `posargs` compare as `"true"`/`"false"`.
    Is(String),
}

struct Test {
    key: Key,
    wants: Vec<Want>,
}

impl Test {
    fn matches(&self, f: &mut Facts) -> bool {
        let host = f.host;
        let have = match &self.key {
            Key::Env(name) => {
                let v = host.var(name, f.seen);
                return self.wants.iter().any(|w| match w {
                    Want::Set(b) => v.is_some() == *b,
                    Want::Is(s) => v == Some(OsStr::new(s)),
                });
            }
            Key::Opt(name) => f.options.get(name).map(String::as_str),
            Key::Matrix(key) => f.matrix.get(key).map(String::as_str),
            Key::Os => Some(host.os.as_str()),
            Key::Arch => Some(host.arch.as_str()),
            Key::Posargs => Some(if f.posargs { "true" } else { "false" }),
        };
        self.wants
            .iter()
            .any(|w| matches!(w, Want::Is(s) if Some(s.as_str()) == have))
    }
}

/// An element's `when` and `unless`: kept only if every `when` key matches, and not every
/// `unless` key does. `unless` is the exact negation of `when`, so a table always means "all of
/// these hold".
#[derive(Default)]
pub struct Gate {
    when: Vec<Test>,
    unless: Vec<Test>,
}

impl Gate {
    /// Removes `when` and `unless` from `t` and parses them.
    pub fn take(t: &mut toml::Table, s: &Scope) -> anyhow::Result<Gate> {
        let mut parse = |key: &str| match t.remove(key) {
            Some(v) => tests(&v, s).with_context(|| format!("in {key}")),
            None => Ok(vec![]),
        };
        Ok(Gate {
            when: parse(WHEN)?,
            unless: parse(UNLESS)?,
        })
    }

    /// A bare condition table, as `default` takes.
    pub fn when(v: &toml::Value, s: &Scope) -> anyhow::Result<Gate> {
        Ok(Gate {
            when: tests(v, s)?,
            unless: vec![],
        })
    }

    pub fn keeps(&self, f: &mut Facts) -> bool {
        self.when.iter().all(|t| t.matches(f))
            && (self.unless.is_empty() || !self.unless.iter().all(|t| t.matches(f)))
    }

    /// No `when` or `unless`: always kept.
    pub fn is_empty(&self) -> bool {
        self.when.is_empty() && self.unless.is_empty()
    }
}

fn tests(v: &toml::Value, s: &Scope) -> anyhow::Result<Vec<Test>> {
    let toml::Value::Table(t) = v else {
        bail!("a condition must be a table, not {v}");
    };
    let mut out = Vec::new();
    for (group, v) in t {
        if group == POSARGS {
            if !s.posargs {
                bail!("posargs is not allowed here");
            }
            let wants = wants(POSARGS, v, |v| match v {
                toml::Value::Boolean(b) => Ok(Want::Is(b.to_string())),
                _ => bail!("posargs takes true or false, not {v}"),
            })?;
            out.push(Test {
                key: Key::Posargs,
                wants,
            });
            continue;
        }
        if !GROUPS.contains(&group.as_str()) {
            bail!(
                "unknown condition key {group:?}; use opt.NAME, matrix.KEY, env.NAME, host.os, \
                 host.arch, or posargs"
            );
        }
        let toml::Value::Table(names) = v else {
            bail!("{group} must be written {group}.NAME = value");
        };
        for (name, v) in names {
            let label = format!("{group}.{name}");
            let test = match group.as_str() {
                OPT => opt(&label, name, v, s)?,
                MATRIX => matrix(&label, name, v, s)?,
                ENV => Test {
                    key: Key::Env(name.clone()),
                    wants: wants(&label, v, |v| match v {
                        toml::Value::Boolean(b) => Ok(Want::Set(*b)),
                        toml::Value::String(s) => Ok(Want::Is(s.clone())),
                        _ => bail!("{label} takes true, false, or a string, not {v}"),
                    })?,
                },
                _ => {
                    let (key, valid): (Key, &[&str]) = match name.as_str() {
                        OS => (Key::Os, &OSES),
                        ARCH => (Key::Arch, &ARCHES),
                        _ => bail!("unknown condition key {label}; use host.os or host.arch"),
                    };
                    let wants = wants(&label, v, |v| match v {
                        toml::Value::String(s) if valid.contains(&s.as_str()) => {
                            Ok(Want::Is(s.clone()))
                        }
                        _ => bail!("{label}: {v} is not one of {}", valid.join(", ")),
                    })?;
                    Test { key, wants }
                }
            };
            out.push(test);
        }
    }
    Ok(out)
}

/// A condition value, or a list of them that matches any one.
fn wants(
    label: &str,
    v: &toml::Value,
    one: impl Fn(&toml::Value) -> anyhow::Result<Want>,
) -> anyhow::Result<Vec<Want>> {
    match v {
        toml::Value::Array(a) if a.is_empty() => bail!("{label} has an empty list of values"),
        toml::Value::Array(a) => a.iter().map(one).collect(),
        v => Ok(vec![one(v)?]),
    }
}

fn opt(label: &str, name: &str, v: &toml::Value, s: &Scope) -> anyhow::Result<Test> {
    let Some(options) = s.options else {
        bail!("{label} is not allowed here");
    };
    let Some(d) = options.get(name) else {
        bail!("unknown option {name:?} in {label}");
    };
    let wants = wants(label, v, |v| match (&d.kind, v) {
        (Kind::Flag, toml::Value::Boolean(b)) => Ok(Want::Is(b.to_string())),
        (Kind::Flag, _) => bail!("{label} is a flag: compare it with true or false, not {v}"),
        (Kind::Int, toml::Value::Integer(n)) => Ok(Want::Is(n.to_string())),
        (Kind::Int, _) => bail!("{label} is an int option: compare it with an integer, not {v}"),
        (Kind::Choice(c), toml::Value::String(x)) if !c.contains(x) => {
            bail!("{label}: {x:?} is not one of {}", c.join(", "))
        }
        (Kind::Str | Kind::Choice(_), toml::Value::String(x)) => Ok(Want::Is(x.clone())),
        (Kind::Str | Kind::Choice(_), _) => bail!("{label}: compare it with a string, not {v}"),
    })?;
    Ok(Test {
        key: Key::Opt(name.into()),
        wants,
    })
}

fn matrix(label: &str, key: &str, v: &toml::Value, s: &Scope) -> anyhow::Result<Test> {
    let Some(matrix) = s.matrix else {
        bail!("{label} is not allowed here");
    };
    let Some(values) = matrix.get(key) else {
        bail!("unknown matrix key {key:?} in {label}");
    };
    let wants = wants(label, v, |v| match v {
        toml::Value::String(x) if values.contains(x) => Ok(Want::Is(x.clone())),
        toml::Value::String(x) => bail!("{label}: {x:?} is not one of {}", values.join(", ")),
        _ => bail!("{label}: compare it with a string, not {v}"),
    })?;
    Ok(Test {
        key: Key::Matrix(key.into()),
        wants,
    })
}

/// One list entry, env value, or dependency: its values, kept or dropped together.
pub struct Item {
    pub values: Vec<Template>,
    /// A list item's `else`: its values when the gate drops it.
    pub otherwise: Vec<Template>,
    pub gate: Gate,
}

/// List entries: each a string, or `{ add = [strings], when, unless, else = [strings] }`, every
/// string a template for `mode`.
pub fn list(v: &[toml::Value], s: &Scope, mode: Mode) -> anyhow::Result<Vec<Item>> {
    let strings = |key: &str, v: &toml::Value| -> anyhow::Result<Vec<String>> {
        v.clone()
            .try_into()
            .ok()
            .with_context(|| format!("{key} must be a list of strings"))
    };
    v.iter()
        .map(|e| match e {
            toml::Value::String(x) => plain(x, s, mode),
            toml::Value::Table(t) => {
                let mut t = t.clone();
                let otherwise = match t.remove(ELSE) {
                    Some(v) => templates(&strings(ELSE, &v)?, s, mode)?,
                    None => vec![],
                };
                let item = gated(&t, ADD, s, mode, |v| strings(ADD, v))?;
                Ok(Item { otherwise, ..item })
            }
            other => bail!(
                "a list item must be a string or {{ add = [...], when, unless, else }}, not {other}"
            ),
        })
        .collect()
}

/// A single value: a string, or `{ <key> = "...", when, unless }`, a template for `mode`.
pub fn one(v: &toml::Value, key: &str, s: &Scope, mode: Mode) -> anyhow::Result<Item> {
    match v {
        toml::Value::String(x) => plain(x, s, mode),
        toml::Value::Table(t) => gated(t, key, s, mode, |v| match v {
            toml::Value::String(x) => Ok(vec![x.clone()]),
            _ => bail!("{key} must be a string, not {v}"),
        }),
        other => bail!("expected a string or {{ {key} = \"...\", when, unless }}, not {other}"),
    }
}

fn templates(v: &[String], s: &Scope, mode: Mode) -> anyhow::Result<Vec<Template>> {
    v.iter()
        .map(|x| Template::parse(x, mode, s.matrix, s.options))
        .collect()
}

fn plain(x: &str, s: &Scope, mode: Mode) -> anyhow::Result<Item> {
    Ok(Item {
        values: vec![Template::parse(x, mode, s.matrix, s.options)?],
        otherwise: vec![],
        gate: Gate::default(),
    })
}

fn gated(
    t: &toml::Table,
    key: &str,
    s: &Scope,
    mode: Mode,
    values: impl Fn(&toml::Value) -> anyhow::Result<Vec<String>>,
) -> anyhow::Result<Item> {
    let mut t = t.clone();
    let gate = Gate::take(&mut t, s)?;
    let Some(v) = t.remove(key) else {
        bail!("expected {{ {key} = ..., when, unless }}");
    };
    if let Some(k) = t.keys().next() {
        bail!("unknown field {k:?}; expected {key}, when, or unless");
    }
    Ok(Item {
        values: templates(&values(&v)?, s, mode)?,
        otherwise: vec![],
        gate,
    })
}

/// The values of the items `f` keeps, and the `else` values of those it drops, in order.
pub fn kept<'a>(items: &'a [Item], f: &mut Facts) -> Vec<&'a Template> {
    let mut out = Vec::new();
    for item in items {
        match item.gate.keeps(f) {
            true => out.extend(&item.values),
            false => out.extend(&item.otherwise),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{OptDecl, decls};
    use indexmap::IndexMap;

    #[cfg(windows)]
    #[test]
    fn host_lookups_ignore_case() {
        let (mut seen, lower) = (InputProvenance::default(), "path");
        assert!(Host::current().var(lower, &mut seen).is_some());
    }

    fn opts() -> IndexMap<String, OptDecl> {
        let raw = toml::from_str(
            r#"
check = { type = "flag" }
device = { choices = ["cpu", "cu126"], default = "cpu" }
workers = { type = "int", default = 4 }
"#,
        )
        .unwrap();
        decls(&raw).unwrap()
    }

    fn srcs<'a>(ts: impl IntoIterator<Item = &'a Template>) -> Vec<&'a str> {
        ts.into_iter().map(Template::src).collect()
    }

    fn matrix() -> IndexMap<String, Vec<String>> {
        IndexMap::from([("python".into(), vec!["3.11".into(), "3.12".into()])])
    }

    fn gate(toml: &str, s: &Scope) -> anyhow::Result<Gate> {
        let mut t: toml::Table = toml::from_str(toml).unwrap();
        Gate::take(&mut t, s)
    }

    /// The facts a test evaluates against: check off, device cpu, workers 4, python 3.11.
    struct World {
        host: Host,
        seen: InputProvenance,
        matrix: BTreeMap<String, String>,
        options: BTreeMap<String, String>,
        posargs: bool,
    }

    impl World {
        fn new() -> World {
            let pairs = |p: &[(&str, &str)]| -> BTreeMap<String, String> {
                p.iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            };
            World {
                host: Host {
                    env: BTreeMap::new(),
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                seen: InputProvenance::default(),
                matrix: pairs(&[("python", "3.11")]),
                options: pairs(&[("check", "false"), ("device", "cpu"), ("workers", "4")]),
                posargs: false,
            }
        }

        fn opt(mut self, k: &str, v: &str) -> World {
            self.options.insert(k.into(), v.into());
            self
        }

        fn env(mut self, k: &str, v: &str) -> World {
            self.host.env.insert(k.into(), v.into());
            self
        }

        fn python(mut self, v: &str) -> World {
            self.matrix.insert("python".into(), v.into());
            self
        }

        fn facts(&mut self) -> Facts<'_> {
            Facts {
                host: &self.host,
                seen: &mut self.seen,
                matrix: &self.matrix,
                options: &self.options,
                posargs: self.posargs,
            }
        }

        fn keeps(&mut self, g: &Gate) -> bool {
            g.keeps(&mut self.facts())
        }
    }

    #[test]
    fn when_needs_every_key() {
        let (o, m) = (opts(), matrix());
        let s = Scope {
            options: Some(&o),
            matrix: Some(&m),
            posargs: true,
        };
        let g = gate(r#"when = { opt.check = true, matrix.python = "3.11" }"#, &s).unwrap();
        assert!(!World::new().keeps(&g));
        assert!(World::new().opt("check", "true").keeps(&g));
        assert!(!World::new().opt("check", "true").python("3.12").keeps(&g));
    }

    #[test]
    fn unless_drops_only_when_every_key_matches() {
        let (o, m) = (opts(), matrix());
        let s = Scope {
            options: Some(&o),
            matrix: Some(&m),
            posargs: true,
        };
        let g = gate("unless = { opt.check = true, env.CI = true }", &s).unwrap();
        assert!(World::new().keeps(&g));
        assert!(World::new().opt("check", "true").keeps(&g));
        assert!(World::new().env("CI", "1").keeps(&g));
        assert!(!World::new().opt("check", "true").env("CI", "1").keeps(&g));

        let both = r#"when = { matrix.python = "3.11" }
unless = { opt.check = true }"#;
        let g = gate(both, &s).unwrap();
        assert!(World::new().keeps(&g));
        assert!(!World::new().opt("check", "true").keeps(&g));
        assert!(!World::new().python("3.12").keeps(&g));
    }

    #[test]
    fn list_matches_any() {
        let (o, m) = (opts(), matrix());
        let s = Scope {
            options: Some(&o),
            matrix: Some(&m),
            posargs: true,
        };
        let g = gate(r#"when = { env.X = [false, ""] }"#, &s).unwrap();
        assert!(World::new().keeps(&g));
        assert!(World::new().env("X", "").keeps(&g));
        assert!(!World::new().env("X", "1").keeps(&g));
        let g = gate(r#"when = { matrix.python = ["3.11", "3.12"] }"#, &s).unwrap();
        assert!(World::new().keeps(&g));
        assert!(World::new().python("3.12").keeps(&g));
    }

    #[test]
    fn env_true_matches_empty_value() {
        let s = Scope {
            options: None,
            matrix: None,
            posargs: false,
        };
        let set = gate("when = { env.X = true }", &s).unwrap();
        let unset = gate("when = { env.X = false }", &s).unwrap();
        let one = gate(r#"when = { env.X = "1" }"#, &s).unwrap();
        let mut w = World::new().env("X", "");
        assert!(w.keeps(&set));
        assert_eq!(w.seen.env["X"], Some(sha256_hex(b"")));
        assert!(!w.keeps(&unset));
        assert!(!w.keeps(&one));
        let mut w = World::new();
        assert!(w.keeps(&unset));
        assert!(!w.keeps(&set));
        assert_eq!(w.seen.env["X"], None);
        assert!(World::new().env("X", "1").keeps(&one));
        assert!(!World::new().env("X", "2").keeps(&one));
    }

    #[test]
    fn host_and_posargs() {
        let s = Scope {
            options: None,
            matrix: None,
            posargs: true,
        };
        let g = gate(r#"when = { host.os = "linux" }"#, &s).unwrap();
        assert!(World::new().keeps(&g));
        let mut mac = World::new();
        mac.host.os = "macos".into();
        assert!(!mac.keeps(&g));
        let g = gate("when = { posargs = true }", &s).unwrap();
        assert!(!World::new().keeps(&g));
        let mut w = World::new();
        w.posargs = true;
        assert!(w.keeps(&g));
    }

    #[test]
    fn int_option_condition() {
        let o = opts();
        let s = Scope {
            options: Some(&o),
            matrix: None,
            posargs: false,
        };
        let g = gate("when = { opt.workers = 4 }", &s).unwrap();
        assert!(World::new().keeps(&g));
        assert!(!World::new().opt("workers", "2").keeps(&g));
    }

    #[test]
    fn condition_errors() {
        let (o, m) = (opts(), matrix());
        let full = Scope {
            options: Some(&o),
            matrix: Some(&m),
            posargs: true,
        };
        let bare = Scope {
            options: None,
            matrix: None,
            posargs: false,
        };
        for (toml, scope, fragment) in [
            ("when = { ci = true }", &full, "unknown condition key"),
            ("when = { opt.nope = true }", &full, "nope"),
            (r#"when = { opt.check = "yes" }"#, &full, "true or false"),
            (r#"when = { opt.device = "cu999" }"#, &full, "cu999"),
            (r#"when = { opt.workers = "4" }"#, &full, "integer"),
            (r#"when = { matrix.python = "3.1" }"#, &full, "\"3.1\""),
            (r#"when = { matrix.django = "5" }"#, &full, "django"),
            (r#"when = { host.os = "darwin" }"#, &full, "darwin"),
            (r#"when = { host.arch = "arm64" }"#, &full, "arm64"),
            ("when = { env.X = 1 }", &full, "true, false, or a string"),
            ("when = { env.X = [] }", &full, "empty"),
            ("when = { opt.check = true }", &bare, "not allowed here"),
            ("unless = { posargs = true }", &bare, "not allowed here"),
            (r#"when = "x""#, &full, "table"),
        ] {
            let e = format!("{:#}", gate(toml, scope).err().unwrap());
            assert!(e.contains(fragment), "{toml}: {e}");
        }
    }

    #[test]
    fn items_parse() {
        let o = opts();
        let s = Scope {
            options: Some(&o),
            matrix: None,
            posargs: false,
        };
        let v: toml::Table =
            toml::from_str(r#"v = ["a", { add = ["b", "c"], when = { opt.check = true } }]"#)
                .unwrap();
        let items = list(v["v"].as_array().unwrap(), &s, Mode::Final).unwrap();
        assert_eq!(
            srcs(kept(&items, &mut World::new().opt("check", "true").facts())),
            ["a", "b", "c"]
        );
        assert_eq!(srcs(kept(&items, &mut World::new().facts())), ["a"]);

        let parse = |toml: &str| -> anyhow::Result<Vec<Item>> {
            let v: toml::Table = toml::from_str(toml).unwrap();
            list(v["v"].as_array().unwrap(), &s, Mode::Final)
        };
        let e = format!("{:#}", parse(r#"v = [{ add = "b" }]"#).err().unwrap());
        assert!(e.contains("list of strings"), "{e}");
        let e = format!(
            "{:#}",
            parse(r#"v = [{ add = ["a"], else = "b" }]"#).err().unwrap()
        );
        assert!(e.contains("list of strings"), "{e}");
        let e = format!(
            "{:#}",
            parse(r#"v = [{ add = ["b"], bogus = 1 }]"#).err().unwrap()
        );
        assert!(e.contains("bogus"), "{e}");

        let v: toml::Table = toml::from_str(
            r#"a = { value = "v", unless = { opt.check = true } }
b = "v"
c = { task = "lint" }"#,
        )
        .unwrap();
        let a = one(&v["a"], "value", &s, Mode::Final).unwrap();
        assert_eq!(srcs(&a.values), ["v"]);
        assert!(!a.gate.keeps(&mut World::new().opt("check", "true").facts()));
        assert_eq!(
            srcs(&one(&v["b"], "value", &s, Mode::Final).unwrap().values),
            ["v"]
        );
        let e = format!(
            "{:#}",
            one(&v["c"], "value", &s, Mode::Final).err().unwrap()
        );
        assert!(e.contains("value"), "{e}");
        let v: toml::Table = toml::from_str(r#"d = { value = "v", else = "w" }"#).unwrap();
        let e = format!(
            "{:#}",
            one(&v["d"], "value", &s, Mode::Final).err().unwrap()
        );
        assert!(e.contains("else"), "{e}");
    }

    #[test]
    fn else_replaces_a_dropped_item() {
        let o = opts();
        let s = Scope {
            options: Some(&o),
            matrix: None,
            posargs: false,
        };
        let v: toml::Table = toml::from_str(
            r#"v = [{ add = ["onnx"], when = { opt.device = "cpu" }, else = ["onnx-gpu"] }]"#,
        )
        .unwrap();
        let items = list(v["v"].as_array().unwrap(), &s, Mode::Final).unwrap();
        assert_eq!(srcs(kept(&items, &mut World::new().facts())), ["onnx"]);
        let gpu = &mut World::new().opt("device", "cu126");
        assert_eq!(srcs(kept(&items, &mut gpu.facts())), ["onnx-gpu"]);
    }
}
