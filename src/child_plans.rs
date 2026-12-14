//! Plan-of-plans (#154): child plan nodes.
//!
//! A deliverable with `metadata.child_plan: "<line>"` is a *child node*: it
//! stands for the whole selected variant of another plan line of the same
//! project. Three things follow from that.
//!
//! - **Derived status.** A child node is never leased, and
//!   `plan.mark_status` / `plan.accept` on it are refused with
//!   `CHILD_PLAN_DERIVED`. It is complete exactly when its child line is:
//!   every deliverable of the line's selected variant is `Complete` (a
//!   nested child node counts when its own line is complete, recursively).
//!   The mechanism is *computed at read time, reconciled on write*:
//!   `plan.status` reports the derived status, and every execution operation
//!   on the parent (`acquire_cohort`, `mark_status`, `accept`) first
//!   completes the child nodes whose line is complete, inside its own
//!   transaction, so their dependents become ready. Completion is
//!   monotonic: a child line that gains work after its node completed does
//!   not reopen the node.
//! - **Read-through analysis.** [`expand`] is a pure function over the
//!   parent graph and a loader of child lines. For `plan.lint`,
//!   `plan.schedule` and `plan.simulate` each child node's `owned_files`
//!   become its own plus every claim of the child's remaining (not
//!   `Complete`) deliverables, and its length becomes a three-point estimate
//!   of the child's remaining graph: optimistic and pessimistic CPM
//!   makespans, and the levelled makespan (CPM without capacities) as
//!   likely. Child-internal edges never appear in the parent.
//! - **Interface contract.** [`parent_edge_findings`] reports
//!   `PARENT_EDGE_NOT_CONTRACT` for an edge into or out of a child node that
//!   is neither an `interface` edge to a `contract: true` deliverable nor a
//!   fan-in edge into a gate or integration deliverable.
//!
//! Child links between lines must stay acyclic (the owner's DAG rule): a
//! line that reaches itself through child links is a `CYCLE`.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::Transaction;

use crate::lint::{LintFinding, Severity};
use crate::plan::{
    Deliverable, DeliverableStatus, Estimate, MAX_HOURS, OwnedFile, PlanGraph, PlanId,
    PlannerError, PrerequisiteKind,
};
use crate::planner::BasicCpmPlanner;
use crate::resource_schedule::ScheduleRequest;

/// Metadata key naming the child plan line of a child node.
pub const CHILD_PLAN_KEY: &str = "child_plan";

/// `metadata.kind` of an integration deliverable (a valid fan-in target of
/// a child node, like a gate).
pub const INTEGRATION_KIND: &str = "integration";

/// The child line a deliverable stands for: `metadata.child_plan`, trimmed,
/// when it is a non-blank string.
pub fn child_line(d: &Deliverable) -> Option<&str> {
    d.metadata
        .get(CHILD_PLAN_KEY)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Whether `d` is a child plan node.
pub fn is_child_node(d: &Deliverable) -> bool {
    child_line(d).is_some()
}

/// A loaded child line: its selected variant's graph and the ids that are
/// already complete (empty when progress is unknown, e.g. a plan file).
#[derive(Debug, Clone)]
pub struct ChildPlan {
    pub graph: PlanGraph,
    pub complete: HashSet<String>,
}

/// What [`expand`] put in place of one child node.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ExpandedChild {
    /// The child node's id in the parent graph.
    pub id: String,
    /// The child line it stands for.
    pub line: String,
    /// The child's remaining makespans (see the module docs).
    pub estimate: Estimate,
    /// Deliverables of the child still to do.
    pub remaining: usize,
}

/// Why a child node could not be expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpandIssue {
    /// The loader knows no line of that name.
    Unresolved { id: String, line: String },
    /// Child links loop back to a line already being expanded; `lines`
    /// starts and ends with the same line.
    Cycle { lines: Vec<String> },
    /// The child's graph cannot be scheduled (`reason` is the planner
    /// error, e.g. `INVALID_GRAPH: ...` or `INVALID_CAPACITIES: ...`).
    Invalid { line: String, reason: String },
}

