//! `zox dev`: builds the project's working environment from its `[dev]` table.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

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
    use tempfile::TempDir;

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
