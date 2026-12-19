//! pnpm, the backend for Node tasks: finding it, the two files zox writes into a task's
//! environment, and `pnpm install` there, with the manifest that names what it installed.

use crate::ir::{Runtime, TaskSpec, sha256_hex, short_hash};
use crate::proc::{Exit, Proc, Sink, Stop, host_env, run, which};
use crate::uv::{UvFailed, keep_manifest, remove_dir, venv_dir};
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::sync::watch;

/// The oldest pnpm zox supports: pnpm 12 renamed settings, and earlier 12.x mishandled
/// time-based resolution.
pub const MIN_PNPM: (u64, u64, u64) = (12, 30, 0);
pub const INSTALL_URL: &str = "https://pnpm.io/installation";

/// `pnpm-workspace.yaml` in every Node environment: the settings that make what installs depend
/// only on the task's pins, and the layout zox reads from them. Install scripts stay off, and an
/// unapproved one doesn't fail the install.
pub const WORKSPACE: &str = "\
resolutionMode: time-based
strictDepBuilds: false
dangerouslyAllowAllBuilds: false
allowBuilds: {}
runtime: true
runtimeOnFail: download
lockfile: true
production: false
pmOnFail: ignore
nodeLinker: isolated
virtualStoreType: project
virtualStoreOnly: false
enableModulesDir: true
virtualStoreDir: node_modules/.pnpm
modulesDir: node_modules
";

/// Settings `WORKSPACE` fixes, as pnpm's and npm's variables spell them after their prefix: a
/// user's variable would override the file.
const FIXED: [&str; 17] = [
    "resolution_mode",
    "strict_dep_builds",
    "dangerously_allow_all_builds",
    "allow_builds",
    "runtime",
    "runtime_on_fail",
    "lockfile",
    "production",
    "pm_on_fail",
    "frozen_lockfile",
    "node_linker",
    "enable_global_virtual_store",
    "virtual_store_type",
    "virtual_store_only",
    "enable_modules_dir",
    "virtual_store_dir",
    "modules_dir",
];

#[derive(Debug, Clone)]
pub struct Pnpm {
    pub bin: PathBuf,
    pub version: (u64, u64, u64),
}