impl ExpandIssue {
    /// The issue as a lint finding: `CYCLE` (error), `CHILD_PLAN_UNRESOLVED`
    /// or `CHILD_PLAN_INVALID` (warnings).
    pub fn finding(&self) -> LintFinding {
        match self {
            Self::Unresolved { id, line } => LintFinding {
                code: "CHILD_PLAN_UNRESOLVED".to_string(),
                severity: Severity::Warning,
                message: format!(
                    "'{id}' stands for plan line '{line}', which has no selected variant or plan file"
                ),
                ids: vec![id.clone()],
                path: None,
            },
            Self::Cycle { lines } => LintFinding {
                code: "CYCLE".to_string(),
                severity: Severity::Error,
                message: format!("child plan cycle across lines: {}", lines.join(" -> ")),
                ids: lines.clone(),
                path: None,
            },
            Self::Invalid { line, reason } => LintFinding {
                code: "CHILD_PLAN_INVALID".to_string(),
                severity: Severity::Warning,
                message: format!("child plan line '{line}' cannot be scheduled: {reason}"),
                ids: vec![line.clone()],
                path: None,
            },
        }
    }

    /// The issue as a planner error, for the tools that cannot proceed
    /// without the child (`plan.schedule`, `plan.simulate`).
    pub fn error(&self) -> PlannerError {
        PlannerError::InvalidGraph {
            reason: self.finding().message,
        }
    }
}

/// The parent graph with every resolvable child node read through.
#[derive(Debug, Clone)]
pub struct Expansion {
    pub graph: PlanGraph,
    pub children: Vec<ExpandedChild>,
    pub issues: Vec<ExpandIssue>,
}

/// Read every child node of `graph` through (see the module docs).
///
/// `root_line` is the line `graph` itself belongs to, if known, so a child
/// link back to it is a cycle. `schedule` levels each child's remaining
/// graph for the likely length; without it the likely length is the CPM
/// makespan. `loader` returns a line's selected variant, or `None` for an
/// unknown line. A graph without child nodes is returned unchanged and the
/// loader is never called.
pub fn expand<F>(
    graph: &PlanGraph,
    root_line: Option<&str>,
    schedule: Option<&ScheduleRequest>,
    loader: F,
) -> Expansion
where
    F: Fn(&str) -> Option<ChildPlan>,
{
    let mut ex = Expander {
        loader,
        schedule,
        cache: HashMap::new(),
        stack: root_line.map(str::to_string).into_iter().collect(),
        issues: Vec::new(),
    };
    let (graph, children) = ex.expand_graph(graph);
    Expansion {
        graph,
        children,
        issues: ex.issues,
    }
}

type Summary = Result<(Estimate, Vec<OwnedFile>, usize), ()>;

struct Expander<'a, F> {
    loader: F,
    schedule: Option<&'a ScheduleRequest>,
    /// Per line: its summary, or `Err` once an issue was recorded for it.
    cache: HashMap<String, Summary>,
    stack: Vec<String>,
    issues: Vec<ExpandIssue>,
}

impl<F: Fn(&str) -> Option<ChildPlan>> Expander<'_, F> {
    fn issue(&mut self, issue: ExpandIssue) {
        if !self.issues.contains(&issue) {
            self.issues.push(issue);
        }
    }

    fn expand_graph(&mut self, graph: &PlanGraph) -> (PlanGraph, Vec<ExpandedChild>) {
        let mut out = graph.clone();
        let mut children = Vec::new();
        for d in &mut out.deliverables {
            let Some(line) = child_line(d).map(str::to_string) else {
                continue;
            };
            let Some((estimate, files, remaining)) = self.summarize(&d.id, &line) else {
                continue;
            };
            for f in files {
                if !d.owned_files.contains(&f) {
                    d.owned_files.push(f);
                }
            }
            d.duration_hours = None;
            d.estimated_effort_hours = None;
            d.estimate = Some(estimate);
            children.push(ExpandedChild {
                id: d.id.clone(),
                line,
                estimate,
                remaining,
            });
        }
        (out, children)
    }

    fn summarize(&mut self, id: &str, line: &str) -> Option<(Estimate, Vec<OwnedFile>, usize)> {
        if let Some(pos) = self.stack.iter().position(|l| l == line) {
            let mut lines = self.stack[pos..].to_vec();
            lines.push(line.to_string());
            self.issue(ExpandIssue::Cycle { lines });
            return None;
        }
        if let Some(cached) = self.cache.get(line) {
            return cached.clone().ok();
        }
        let Some(child) = (self.loader)(line) else {
            self.issue(ExpandIssue::Unresolved {
                id: id.to_string(),
                line: line.to_string(),
            });
            return None;
        };
        self.stack.push(line.to_string());
        let (expanded, _) = self.expand_graph(&child.graph);
        self.stack.pop();
        let remaining = remaining_graph(&expanded, &child.complete);
        let summary = match remaining_estimate(&remaining, self.schedule) {
            Ok(estimate) => {
                let mut files: Vec<OwnedFile> = Vec::new();
                for f in remaining.deliverables.iter().flat_map(|d| &d.owned_files) {
                    if !files.contains(f) {
                        files.push(f.clone());
                    }
                }
                Ok((estimate, files, remaining.deliverables.len()))
            }
            Err(err) => {
                self.issue(ExpandIssue::Invalid {
                    line: line.to_string(),
                    reason: err.to_string(),
                });
                Err(())
            }
        };
        self.cache.insert(line.to_string(), summary.clone());
        summary.ok()
    }
}

