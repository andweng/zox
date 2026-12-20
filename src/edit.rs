//! Adds one task table to a config file's text, leaving every other byte as it was.

use anyhow::bail;

/// `text` with `block`, one rendered task table, added after the zox section's last table, or
/// at the end of the file when that would change any other value. `prefix` is the headers'
/// prefix: `""` (zox.toml) or `"tool.zox."` (pyproject.toml). The file keeps its line endings
/// and gains a final newline if it had none.
pub fn insert_task(text: &str, prefix: &str, name: &str, block: &str) -> anyhow::Result<String> {
    let by_hand =
        || anyhow::anyhow!("zox can't place {name} here; add {name} to this file by hand");
    let mut keys: Vec<&str> = prefix.split('.').filter(|k| !k.is_empty()).collect();
    keys.push("tasks");
    let new = toml::Value::Table(toml::from_str(block)?);
    let task = keys
        .iter()
        .chain([&name])
        .try_fold(&new, |v, k| v.get(k))
        .ok_or_else(by_hand)?;
    let mut expected: toml::Table = toml::from_str(text)?;
    let mut table = &mut expected;
    for k in &keys {
        let v = table.entry(*k).or_insert_with(|| toml::Table::new().into());
        let Some(t) = v.as_table_mut() else {
            bail!(by_hand());
        };
        table = t;
    }
    table.insert(name.to_string(), task.clone());

    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut text = text.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(nl);
    }
    let block = block.replace('\n', nl);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let blank = |l: &str| l.trim().is_empty();
    let comment = |l: &str| l.trim_start().starts_with('#');
    // An array element such as `["ruff", "check", "."],` has a comma; a header has none.
    let header = |l: &str| {
        let l = l.trim_start();
        l.starts_with('[') && !l.split('#').next().unwrap_or("").contains(',')
    };
    let zox = |l: &str| {
        let key = l.trim_start().trim_start_matches('[');
        key.starts_with(prefix) || key.starts_with(&format!("{}]", prefix.trim_end_matches('.')))
    };
    // With one blank line on each side, keeping any the file already has there.
    let at = |k: usize| {
        let mut out = lines[..k].concat();
        if k > 0 && !blank(lines[k - 1]) {
            out.push_str(nl);
        }
        out.push_str(&block);
        if k < lines.len() && !blank(lines[k]) {
            out.push_str(nl);
        }
        out + &lines[k..].concat()
    };
    // ponytail: a line scan, not a TOML parser: a `[` line inside a multi-line string or array
    // misplaces it, which the check below catches, falling back to the end of the file.
    let after_zox = lines.iter().rposition(|l| header(l) && zox(l)).map(|i| {
        let Some(next) = lines[i + 1..].iter().position(|l| header(l)) else {
            return lines.len();
        };
        let mut k = i + 1 + next;
        // The comments right above the next header lead into it; a comment after a blank line
        // stays with the table it ends.
        while k > i + 1 && comment(lines[k - 1]) {
            k -= 1;
        }
        while k > i + 1 && blank(lines[k - 1]) {
            k -= 1;
        }
        k
    });
    after_zox
        .into_iter()
        .chain([lines.len()])
        .map(at)
        .find(|out| toml::from_str::<toml::Table>(out).is_ok_and(|doc| doc == expected))
        .ok_or_else(by_hand)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCS: &str = "[tool.zox.tasks.docs]\ncommands = [[\"mkdocs\", \"build\"]]\n";
    const RUFF: &str = r#"[project]
name = "p"

[tool.zox.tasks.lint]  # the linter
commands = [["ruff", "check", "."]]

