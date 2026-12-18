//! The scheduler: pure bookkeeping, no I/O. It starts nodes in plan order while
//! their CPU cost fits the free pool, never backfilling past a ready node that does not fit, and
//! blocks everything downstream of a node that did not pass.

use crate::ir::{CpuBudget, TaskGraph, topo_order};
use indexmap::IndexMap;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    Blocked,
    Cancelled,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Blocked => "blocked",
            Outcome::Cancelled => "cancelled",
        }
    }
}

/// What stopped the run before its plan finished: `report.json`'s `stop`.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RunStop {
    FailFast { task: String },
    Signal { signal: crate::sys::StopCause },
}

pub struct Scheduler {
    /// Every node (builds and tasks), in plan order.
    order: Vec<String>,
    cost: HashMap<String, usize>,
    deps: HashMap<String, Vec<String>>,
    dependents: HashMap<String, Vec<String>>,
    running: HashMap<String, usize>,
    outcomes: IndexMap<String, Outcome>,
    /// For each blocked node, the node that did not pass and so blocked it.
    blocked_by: HashMap<String, String>,
    pool: usize,
    free: usize,
    limit: usize,
}

impl Scheduler {
    /// `g` must be a selected plan, which `select` has already checked for cycles. At most `limit`
    /// nodes run at once; it does not change a node's CPUs, so `{cpus}` depends only on `pool`.
    pub fn new(g: &TaskGraph, pool: usize, limit: usize) -> Scheduler {
        let pool = pool.max(1);
        let order = topo_order(g).expect("a selected plan has no cycles");
        let cost = |id: &str| match g.tasks.get(id) {
            Some(t) if t.interactive => pool,
            Some(t) => match t.cpus {
                CpuBudget::Fixed(n) => n.get().min(pool),
                CpuBudget::Auto => pool,
            },
            None => 1,
        };
        let mut deps = HashMap::new();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
        for id in &order {
            let d = g.deps(id);
            for dep in &d {
                dependents.entry(dep.clone()).or_default().push(id.clone());
            }
            deps.insert(id.clone(), d);
        }
        Scheduler {
            cost: order.iter().map(|id| (id.clone(), cost(id))).collect(),
            order,
            deps,
            dependents,
            running: HashMap::new(),
            outcomes: IndexMap::new(),
            blocked_by: HashMap::new(),
            pool,
            free: pool,
            limit: limit.max(1),
        }
    }

    /// Whether no two nodes can ever run at once: the limit is 1, or every two nodes
    /// depend one on the other, directly or not, or together cost more than the pool.
    pub fn serial(&self) -> bool {
        if self.limit == 1 {
            return true;
        }
        // Each node's prerequisites, direct or not; plan order puts them first.
        let mut before: HashMap<&str, HashSet<&str>> = HashMap::new();
        for (i, b) in self.order.iter().enumerate() {
            let mut all = HashSet::new();
            for d in &self.deps[b] {
                all.insert(d.as_str());
                all.extend(&before[d.as_str()]);
            }
            let apart = |a: &String| !all.contains(a.as_str());
            if self.order[..i]
                .iter()
                .any(|a| apart(a) && self.cost[a] + self.cost[b] <= self.pool)
            {
                return false;
            }
            before.insert(b, all);
        }
        true
    }

    fn pending(&self, id: &str) -> bool {
        !self.running.contains_key(id) && !self.outcomes.contains_key(id)
    }

    /// Starts every node it can now, returning each with its CPU cost.
    pub fn dispatch(&mut self) -> Vec<(String, usize)> {
        let mut started = Vec::new();
        for id in &self.order {
            let ready = self.deps[id]
                .iter()
                .all(|d| self.outcomes.get(d) == Some(&Outcome::Passed));
            if !self.pending(id) || !ready {
                continue;
            }
            let cost = self.cost[id];
            if cost > self.free || self.running.len() + started.len() >= self.limit {
                break;
            }
            self.free -= cost;
            started.push((id.clone(), cost));
        }
        for (id, cost) in &started {
            self.running.insert(id.clone(), *cost);
        }
        started
    }