/// `graph` without its `complete` deliverables and the edges to them.
fn remaining_graph(graph: &PlanGraph, complete: &HashSet<String>) -> PlanGraph {
    let mut out = graph.clone();
    out.deliverables.retain(|d| !complete.contains(&d.id));
    for d in &mut out.deliverables {
        d.prerequisites.retain(|p| !complete.contains(p.id()));
    }
    out
}

/// `graph` with every deliverable scheduled by its three-point estimate set
/// to the point `pick` chooses.
fn at_point(graph: &PlanGraph, pick: fn(&Estimate) -> f32) -> PlanGraph {
    let mut out = graph.clone();
    for d in &mut out.deliverables {
        if d.duration_hours.is_none()
            && d.estimated_effort_hours.is_none()
            && let Some(e) = d.estimate
        {
            d.estimated_effort_hours = Some(pick(&e));
        }
    }
    out
}

fn cpm_makespan(graph: &PlanGraph) -> Result<f32, PlannerError> {
    crate::validate::validate_graph(graph)?;
    Ok(crate::schedule::compute_cpm(graph)?.critical_path_duration)
}

/// The three-point estimate of a remaining child graph (zero when empty).
fn remaining_estimate(
    graph: &PlanGraph,
    schedule: Option<&ScheduleRequest>,
) -> Result<Estimate, PlannerError> {
    if graph.deliverables.is_empty() {
        return Ok(Estimate {
            optimistic: 0.0,
            likely: 0.0,
            pessimistic: 0.0,
        });
    }
    let optimistic = cpm_makespan(&at_point(graph, |e| e.optimistic))?;
    let likely = match schedule {
        Some(req) => crate::resource_schedule::resource_schedule(graph, req)?.makespan,
        None => cpm_makespan(graph)?,
    };
    let pessimistic = cpm_makespan(&at_point(graph, |e| e.pessimistic))?;
    // Levelling can stretch the likely length past the CPM pessimistic one;
    // the estimate must stay ordered and in range.
    let optimistic = optimistic.min(MAX_HOURS);
    let likely = likely.max(optimistic).min(MAX_HOURS);
    let pessimistic = pessimistic.max(likely).min(MAX_HOURS);
    Ok(Estimate {
        optimistic,
        likely,
        pessimistic,
    })
}

fn kind_of(d: &Deliverable) -> Option<&str> {
    d.metadata.get("kind").and_then(serde_json::Value::as_str)
}

/// Whether `d` is a gate or integration deliverable (a valid fan-in target
/// for an edge out of a child node).
pub fn is_fan_in_target(d: &Deliverable) -> bool {
    crate::waves::is_gate(d) || kind_of(d) == Some(INTEGRATION_KIND)
}

