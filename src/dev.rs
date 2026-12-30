//! `zox dev`: builds the project's working environment from its `[dev]` table.

use crate::cli::{Cli, DevArgs};
use crate::cond::Host;
use crate::ir::{InputProvenance, OptionValue};
use crate::options::{self, Kind, OptDecl, check};
use crate::{config, exec, proc, sys, template, term, uv};
use anyhow::{Context, bail};
use clap::CommandFactory;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// `zox dev`: works out the answers, builds the environment with `uv sync`, pins its Python,
/// saves the answers and runs the setup commands. Chatter goes to stderr, the summary to stdout.
pub fn main(args: &DevArgs, posargs: &[String]) -> anyhow::Result<ExitCode> {
    if !posargs.is_empty() {
        bail!("zox dev takes no arguments after `--`");
    }
    let cwd = std::env::current_dir()?;
    let root = config::find_root(&cwd)?;
    let p = config::parse(&root)?;
    if p.set("dev").is_some() {
        bail!(
            "this project has a set named dev, which `zox dev` shadows; run it with `zox run dev`"
        );
    }
    if p.cells().any(|c| c.family == "dev") {
        bail!(
            "this project has a task family named dev, which `zox dev` shadows; run it with `zox run dev`"
        );
    }
    let decls = p.dev_options();
    let mut flags = parse_flags(&args.options, decls)?;
    flags.ask |= args.ask;
    flags.path = flags.path.or_else(|| args.path.clone());
    if flags.help {
        let mut cli = Cli::command();
        cli.build();
        let help = cli.find_subcommand_mut("dev").expect("dev").render_help();
        let lines: String = options::usage(decls)
            .iter()
            .map(|l| format!("  {l}\n"))
            .collect();
        crate::emit(&match lines.is_empty() {
            true => format!("{help}\n[dev] declares no options\n"),
            false => format!("{help}\ndev options:\n{lines}"),
        })?;
        return Ok(ExitCode::SUCCESS);
    }
    let host_venv = std::env::var_os("UV_PROJECT_ENVIRONMENT");
    // `uv run` uses only this folder, so only a build there pins the Python.
    let usual = target(None, &cwd, &root, host_venv.as_deref());
    let target = target(flags.path.as_deref(), &cwd, &root, host_venv.as_deref());
    let shown = target
        .strip_prefix(&cwd)
        .unwrap_or(&target)
        .display()
        .to_string();
    if running_inside(&std::env::current_exe()?, &target) {
        bail!(
            "zox is running from {shown}, the environment `zox dev` rebuilds\n  \
             run it with uvx instead: uvx zox dev"
        );
    }
    if !root.join("pyproject.toml").is_file() {
        bail!("zox dev needs pyproject.toml in {}", root.display());
    }
    if !root.join("uv.lock").is_file() {
        bail!("zox dev needs uv.lock in {}; run `uv lock`", root.display());
    }
    // The questions go to stderr and the summary to stdout, so `zox dev | tee log` still asks.
    let var = |k| std::env::var(k).ok();
    let interactive =
        term::usable_with(sys::can_ask(), var("TERM").as_deref(), var("CI").as_deref());
    if flags.ask && !interactive {
        bail!("--ask needs a terminal to ask on");
    }
    let (host, mut seen) = (Host::current(), InputProvenance::default());
    let mut ask_one = |n: &str, d: &OptDecl, def: Option<&OptionValue>| {
        ask(
            &mut std::io::stdin().lock(),
            &mut std::io::stderr(),
            n,
            d,
            def,
        )
    };
    let prompt: Option<Prompt> = match interactive {
        true => Some(&mut ask_one),
        false => None,
    };
    let saved = load(&root)?;
    let mut a = answers(
        decls,
        &flags.options,
        &saved,
        flags.ask,
        &root,
        &host,
        &mut seen,
        prompt.is_some(),
    )?;
    for n in &a.notes {
        eprintln!("note: {n}");
    }
    if !a.reused.is_empty() {
        eprintln!(
            "Using saved answers: {} (--ask to change)",
            pairs(&a.values, &a.reused)
        );
    }
    if let Some(prompt) = prompt {
        ask_all(&mut a, decls, prompt)?;
    }
    let dev = p.dev_task(a.values.clone(), &host, &mut seen)?;
    let spec = &dev.spec;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (_never, cancel) = tokio::sync::watch::channel(proc::Stop::Run);
    let uv = rt
        .block_on(uv::discover(cancel))?
        .context("uv discovery was cancelled")?;
    let mut inv = uv::dev_sync(&uv, spec, dev.uv_default_groups, &target);
    // Without `python`, build what a plain `uv sync`, and so the next `uv run`, would pick.
    if let Some(v) = std::env::var("UV_PYTHON").ok().filter(|v| !v.is_empty())
        && spec.python.is_none()
    {
        inv.env.push(("UV_PYTHON".into(), v));
    }
    eprintln!("uv {}", inv.argv[1..].join(" "));
    // ponytail: Ctrl+C keeps the OS default (zox and the command both stop; 130, or 0xC000013A
    // on Windows), which is right for a foreground command. Install handlers if a command ever
    // needs zox to outlive it.
    let status = Command::new(&inv.argv[0])
        .args(&inv.argv[1..])
        .current_dir(&root)
        .env_clear()
        .envs(uv::uv_env(proc::host_env(), &inv.env))
        .status()
        .with_context(|| format!("cannot run {}", inv.argv[0]))?;
    if !status.success() {
        eprintln!("`uv sync` failed ({status}); nothing saved");
        return Ok(ExitCode::from(1));
    }

    if let Some(x) = spec.python.as_ref().filter(|_| target == usual) {
        if pin(&root, x)? {
            eprintln!("Pinned Python {x} in .python-version");
        }
        if let Some(v) = std::env::var_os("UV_PYTHON").filter(|v| !v.is_empty() && v != x.as_str())
        {
            eprintln!(
                "warning: UV_PYTHON={} in your shell wins over .python-version, so `uv run` will \
                 rebuild {shown} with it",
                v.to_string_lossy()
            );
        }
    }
    let options = a.values.iter().map(|(k, v)| (k.clone(), v.value.clone()));
    store(
        &root,
        &Saved {
            options: options.collect(),
        },
    )?;

    let cpus = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    for (i, cmd) in spec.commands.iter().enumerate() {
        let argv = cmd
            .argv
            .iter()
            .map(|a| template::dispatch(a, cpus, None))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let env = exec::command_env(
            spec,
            cmd,
            cpus,
            exec::Activation::Venv(&target),
            None,
            false,
            None,
        )?;
        let cwd = match cmd.cwd.as_ref().or(spec.cwd.as_ref()) {
            Some(dir) => root.join(dir),
            None => root.clone(),
        };
        let path = env.get("PATH").map(OsStr::new);
        let Some(bin) = proc::which(Path::new(&argv[0]), path, &cwd) else {
            eprintln!(
                "{} not found in {shown}/{} or on PATH",
                argv[0],
                sys::VENV_BIN
            );
            return Ok(ExitCode::from(1));
        };
        eprintln!("{}", argv.join(" "));
        let status = Command::new(bin)
            .args(&argv[1..])
            .current_dir(&cwd)
            .env_clear()
            .envs(&env)
            .status()
            .with_context(|| format!("cannot run {}", argv[0]))?;
        let failed = match status.code() {
            Some(c) if cmd.success_codes.contains(&c) => continue,
            Some(c) => format!("command {} failed with exit code {c}", i + 1),
            None => format!("command {} failed ({status})", i + 1),
        };
        if !cmd.allow_failure {
            eprintln!("{failed}");
            return Ok(ExitCode::from(1));
        }
        eprintln!("warning: {failed} (allowed)");
    }

    let python = Path::new(&shown)
        .join(sys::VENV_BIN)
        .join(format!("python{}", std::env::consts::EXE_SUFFIX));
    let version = uv::interpreter(&target)?.version;
    let with = match a.values.is_empty() {
        true => String::new(),
        false => format!(
            " with {}; answers saved in {SAVED}",
            pairs(&a.values, decls.keys())
        ),
    };
    crate::emit(&format!(
        "Built {} (Python {version}){with}\n",
        python.display()
    ))?;
    Ok(ExitCode::SUCCESS)
}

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
    /// The options `ask_all` asks about, in order.
    pub to_ask: Vec<String>,
}