# ruff settings
[tool.ruff]
line-length = 100
"#;

    fn docs(text: &str) -> anyhow::Result<String> {
        insert_task(text, "tool.zox.", "docs", DOCS)
    }

    #[test]
    fn goes_after_the_zox_section_and_keeps_the_rest() {
        let (head, tail) = RUFF.split_at(RUFF.find("\n# ruff").unwrap());
        assert_eq!(docs(RUFF).unwrap(), format!("{head}\n{DOCS}{tail}"));
    }

    #[test]
    fn appends_when_there_is_no_zox_section() {
        let text = "[project]\nname = \"p\"\n";
        assert_eq!(docs(text).unwrap(), format!("{text}\n{DOCS}"));
    }

    #[test]
    fn a_bracket_line_inside_a_string_falls_back_to_the_end() {
        let text = "[tool.zox.tasks.lint]\ncommands = [[\"sh\", \"-c\", \"\"\"\n[not a header]\n\"\"\"]]\n\n[tool.ruff]\nx = 1\n";
        assert_eq!(docs(text).unwrap(), format!("{text}\n{DOCS}"));
    }

    #[test]
    fn an_unindented_array_falls_back_to_the_end() {
        // `["ruff"]` has no comma, so it looks like a header.
        let text = "[tool.zox.tasks.lint]\ncommands = [\n[\"ruff\"]\n]\n\n[tool.ruff]\nx = 1\n";
        let out = docs(text).unwrap();
        assert!(out.parse::<toml::Table>().is_ok(), "{out}");
        assert!(out.starts_with(text) && out.ends_with(DOCS), "{out}");
    }

    #[test]
    fn env_only_config_keeps_the_task_beside_it() {
        let out = docs("[tool.zox.env]\nA = \"1\"\n\n[tool.ruff]\nx = 1\n").unwrap();
        assert_eq!(
            out,
            format!("[tool.zox.env]\nA = \"1\"\n\n{DOCS}\n[tool.ruff]\nx = 1\n")
        );
    }

    #[test]
    fn zox_toml_appends_at_the_end() {
        let text = "[tasks.a]\ncommands = [[\"x\"]]\n\n[env]\nA = \"1\"\n";
        let block = "[tasks.docs]\ncommands = [[\"mkdocs\", \"build\"]]\n";
        let out = insert_task(text, "", "docs", block).unwrap();
        assert_eq!(out, format!("{text}\n{block}"));
    }

    #[test]
    fn multi_line_commands_keep_the_task_beside_its_siblings() {
        let lint = "[tool.zox.tasks.lint]\ncommands = [\n    [\"ruff\", \"check\", \".\"],\n    [\"ruff\", \"format\", \"--check\", \".\"]\n]\n";
        let out = docs(&format!("{lint}\n[tool.ruff]\nx = 1\n")).unwrap();
        assert_eq!(out, format!("{lint}\n{DOCS}\n[tool.ruff]\nx = 1\n"));
    }

    #[test]
    fn a_comment_after_the_last_setting_stays_with_its_table() {
        let lint = "[tool.zox.tasks.lint]\ncommands = [[\"x\"]]\n# cpus = 2\n";
        let out = docs(&format!("{lint}\n[tool.ruff]\nx = 1\n")).unwrap();
        assert_eq!(out, format!("{lint}\n{DOCS}\n[tool.ruff]\nx = 1\n"));
    }

    #[test]
    fn inline_tasks_table_is_refused() {
        let e = docs("[tool.zox]\ntasks = { a = { commands = [[\"x\"]] } }\n").unwrap_err();
        assert!(e.to_string().contains("by hand"), "{e}");
    }

    #[test]
    fn keeps_crlf() {
        let out = docs(&RUFF.replace('\n', "\r\n")).unwrap();
        assert!(!out.replace("\r\n", "").contains('\n'), "{out:?}");
        assert!(out.contains("[tool.zox.tasks.docs]\r\n"), "{out:?}");
    }

    #[test]
    fn adds_a_missing_final_newline() {
        assert_eq!(
            docs("[tool.ruff]\nx = 1").unwrap(),
            format!("[tool.ruff]\nx = 1\n\n{DOCS}")
        );
    }
}