    /// Records `o` for a running node and frees its CPUs. Unless it passed, every transitive
    /// dependent that has not started is `Blocked`.
    pub fn complete(&mut self, id: &str, o: Outcome) {
        if let Some(cost) = self.running.remove(id) {
            self.free += cost;
        }
        self.outcomes.insert(id.to_string(), o);
        if o == Outcome::Passed {
            return;
        }
        let mut stack = self.dependents.get(id).cloned().unwrap_or_default();
        while let Some(d) = stack.pop() {
            if self.pending(&d) {
                self.outcomes.insert(d.clone(), Outcome::Blocked);
                self.blocked_by.insert(d.clone(), id.to_string());
                stack.extend(self.dependents.get(&d).cloned().unwrap_or_default());
            }
        }
    }

    /// The prerequisite that did not pass and blocked `id`, not an intermediate blocked node.
    pub fn blocked_by(&self, id: &str) -> Option<&str> {
        self.blocked_by.get(id).map(String::as_str)
    }

    /// Marks every node that has not started `Cancelled` (fail-fast, Ctrl+C).
    pub fn cancel_pending(&mut self) {
        let pending: Vec<String> = self
            .order
            .iter()
            .filter(|id| self.pending(id))
            .cloned()
            .collect();
        for id in pending {
            self.outcomes.insert(id, Outcome::Cancelled);
        }
    }

    pub fn finished(&self) -> bool {
        self.running.is_empty() && self.outcomes.len() == self.order.len()
    }

    /// Outcomes in the order nodes finished.
    pub fn outcomes(&self) -> &IndexMap<String, Outcome> {
        &self.outcomes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn graph(toml: &str) -> TaskGraph {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            format!("[project]\nname = \"demo\"\n{toml}"),
        )
        .unwrap();
        std::fs::write(dir.path().join("uv.lock"), "").unwrap();
        crate::config::all(dir.path(), &[])
    }

    fn pair(id: &str, cpus: usize) -> (String, usize) {
        (id.to_string(), cpus)
    }

    #[test]
    fn serial_when_no_two_nodes_can_run_at_once() {
        let serial = |toml: &str, pool, limit| Scheduler::new(&graph(toml), pool, limit).serial();
        let ab = "[tool.zox.tasks.a]\n[tool.zox.tasks.b]\n";
        assert!(!serial(ab, 4, usize::MAX));
        assert!(serial(ab, 4, 1));
        assert!(serial(ab, 1, usize::MAX));
        let chain = "[tool.zox.tasks.a]\n[tool.zox.tasks.b]\ndepends_on = [\"a\"]\n\
                     [tool.zox.tasks.c]\ndepends_on = [\"b\"]\n";
        assert!(serial(chain, 4, usize::MAX));
        let auto = "[tool.zox.tasks.a]\ncpus = \"auto\"\n[tool.zox.tasks.b]\ncpus = \"auto\"\n";
        assert!(serial(auto, 4, usize::MAX));
        let sized = "[tool.zox.tasks.a]\ncpus = 2\n[tool.zox.tasks.b]\ncpus = 3\n";
        assert!(serial(sized, 4, usize::MAX));
        assert!(!serial(sized, 5, usize::MAX));
        let wheel =
            "[tool.zox.tasks.w]\npackage = \"wheel\"\n[tool.zox.tasks.v]\ncpus = \"auto\"\n";
        assert!(serial(wheel, 4, usize::MAX));
    }

    #[test]
    fn blocked_tasks_name_the_prerequisite_that_did_not_pass() {
        let g = graph(
            "[tool.zox.tasks.a]\n[tool.zox.tasks.b]\ndepends_on = [\"a\"]\n[tool.zox.tasks.c]\ndepends_on = [\"b\"]\n",
        );
        let mut s = Scheduler::new(&g, 4, usize::MAX);
        assert_eq!(s.dispatch(), [pair("a", 1)]);
        s.complete("a", Outcome::Failed);
        assert_eq!(s.blocked_by("b"), Some("a"));
        assert_eq!(s.blocked_by("c"), Some("a"));
        assert_eq!(s.blocked_by("a"), None);
    }

    #[test]
    fn auto_waits_for_whole_pool() {
        let g = graph(
            "[tool.zox.tasks.lint]\n[tool.zox.tasks.test]\ncpus = \"auto\"\n[tool.zox.tasks.type]\n",
        );
        let mut s = Scheduler::new(&g, 4, usize::MAX);
        assert_eq!(s.dispatch(), [pair("lint", 1)]);
        assert_eq!(s.dispatch(), []);
        s.complete("lint", Outcome::Passed);
        assert_eq!(s.dispatch(), [pair("test", 4)]);
        s.complete("test", Outcome::Passed);
        assert_eq!(s.dispatch(), [pair("type", 1)]);
        s.complete("type", Outcome::Passed);
        assert!(s.finished());
    }