fn is_contract(d: &Deliverable) -> bool {
    d.metadata
        .get("contract")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// `PARENT_EDGE_NOT_CONTRACT` (warning) for every edge into or out of a
/// child node that is neither an `interface` edge to a `contract: true`
/// deliverable nor a fan-in edge into a gate or integration deliverable.
pub fn parent_edge_findings(graph: &PlanGraph) -> Vec<LintFinding> {
    let by_id: HashMap<&str, &Deliverable> = graph
        .deliverables
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect();
    let mut out = Vec::new();
    for d in &graph.deliverables {
        for p in &d.prerequisites {
            let Some(prereq) = by_id.get(p.id()) else {
                continue;
            };
            if !is_child_node(d) && !is_child_node(prereq) {
                continue;
            }
            let contract_edge =
                p.kind() == Some(PrerequisiteKind::Interface) && is_contract(prereq);
            if contract_edge || is_fan_in_target(d) {
                continue;
            }
            out.push(LintFinding {
                code: "PARENT_EDGE_NOT_CONTRACT".to_string(),
                severity: Severity::Warning,
                message: format!(
                    "'{}' depends on '{}' across a child plan boundary; make it an interface \
                     edge to a contract: true deliverable, or a fan-in into a gate or \
                     integration deliverable",
                    d.id,
                    p.id()
                ),
                ids: vec![d.id.clone(), p.id().to_string()],
                path: None,
            });
        }
    }
    out
}

/// The child lines `graph` links to, sorted and deduplicated.
pub fn child_lines(graph: &PlanGraph) -> Vec<String> {
    let mut lines: Vec<String> = graph
        .deliverables
        .iter()
        .filter_map(child_line)
        .map(str::to_string)
        .collect();
    lines.sort();
    lines.dedup();
    lines
}

/// Loops in the line graph `links` (line -> child lines), one per back
/// edge; each starts and ends with the same line. Deterministic.
pub fn line_cycles(links: &BTreeMap<String, Vec<String>>) -> Vec<Vec<String>> {
    fn visit(
        line: &str,
        links: &BTreeMap<String, Vec<String>>,
        stack: &mut Vec<String>,
        done: &mut HashSet<String>,
        out: &mut Vec<Vec<String>>,
    ) {
        if let Some(pos) = stack.iter().position(|l| l == line) {
            let mut lines = stack[pos..].to_vec();
            lines.push(line.to_string());
            out.push(lines);
            return;
        }
        if done.contains(line) {
            return;
        }
        stack.push(line.to_string());
        for child in links.get(line).into_iter().flatten() {
            visit(child, links, stack, done, out);
        }
        stack.pop();
        done.insert(line.to_string());
    }
    let mut out = Vec::new();
    let mut done = HashSet::new();
    for line in links.keys() {
        visit(line, links, &mut Vec::new(), &mut done, &mut out);
    }
    out
}

// ── Store side ───────────────────────────────────────────────────────────────

/// Whether the selected variant of `line` is complete, counting nested
/// child nodes by their own lines. An unknown line, a line without a
/// selected variant, or a line already on `visiting` (a cycle) is not.
fn line_complete(
    tx: &Transaction<'_>,
    project: &str,
    line: &str,
    visiting: &mut Vec<String>,
) -> Result<bool, PlannerError> {
    if visiting.iter().any(|l| l == line) {
        return Ok(false);
    }
    let plan_id = match crate::portfolio::resolve_line(tx, project, line) {
        Ok(plan_id) => plan_id,
        Err(PlannerError::PlanNotFound { .. }) => return Ok(false),
        Err(err) => return Err(err),
    };
    let Some(state) = crate::plan_store::load_plan_state(tx, &plan_id)? else {
        return Ok(false);
    };
    visiting.push(line.to_string());
    let complete = derived_complete_ids(tx, project, &state.graph, &state.statuses, visiting)?;
    visiting.pop();
    Ok(state
        .graph
        .deliverables
        .iter()
        .all(|d| complete.contains(&d.id)))
}

/// Stored `Complete` ids plus the child nodes whose line is complete.
fn derived_complete_ids(
    tx: &Transaction<'_>,
    project: &str,
    graph: &PlanGraph,
    statuses: &HashMap<String, DeliverableStatus>,
    visiting: &mut Vec<String>,
) -> Result<HashSet<String>, PlannerError> {
    let mut out = HashSet::new();
    for d in &graph.deliverables {
        let stored = matches!(statuses.get(&d.id), Some(DeliverableStatus::Complete));
        let derived = !stored
            && match child_line(d) {
                Some(line) => line_complete(tx, project, line, visiting)?,
                None => false,
            };
        if stored || derived {
            out.insert(d.id.clone());
        }
    }
    Ok(out)
}

/// Child nodes of `plan_id` that are not stored `Complete` but whose line is
/// complete. Empty for an unnamed plan (it has no project to resolve lines
/// in).
pub(crate) fn derived_completions(
    tx: &Transaction<'_>,
    plan_id: &PlanId,
    graph: &PlanGraph,
    statuses: &HashMap<String, DeliverableStatus>,
) -> Result<Vec<String>, PlannerError> {
    if !graph.deliverables.iter().any(is_child_node) {
        return Ok(Vec::new());
    }
    let Some(info) = crate::portfolio::variant_info(tx, plan_id)? else {
        return Ok(Vec::new());
    };
    let mut visiting = vec![info.name.clone()];
    let complete = derived_complete_ids(tx, &info.project, graph, statuses, &mut visiting)?;
    Ok(graph
        .deliverables
        .iter()
        .filter(|d| {
            is_child_node(d)
                && complete.contains(&d.id)
                && !matches!(statuses.get(&d.id), Some(DeliverableStatus::Complete))
        })
        .map(|d| d.id.clone())
        .collect())
}

/// `CHILD_PLAN_DERIVED` when `deliverable_id` of `graph` is a child node.
pub(crate) fn refuse_child_node(
    plan_id: &PlanId,
    graph: &PlanGraph,
    deliverable_id: &str,
) -> Result<(), PlannerError> {
    match graph
        .deliverables
        .iter()
        .find(|d| d.id == deliverable_id)
        .and_then(child_line)
    {
        Some(line) => Err(PlannerError::ChildPlanDerived {
            plan_id: plan_id.0.clone(),
            deliverable_id: deliverable_id.to_string(),
            line: line.to_string(),
        }),
        None => Ok(()),
    }
}

impl BasicCpmPlanner {
    /// `(project, line name)` of the named variant owning `plan_id`;
    /// `None` for an unnamed plan.
    pub(crate) fn plan_line(
        &self,
        plan_id: &PlanId,
    ) -> Result<Option<(String, String)>, PlannerError> {
        self.store().read_tx(|tx| {
            Ok(crate::portfolio::variant_info(tx, plan_id)?.map(|info| (info.project, info.name)))
        })
    }

    /// The selected variant of `line` in `project` with its complete ids
    /// (child nodes counted by their lines), or `None` for an unknown line
    /// or one without a selected variant.
    pub(crate) fn child_plan(
        &self,
        project: &str,
        line: &str,
    ) -> Result<Option<(PlanId, ChildPlan)>, PlannerError> {
        self.store().read_tx(|tx| {
            let plan_id = match crate::portfolio::resolve_line(tx, project, line) {
                Ok(plan_id) => plan_id,
                Err(PlannerError::PlanNotFound { .. }) => return Ok(None),
                Err(err) => return Err(err),
            };
            let Some(state) = crate::plan_store::load_plan_state(tx, &plan_id)? else {
                return Ok(None);
            };
            let mut visiting = vec![line.to_string()];
            let complete =
                derived_complete_ids(tx, project, &state.graph, &state.statuses, &mut visiting)?;
            Ok(Some((
                plan_id,
                ChildPlan {
                    graph: state.graph,
                    complete,
                },
            )))
        })
    }

    /// Ids of `plan_id`'s child nodes whose line is complete, for
    /// `plan.status` (derived at read time).
    pub(crate) fn derived_child_completions(
        &self,
        plan_id: &PlanId,
    ) -> Result<Vec<String>, PlannerError> {
        self.store().read_tx(|tx| {
            let Some(state) = crate::plan_store::load_plan_state(tx, plan_id)? else {
                return Ok(Vec::new());
            };
            derived_completions(tx, plan_id, &state.graph, &state.statuses)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(v: serde_json::Value) -> PlanGraph {
        serde_json::from_value(v).expect("graph")
    }

    #[test]
    fn line_cycles_finds_a_two_line_loop() {
        let mut links = BTreeMap::new();
        links.insert("a".to_string(), vec!["b".to_string()]);
        links.insert("b".to_string(), vec!["a".to_string()]);
        assert_eq!(line_cycles(&links), vec![vec!["a", "b", "a"]]);
    }

    #[test]
    fn remaining_graph_drops_complete_prerequisite_edges() {
        let g = graph(serde_json::json!({"deliverables": [
            {"id": "a", "owned_files": ["a"], "prerequisites": []},
            {"id": "b", "owned_files": ["b"], "prerequisites": ["a"]}
        ]}));
        let done: HashSet<String> = ["a".to_string()].into();
        assert!(
            remaining_graph(&g, &done).deliverables[0]
                .prerequisites
                .is_empty()
        );
    }
}