/// Asks for one option's value, given the value Enter keeps, if any.
pub type Prompt<'a> =
    &'a mut dyn FnMut(&str, &OptDecl, Option<&OptionValue>) -> anyhow::Result<String>;

/// Each option's value: a flag, else a saved answer (unless `ask`, where it is the prompt's
/// default), else the option's own default; with `interactive`, the rest are left for `ask_all`,
/// and an option they include needs no value yet. Its notes and reused answers print before the
/// questions.
#[allow(clippy::too_many_arguments)]
pub fn answers(
    decls: &IndexMap<String, OptDecl>,
    flags: &BTreeMap<String, String>,
    saved: &Saved,
    ask: bool,
    root: &Path,
    host: &Host,
    seen: &mut InputProvenance,
    interactive: bool,
) -> anyhow::Result<Answers> {
    let value = |value: &str, source: &str| OptionValue {
        value: value.into(),
        source: source.into(),
    };
    let mut given: BTreeMap<_, _> = flags
        .iter()
        .map(|(k, v)| (k.clone(), value(v, "cli")))
        .collect();
    let (mut from_saved, mut notes) = (vec![], vec![]);
    for (name, d) in decls {
        let Some(v) = saved
            .options
            .get(name)
            .filter(|_| !flags.contains_key(name))
        else {
            continue;
        };
        match check(&d.kind, v, "saved") {
            Ok(v) => {
                given.insert(name.clone(), value(&v, "saved"));
                from_saved.push(name.clone());
            }
            Err(e) => notes.push(format!("ignoring the saved answer {name} = {v:?}: {e}")),
        }
    }
    let values = match interactive {
        true => options::resolve_known(decls, &given, root, host, seen)?,
        false => options::resolve(decls, &given, root, host, seen)?,
    };
    // Under `ask`, a saved answer is only what Enter keeps.
    let reused = if ask { vec![] } else { from_saved };
    let to_ask = match interactive {
        true => decls
            .keys()
            .filter(|n| !flags.contains_key(*n) && !reused.contains(n))
            .cloned()
            .collect(),
        false => vec![],
    };
    Ok(Answers {
        values,
        reused,
        notes,
        to_ask,
    })
}