    #[test]
    fn limit_runs_one_at_a_time_at_full_width() {
        let g = graph("[tool.zox.tasks.a]\ncpus = 2\n[tool.zox.tasks.b]\ncpus = 2\n");
        let mut s = Scheduler::new(&g, 8, 1);
        assert_eq!(s.dispatch(), [pair("a", 2)]);
        assert_eq!(s.dispatch(), []);
        s.complete("a", Outcome::Passed);
        assert_eq!(s.dispatch(), [pair("b", 2)]);
    }

    #[test]
    fn fixed_is_clamped() {
        let g = graph("[tool.zox.tasks.big]\ncpus = 8\n");
        let mut s = Scheduler::new(&g, 2, usize::MAX);
        assert_eq!(s.dispatch(), [pair("big", 2)]);
    }

    #[test]
    fn failure_blocks_transitive_dependents() {
        let g = graph(
            "[tool.zox.tasks.a]\n[tool.zox.tasks.b]\ndepends_on = [\"a\"]\n\
             [tool.zox.tasks.c]\ndepends_on = [\"b\"]\n[tool.zox.tasks.d]\n",
        );
        let mut s = Scheduler::new(&g, 1, usize::MAX);
        assert_eq!(s.dispatch(), [pair("a", 1)]);
        s.complete("a", Outcome::Failed);
        assert_eq!(s.outcomes()["b"], Outcome::Blocked);
        assert_eq!(s.outcomes()["c"], Outcome::Blocked);
        assert_eq!(s.dispatch(), [pair("d", 1)]);
        s.complete("d", Outcome::Passed);
        assert!(s.finished());
        assert_eq!(s.outcomes().len(), 4);
    }

    #[test]
    fn cancel_pending_marks_unstarted() {
        let g = graph("[tool.zox.tasks.a]\n[tool.zox.tasks.b]\n[tool.zox.tasks.c]\n");
        let mut s = Scheduler::new(&g, 1, usize::MAX);
        assert_eq!(s.dispatch(), [pair("a", 1)]);
        s.cancel_pending();
        assert_eq!(s.outcomes()["b"], Outcome::Cancelled);
        assert_eq!(s.outcomes()["c"], Outcome::Cancelled);
        assert!(!s.finished(), "a is still running");
        assert_eq!(s.dispatch(), []);
        s.complete("a", Outcome::Cancelled);
        assert!(s.finished());
    }

    #[test]
    fn deps_gate_dispatch() {
        let g = graph(
            "[tool.zox.tasks.a]\n[tool.zox.tasks.b]\ndepends_on = [\"a\"]\n[tool.zox.tasks.c]\n",
        );
        let mut s = Scheduler::new(&g, 4, usize::MAX);
        assert_eq!(s.dispatch(), [pair("a", 1), pair("c", 1)]);
        s.complete("a", Outcome::Passed);
        assert_eq!(s.dispatch(), [pair("b", 1)]);
    }

    #[test]
    fn interactive_runs_solo() {
        let g = graph(
            "[tool.zox.tasks.a]\n[tool.zox.tasks.serve]\ninteractive = true\n[tool.zox.tasks.c]\n",
        );
        let mut s = Scheduler::new(&g, 4, usize::MAX);
        assert_eq!(s.dispatch(), [pair("a", 1)]);
        s.complete("a", Outcome::Passed);
        assert_eq!(s.dispatch(), [pair("serve", 4)]);
        s.complete("serve", Outcome::Passed);
        assert_eq!(s.dispatch(), [pair("c", 1)]);
    }

    #[test]
    fn build_nodes_cost_one_and_gate_their_task() {
        let g = graph("[tool.zox.tasks.w]\npackage = \"wheel\"\ncpus = 2\n");
        let mut s = Scheduler::new(&g, 4, usize::MAX);
        assert_eq!(s.dispatch(), [pair("zox-wheel", 1)]);
        s.complete("zox-wheel", Outcome::Failed);
        assert_eq!(s.outcomes()["w"], Outcome::Blocked);
        assert!(s.finished());
    }
}
