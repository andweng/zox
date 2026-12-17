//! Compact, unique labels for the same plan in the live board, stream, and recap.

use super::{cut, most, strip, width};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

fn columns(width: usize) -> usize {
    (width / 3).max(8)
}

pub(crate) struct Labels {
    names: IndexMap<String, String>,
    pub(crate) width: usize,
}

impl Labels {
    pub(crate) fn terminal<'a>(ids: impl Iterator<Item = &'a str>, cols: usize) -> Self {
        let budget = columns(cols);
        let mut names = IndexMap::new();
        let mut groups: IndexMap<String, Vec<usize>> = IndexMap::new();
        for (index, id) in ids.enumerate() {
            let clean = strip(id);
            let name = shorten(&clean, budget);
            groups.entry(name.clone()).or_default().push(index);
            names.insert(id.to_owned(), name);
        }
        // Keep exact labels and unique abbreviations. For a collision, spend the available columns
        // on the part that varies: among the IDs it collides with, and among its task's other
        // colliding IDs, so a value that set two groups apart (`python=3.12`) is not lost.
        let colliding = || groups.values().filter(|group| group.len() > 1);
        let stripped = |i: usize| strip(names.get_index(i).unwrap().0);
        let mut families: HashMap<String, Vec<String>> = HashMap::new();
        for &i in colliding().flatten() {
            let id = stripped(i);
            families.entry(family(&id).to_owned()).or_default().push(id);
        }
        let family_ends: HashMap<String, (usize, usize)> = families
            .into_iter()
            .filter(|(_, ids)| ids.len() > 1)
            .map(|(family, ids)| (family, common_ends(&ids)))
            .collect();
        let mut used: HashSet<String> = groups.keys().cloned().collect();
        let mut renamed = vec![];
        for group in colliding() {
            let ids: Vec<String> = group.iter().map(|&i| stripped(i)).collect();
            let (prefix, suffix) = common_ends(&ids);
            for (&i, id) in group.iter().zip(&ids) {
                if id.as_str() == names[i].as_str() {
                    continue;
                }
                let (p, s) = family_ends
                    .get(family(id))
                    .map_or((prefix, suffix), |&(p, s)| (prefix.min(p), suffix.min(s)));
                // Whole values: back to the start of the one that differs, on to its end.
                let word = |c: char| c.is_alphanumeric() || c == '.';
                let start = id[..p].trim_end_matches(word).len();
                let end = id.len() - id[id.len() - s..].trim_start_matches(word).len();
                let variation = &id[start..end];
                let distinct = match id[..start].split_once('[') {
                    Some((family, skipped)) => {
                        let gap = if skipped.is_empty() { "" } else { "…" };
                        let label = format!("{}[{gap}", cut(family, budget / 2));
                        let room = budget.saturating_sub(label.width() + 1);
                        format!("{label}{}]", shorten(variation, room))
                    }
                    // The task's name differs, or there is no matrix: from the difference on.
                    None => {
                        let lead = if start == 0 { "" } else { "…" };
                        let room = budget - lead.width();
                        let rest = match id[start..].width() <= room {
                            true => &id[start..],
                            false => variation,
                        };
                        format!("{lead}{}", shorten(rest, room))
                    }
                };
                renamed.push((i, distinct));
            }
        }
        for (i, distinct) in renamed {
            let name = &mut names[i];
            *name = if used.insert(distinct.clone()) {
                distinct
            } else {
                // Even a tiny pane can distinguish labels whose differences do not fit.
                // Keep the suffix stable by using each task's position in plan order.
                let mut serial = i + 1;
                loop {
                    let suffix = format!("#{serial}");
                    let candidate = format!(
                        "{}{}",
                        cut(&distinct, budget.saturating_sub(suffix.len())),
                        suffix
                    );
                    if used.insert(candidate.clone()) {
                        break candidate;
                    }
                    serial += 1;
                }
            };
        }
        let width = names.values().map(|name| name.width()).max().unwrap_or(0);
        Self { names, width }
    }

    /// Every ID whole, as a pipe or CI shows them.
    pub(crate) fn whole<'a>(ids: impl Iterator<Item = &'a str>) -> Self {
        Self::terminal(ids, usize::MAX)
    }

    pub(crate) fn get<'a>(&'a self, id: &'a str) -> &'a str {
        self.names.get(id).map_or(id, String::as_str)
    }

    pub(super) fn padded(&self, id: &str) -> String {
        let name = self.get(id);
        format!(
            "{name}{}",
            " ".repeat(self.width.max(8).saturating_sub(name.width()))
        )
    }
}

/// A task's name: an ID before its matrix values.
fn family(id: &str) -> &str {
    id.split('[').next().unwrap_or(id)
}

/// Byte lengths of shared leading and trailing text, without overlapping on the shortest ID.
fn common_ends(ids: &[String]) -> (usize, usize) {
    let first = &ids[0];
    let common = |id: &str| {
        first
            .chars()
            .zip(id.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum()
    };
    let prefix = ids.iter().map(|id| common(id)).min().unwrap();
    let suffix = ids
        .iter()
        .map(|id| {
            first[prefix..]
                .chars()
                .rev()
                .zip(id[prefix..].chars().rev())
                .take_while(|(a, b)| a == b)
                .map(|(c, _)| c.len_utf8())
                .sum()
        })
        .min()
        .unwrap();
    (prefix, suffix)
}

/// Shorten a label through its center, keeping both its identifying prefix and final coordinates.
fn shorten(id: &str, columns: usize) -> String {
    if width(id) <= columns {
        return id.to_owned();
    }
    if columns == 0 {
        return String::new();
    }
    let head = (columns - 1) / 2;
    let boundaries: Vec<usize> = id.char_indices().map(|(i, _)| i).collect();
    let suffix = |n| {
        &id[boundaries
            .get(boundaries.len() - n)
            .copied()
            .unwrap_or(id.len())..]
    };
    let tail = most(boundaries.len(), |n| {
        suffix(n).width() <= columns - 1 - head
    });
    format!("{}…{}", cut(id, head), suffix(tail))
}