/// Asks about each option in `a.to_ask`; Enter keeps the value `answers` found, if any.
pub fn ask_all(
    a: &mut Answers,
    decls: &IndexMap<String, OptDecl>,
    prompt: Prompt,
) -> anyhow::Result<()> {
    for name in std::mem::take(&mut a.to_ask) {
        let value = prompt(&name, &decls[&name], a.values.get(&name))?;
        let source = "prompt".into();
        a.values.insert(name, OptionValue { value, source });
    }
    Ok(())
}

/// `name=value` for each of `names`, space-separated.
fn pairs<'a>(
    values: &BTreeMap<String, OptionValue>,
    names: impl IntoIterator<Item = &'a String>,
) -> String {
    let pair = |k: &String| format!("{k}={}", values[k].value);
    names.into_iter().map(pair).collect::<Vec<_>>().join(" ")
}

/// `name  help [a/b/c] (default, from SOURCE): `.
pub fn prompt_line(name: &str, d: &OptDecl, default: Option<&OptionValue>) -> String {
    let mut s = format!("{name}  ");
    if let Some(h) = &d.help {
        s += &format!("{h} ");
    }
    match &d.kind {
        Kind::Choice(c) => s += &format!("[{}] ", c.join("/")),
        Kind::Flag => s += "[true/false] ",
        Kind::Str | Kind::Int => {}
    }
    let Some(default) = default else {
        return format!("{}: ", s.trim_end());
    };
    let from = match default.source.as_str() {
        "default" => String::new(),
        src => format!(", from {}", src.split_once(':').map_or(src, |(_, x)| x)),
    };
    format!("{s}({}{from}): ", default.value)
}

/// Asks on `out` until `input` gives a valid answer; Enter keeps `default`, if there is one.
pub fn ask(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    name: &str,
    d: &OptDecl,
    default: Option<&OptionValue>,
) -> anyhow::Result<String> {
    loop {
        write!(out, "{}", prompt_line(name, d, default))?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            bail!("no answer for {name}");
        }
        match line.trim() {
            "" => match default {
                Some(d) => return Ok(d.value.clone()),
                None => writeln!(out, "  {name} has no default: type an answer")?,
            },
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
        let mut a = answers(
            &decls(),
            &map(flags),
            &saved,
            ask,
            dir.path(),
            &host(&[]),
            &mut seen,
            prompt.is_some(),
        )
        .unwrap();
        if let Some(prompt) = prompt {
            ask_all(&mut a, &decls(), prompt).unwrap();
        }
        a
    }

    fn got(a: &Answers) -> (&str, &str) {
        let v = &a.values["device"];
        (v.value.as_str(), v.source.as_str())
    }

    fn never(_: &str, _: &OptDecl, _: Option<&OptionValue>) -> anyhow::Result<String> {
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
    fn answers_with_ask_offer_the_saved_answer() {
        let mut offered = vec![];
        let mut prompt = |_: &str, _: &OptDecl, v: Option<&OptionValue>| {
            let v = v.expect("a default");
            offered.push((v.value.clone(), v.source.clone()));
            Ok("cu126".to_string())
        };
        let a = run(&[], &[("device", "cu130")], true, Some(&mut prompt));
        assert_eq!(got(&a), ("cu126", "prompt"));
        assert!(a.reused.is_empty());
        let a = run(&[], &[("device", "cu999")], true, Some(&mut prompt));
        assert_eq!(a.notes.len(), 1, "{:?}", a.notes);
        assert_eq!(
            offered,
            [
                ("cu130".into(), "saved".into()),
                ("cpu".into(), "default".into())
            ]
        );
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
            prompt_line("device", &d["device"], Some(&default)),
            "device  PyTorch build [cpu/cu126/cu130] (cpu): "
        );
        assert_eq!(
            prompt_line("device", &d["device"], None),
            "device  PyTorch build [cpu/cu126/cu130]: "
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
            prompt_line("device", &d["device"], Some(&v["device"])),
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
        let ask_from = |input: &str, default: Option<&OptionValue>| {
            let mut out = Vec::new();
            let r = ask(
                &mut input.as_bytes(),
                &mut out,
                "device",
                &d["device"],
                default,
            );
            (r, String::from_utf8(out).unwrap())
        };
        let ask_with = |input: &str| ask_from(input, Some(&default));
        assert_eq!(ask_with("\n").0.unwrap(), "cpu");
        let (r, out) = ask_from("\ncu126\n", None);
        assert_eq!(r.unwrap(), "cu126");
        assert!(out.contains("device has no default"), "{out}");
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