/// Parses `pnpm --version`: `12.30.1`.
pub fn parse_version(stdout: &str) -> Option<(u64, u64, u64)> {
    let mut parts = stdout.trim().split('.').map(|p| p.parse().ok());
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

/// The variables a pnpm call gets: `host` less every variable that sets one of `FIXED`, in any
/// case, and `NODE_ENV`; then `extra`.
pub fn pnpm_env(
    mut host: BTreeMap<String, String>,
    extra: &[(String, String)],
) -> BTreeMap<String, String> {
    host.retain(|k, _| {
        let k = k.to_ascii_lowercase();
        let setting = k
            .strip_prefix("pnpm_config_")
            .or_else(|| k.strip_prefix("npm_config_"));
        k != "node_env" && !setting.is_some_and(|s| FIXED.contains(&s))
    });
    host.extend(extra.iter().cloned());
    host
}

/// `ZOX_PNPM_BIN`, else `pnpm` on `PATH`, as an absolute path, checked against `MIN_PNPM`;
/// `None` if cancelled first.
pub async fn discover(cache: &Path, cancel: watch::Receiver<Stop>) -> anyhow::Result<Option<Pnpm>> {
    let bin = std::env::var_os("ZOX_PNPM_BIN").map_or_else(|| "pnpm".into(), PathBuf::from);
    let cwd = std::env::current_dir()?;
    let path = std::env::var_os("PATH");
    let Some(abs) = which(&bin, path.as_deref(), &cwd) else {
        bail!(
            "pnpm not found ({}; set ZOX_PNPM_BIN or add it to PATH); install it from {INSTALL_URL}",
            bin.display()
        );
    };
    probe(abs, cache, cancel).await
}

/// Runs `bin --version` in `cache`, where no project's `packageManager` can swap in another
/// pnpm, and checks it against `MIN_PNPM`; `None` if cancelled first.
pub async fn probe(
    bin: PathBuf,
    cache: &Path,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<Pnpm>> {
    let shown = bin.display();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("--version")
        .current_dir(cache)
        .env_clear()
        .envs(pnpm_env(
            host_env(),
            &[("pnpm_config_pm_on_fail".into(), "ignore".into())],
        ));
    let Some(out) = crate::proc::output(cmd, cancel).await else {
        return Ok(None);
    };
    let out =
        out.with_context(|| format!("cannot run pnpm ({shown}); install it from {INSTALL_URL}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(version) = parse_version(&text).filter(|_| out.status.success()) else {
        bail!(
            "cannot read the pnpm version from `{shown} --version` ({:?}); install pnpm from {INSTALL_URL}",
            text.trim()
        );
    };
    if version < MIN_PNPM {
        let (a, b, c) = version;
        let (x, y, z) = MIN_PNPM;
        bail!(
            "pnpm {a}.{b}.{c} ({shown}) is older than the minimum {x}.{y}.{z}; set ZOX_PNPM_BIN or upgrade it: {INSTALL_URL}"
        );
    }
    Ok(Some(Pnpm { bin, version }))
}

/// The task's `package.json`: private, Node from `devEngines`, and its pins as `dependencies`
/// (a production install keeps those), sorted by name.
pub fn package_json(t: &TaskSpec) -> String {
    let deps: BTreeMap<&str, &str> = t
        .npm
        .iter()
        .filter_map(|pin| pin.rsplit_once('@'))
        .collect();
    let node = t.node.as_deref().unwrap_or_default();
    let json = serde_json::json!({
        "private": true,
        "devEngines": {"runtime": {"name": "node", "version": node, "onFail": "download"}},
        "dependencies": deps,
    });
    format!("{json:#}\n")
}

/// What an environment was built from: the files zox wrote, and the pnpm that installed them.
pub fn inputs_sha256(package_json: &str, p: &Pnpm) -> String {
    let (a, b, c) = p.version;
    sha256_hex(format!("{package_json}\0{WORKSPACE}\0{a}.{b}.{c}").as_bytes())
}

/// The installed packages, as pnpm names their folders in `node_modules/.pnpm`
/// (`is-number@7.0.0`, `@scope+name@1.0.0`), sorted.
pub fn inventory(env: &Path) -> anyhow::Result<Vec<String>> {
    let dir = env.join("node_modules").join(".pnpm");
    let mut names = Vec::new();
    for e in std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type()?.is_dir() && name.get(1..).is_some_and(|n| n.contains('@')) {
            names.push(name);
        }
    }
    if names.is_empty() {
        bail!("pnpm installed no packages in {}", dir.display());
    }
    names.sort();
    Ok(names)
}

/// A Node environment's manifest; its `env_id` is the SHA-256 of its JSON.
#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub runtime: Runtime,
    pub node: String,
    pub npm: Vec<String>,
    pub inputs_sha256: String,
    pub pnpm_version: String,
    pub inventory: Vec<String>,
}

/// Installs Node and the task's pins into `envs/<slug>/` and returns its `env_id`, or `None`
/// if cancelled. An environment built from the same inputs is installed again in place, from
/// its own lock; any other is removed and built afresh, so no lock is ever updated.
pub async fn provision(
    p: &Pnpm,
    t: &TaskSpec,
    cache: &Path,
    sink: &Sink,
    cancel: watch::Receiver<Stop>,
) -> anyhow::Result<Option<String>> {
    let env = venv_dir(cache, &t.id);
    let file = env.join("zox-manifest.json");
    let json = package_json(t);
    let inputs = inputs_sha256(&json, p);
    let same = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str::<Manifest>(&s).ok())
        .is_some_and(|m| m.inputs_sha256 == inputs);
    if !same {
        // The manifest goes first, so an environment half removed is never taken as built.
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("cannot remove {}", file.display()));
            }
            _ => {}
        }
        if env.exists() {
            remove_dir(&env).await?;
        }
        std::fs::create_dir_all(&env)
            .and_then(|()| std::fs::write(env.join("package.json"), &json))
            .and_then(|()| std::fs::write(env.join("pnpm-workspace.yaml"), WORKSPACE))
            .with_context(|| format!("cannot write the Node environment in {}", env.display()))?;
    }
    sink.stage("provisioning (pnpm install)");
    let install = Proc {
        argv: vec![
            p.bin
                .to_str()
                .with_context(|| format!("{} is not UTF-8", p.bin.display()))?
                .into(),
            "install".into(),
        ],
        shown_as: Some("pnpm"),
        env: pnpm_env(host_env(), &[]),
        cwd: env.clone(),
        interactive: false,
    };
    match run(&install, sink, cancel).await {
        Exit::Code(0) => {}
        Exit::Cancelled => return Ok(None),
        exit => {
            return Err(UvFailed {
                tool: "pnpm",
                what: "install".into(),
                exit,
            }
            .into());
        }
    }
    let (a, b, c) = p.version;
    let mut npm = t.npm.clone();
    npm.sort();
    let manifest = Manifest {
        runtime: Runtime::Node,
        node: t.node.clone().unwrap_or_default(),
        npm,
        inputs_sha256: inputs,
        pnpm_version: format!("{a}.{b}.{c}"),
        inventory: inventory(&env)?,
    };
    std::fs::write(&file, serde_json::to_string_pretty(&manifest)?)
        .with_context(|| format!("cannot write {}", file.display()))?;
    let compact = serde_json::to_string(&manifest)?;
    Ok(Some(keep_manifest(cache, &short_hash(&t.id), &compact)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn node_task(npm: &[&str]) -> TaskSpec {
        let mut t = crate::ir::tests::task("t", "t", vec![]);
        t.runtime = Runtime::Node;
        t.node = Some("24.24.0".into());
        t.npm = npm.iter().map(|s| s.to_string()).collect();
        t
    }

    #[test]
    fn parse_version_reads_pnpm() {
        assert_eq!(parse_version("12.30.1\n"), Some((12, 30, 1)));
        assert_eq!(parse_version("x"), None);
        assert_eq!(parse_version("12.30"), None);
    }

    #[test]
    fn package_json_pins_node_and_sorts_tools() {
        let v: serde_json::Value =
            serde_json::from_str(&package_json(&node_task(&["b@1.0.0", "@a/x@2.0.0"]))).unwrap();
        assert_eq!(
            v["devEngines"]["runtime"],
            serde_json::json!({"name": "node", "version": "24.24.0", "onFail": "download"})
        );
        let deps: Vec<(&String, &serde_json::Value)> =
            v["dependencies"].as_object().unwrap().iter().collect();
        assert_eq!(
            deps,
            [
                (&"@a/x".to_string(), &serde_json::json!("2.0.0")),
                (&"b".to_string(), &serde_json::json!("1.0.0"))
            ]
        );
        assert!(v.get("devDependencies").is_none());
        assert_eq!(v["private"], true);
    }

    #[test]
    fn workspace_fixes_the_settings() {
        for line in [
            "resolutionMode: time-based",
            "strictDepBuilds: false",
            "dangerouslyAllowAllBuilds: false",
            "allowBuilds: {}",
            "runtime: true",
            "runtimeOnFail: download",
            "lockfile: true",
            "production: false",
            "pmOnFail: ignore",
            "nodeLinker: isolated",
            "virtualStoreType: project",
            "virtualStoreOnly: false",
            "enableModulesDir: true",
            "virtualStoreDir: node_modules/.pnpm",
            "modulesDir: node_modules",
        ] {
            assert!(WORKSPACE.lines().any(|l| l == line), "{line}");
        }
        assert!(WORKSPACE.ends_with('\n'));
    }

    #[test]
    fn scrub_drops_overrides_in_any_case() {
        let host: BTreeMap<String, String> = [
            "pnpm_config_resolution_mode",
            "PNPM_CONFIG_RUNTIME",
            "npm_config_production",
            "pnpm_config_frozen_lockfile",
            "NODE_ENV",
            "pnpm_config_registry",
            "pnpm_config_store_dir",
            "PATH",
        ]
        .iter()
        .map(|k| (k.to_string(), "x".to_string()))
        .collect();
        let env = pnpm_env(host, &[("pnpm_config_pm_on_fail".into(), "ignore".into())]);
        let keys: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "PATH",
                "pnpm_config_pm_on_fail",
                "pnpm_config_registry",
                "pnpm_config_store_dir"
            ]
        );
    }

    #[test]
    fn inventory_lists_packages() {
        let dir = TempDir::new().unwrap();
        let pnpm = dir.path().join("node_modules/.pnpm");
        for d in ["is-number@7.0.0", "@s+b@2.0.0", "node_modules"] {
            std::fs::create_dir_all(pnpm.join(d)).unwrap();
        }
        std::fs::write(pnpm.join("lock.yaml"), "").unwrap();
        assert_eq!(
            inventory(dir.path()).unwrap(),
            ["@s+b@2.0.0", "is-number@7.0.0"]
        );
    }

    #[test]
    fn inventory_fails_when_empty() {
        // A layout pnpm left elsewhere, such as its global virtual store, leaves only the lock.
        let dir = TempDir::new().unwrap();
        let pnpm = dir.path().join("node_modules/.pnpm");
        std::fs::create_dir_all(&pnpm).unwrap();
        std::fs::write(pnpm.join("lock.yaml"), "").unwrap();
        let err = inventory(dir.path()).unwrap_err().to_string();
        assert!(err.contains("no packages"), "{err}");
    }

    #[test]
    fn inputs_change_with_pnpm_version() {
        let at = |version| Pnpm {
            bin: "pnpm".into(),
            version,
        };
        let json = package_json(&node_task(&["is-number@7.0.0"]));
        assert_ne!(
            inputs_sha256(&json, &at((12, 30, 1))),
            inputs_sha256(&json, &at((12, 31, 0)))
        );
        assert_eq!(
            inputs_sha256(&json, &at((12, 30, 1))),
            inputs_sha256(&json, &at((12, 30, 1)))
        );
    }

    /// A fake `pnpm` at `bin` that prints `version` and records where it ran and with what
    /// `pnpm_config_pm_on_fail`.
    #[cfg(unix)]
    fn fake_pnpm(bin: &Path, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let seen = bin.with_extension("seen");
        let script = format!(
            "#!/bin/sh\necho \"$PWD $pnpm_config_pm_on_fail\" > '{}'\necho {version}\n",
            seen.display()
        );
        std::fs::write(bin, script).unwrap();
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A test thread forking right now can hold a copy of our write fd until it execs, so
        // running a fresh script may briefly fail with ETXTBSY. Wait until it runs once.
        for _ in 0..200 {
            match std::process::Command::new(bin).output() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                _ => break,
            }
        }
        bin.to_path_buf()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_runs_in_cwd_with_pm_on_fail_ignore() {
        let (dir, cache) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let bin = fake_pnpm(&dir.path().join("pnpm"), "12.30.1");
        let p = probe(bin.clone(), cache.path(), watch::channel(Stop::Run).1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(p.version, (12, 30, 1));
        let seen = std::fs::read_to_string(bin.with_extension("seen")).unwrap();
        let real = crate::sys::real_path(cache.path()).unwrap();
        assert_eq!(seen.trim(), format!("{} ignore", real.display()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_rejects_old_pnpm() {
        let (dir, cache) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let bin = fake_pnpm(&dir.path().join("pnpm"), "12.29.3");
        let e = probe(bin, cache.path(), watch::channel(Stop::Run).1)
            .await
            .unwrap_err();
        let e = format!("{e:#}");
        for want in ["12.29.3", "12.30.0", "ZOX_PNPM_BIN", INSTALL_URL] {
            assert!(e.contains(want), "{want}: {e}");
        }
    }
}
