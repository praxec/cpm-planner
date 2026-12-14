//! Project-mode lint (#154): `plan.lint {project: true}` or `{lines: [...]}`
//! lints the selected variant of every plan line of a project together.
//!
//! Each line gets its own report: the ordinary [`crate::lint::lint`] over the
//! line's graph with its child nodes read through
//! ([`crate::child_plans::expand`]), plus `PARENT_EDGE_NOT_CONTRACT` and the
//! child-plan findings. On top of that, cross-line findings that no single
//! line can see (ids are `"<line>/<deliverable>"`):
//!
//! - `CROSS_LINE_FILE_OVERLAP` (error): two lines claim one file and at
//!   least one pair of the claims cannot be held at once (an exclusive
//!   claim, or two append claims naming the same region). All-append
//!   overlaps are not reported. Complete deliverables and child nodes (their
//!   files are read through) do not count, nor do two lines where one is a
//!   child of the other (the parent's own lint orders them).
//! - `CROSS_LINE_DUPLICATE` (warning): the same id with the same
//!   `metadata.artifact` text in two lines.
//! - `CROSS_LINE_PLACEHOLDER` (warning): a manual deliverable whose id,
//!   artifact or consumes text names another line: a placeholder that
//!   waits for work it cannot see.
//! - `CROSS_LINE_STATUS_CONTRADICTION` (warning): a Complete deliverable
//!   whose id or artifact names another line as merged while that line has
//!   a gate that is not Complete.
//! - `CYCLE` (error): child links between lines form a loop.
//!
//! The rules are pure functions of the loaded lines, so they are tested
//! without a store.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Serialize;

use crate::child_plans::{self, ChildPlan, ExpandIssue};
use crate::lint::{LintFinding, LintOptions, LintReport, Severity, lint_with, push_finding};
use crate::plan::{Deliverable, DeliverableStatus, OwnedFile, PlanGraph};

/// One plan line as loaded for project lint.
#[derive(Debug, Clone)]
pub struct ProjectLine {
    pub line: String,
    /// The variant linted (the line's selected one, or `main` for a plan
    /// file without a stored line).
    pub variant: String,
    /// The stored plan id, when the line is in the store.
    pub plan_id: Option<String>,
    pub graph: PlanGraph,
    /// Deliverable statuses (child nodes derived); `None` when unknown (a
    /// plan file that was never synced).
    pub statuses: Option<HashMap<String, DeliverableStatus>>,
}

impl ProjectLine {
    fn is_complete(&self, id: &str) -> bool {
        self.statuses
            .as_ref()
            .is_some_and(|s| matches!(s.get(id), Some(DeliverableStatus::Complete)))
    }

    fn complete_ids(&self) -> HashSet<String> {
        self.graph
            .deliverables
            .iter()
            .filter(|d| self.is_complete(&d.id))
            .map(|d| d.id.clone())
            .collect()
    }
}

/// One line's own report.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LineLint {
    pub line: String,
    pub variant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    pub lint: LintReport,
}

/// Everything project-mode `plan.lint` reports. `clean` means no error or
/// warning anywhere: in a line's report or across lines.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectLintReport {
    pub clean: bool,
    /// Cross-line findings.
    pub findings: Vec<LintFinding>,
    pub lines: Vec<LineLint>,
}

/// Lint the lines named in `focus` (every line of `lines` when `None`)
/// together. `lines` is every line of the project, so child nodes resolve
/// even when their line is not in focus.
pub fn lint_project(lines: &[ProjectLine], focus: Option<&[String]>) -> ProjectLintReport {
    lint_project_with(lines, focus, &LintOptions::default())
}

/// [`lint_project`] with explicit lint options (project root, strict mode)
/// for every line's report.
pub fn lint_project_with(
    lines: &[ProjectLine],
    focus: Option<&[String]>,
    opts: &LintOptions<'_>,
) -> ProjectLintReport {
    let by_line: HashMap<&str, &ProjectLine> = lines.iter().map(|l| (l.line.as_str(), l)).collect();
    let in_focus = |line: &str| focus.is_none_or(|f| f.iter().any(|x| x == line));
    let focused: Vec<&ProjectLine> = lines.iter().filter(|l| in_focus(&l.line)).collect();

    let loader = |name: &str| {
        by_line.get(name).map(|l| ChildPlan {
            graph: l.graph.clone(),
            complete: l.complete_ids(),
        })
    };
    let mut reports = Vec::with_capacity(focused.len());
    for l in &focused {
        let expansion = child_plans::expand(&l.graph, Some(&l.line), None, loader);
        let mut report = lint_with(&expansion.graph, opts);
        for f in child_plans::parent_edge_findings(&l.graph) {
            push_finding(&mut report, f);
        }
        for issue in &expansion.issues {
            // Cycles are reported once, across lines, below.
            if !matches!(issue, ExpandIssue::Cycle { .. }) {
                push_finding(&mut report, issue.finding());
            }
        }
        reports.push(LineLint {
            line: l.line.clone(),
            variant: l.variant.clone(),
            plan_id: l.plan_id.clone(),
            lint: report,
        });
    }

    let links: BTreeMap<String, Vec<String>> = lines
        .iter()
        .map(|l| (l.line.clone(), child_plans::child_lines(&l.graph)))
        .collect();
    let mut out = Vec::new();
    for lines in child_plans::line_cycles(&links) {
        if lines.iter().any(|l| in_focus(l)) {
            out.push(ExpandIssue::Cycle { lines }.finding());
        }
    }
    let related = related_lines(&links);
    out.extend(file_overlaps(&focused, &related));
    out.extend(duplicates(&focused));
    let names: Vec<&str> = lines.iter().map(|l| l.line.as_str()).collect();
    out.extend(placeholders(&focused, &names));
    out.extend(contradictions(&focused, &by_line));

    out.sort_by(|a, b| {
        (a.severity, &a.code, &a.ids, &a.path, &a.message)
            .cmp(&(b.severity, &b.code, &b.ids, &b.path, &b.message))
    });
    out.dedup();
    let clean =
        out.iter().all(|f| f.severity == Severity::Info) && reports.iter().all(|r| r.lint.clean);
    ProjectLintReport {
        clean,
        findings: out,
        lines: reports,
    }
}

fn qualified(line: &str, id: &str) -> String {
    format!("{line}/{id}")
}

fn finding(code: &str, severity: Severity, message: String, ids: Vec<String>) -> LintFinding {
    LintFinding {
        code: code.to_string(),
        severity,
        message,
        ids,
        path: None,
    }
}

/// Ordered pairs `(ancestor, descendant)` of lines linked by child links.
fn related_lines(links: &BTreeMap<String, Vec<String>>) -> HashSet<(String, String)> {
    let mut out = HashSet::new();
    for root in links.keys() {
        let mut stack: Vec<&str> = links[root].iter().map(String::as_str).collect();
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some(line) = stack.pop() {
            if !seen.insert(line) {
                continue;
            }
            out.insert((root.clone(), line.to_string()));
            stack.extend(links.get(line).into_iter().flatten().map(String::as_str));
        }
    }
    out
}

fn file_overlaps(
    focused: &[&ProjectLine],
    related: &HashSet<(String, String)>,
) -> Vec<LintFinding> {
    let mut claims: BTreeMap<String, Vec<(&str, &str, &OwnedFile)>> = BTreeMap::new();
    for l in focused {
        for d in &l.graph.deliverables {
            if child_plans::is_child_node(d) || l.is_complete(&d.id) {
                continue;
            }
            for f in &d.owned_files {
                claims
                    .entry(f.path().display().to_string())
                    .or_default()
                    .push((l.line.as_str(), d.id.as_str(), f));
            }
        }
    }
    let mut out = Vec::new();
    for (path, list) in claims {
        let mut ids: BTreeSet<String> = BTreeSet::new();
        for (i, &(xl, xid, xf)) in list.iter().enumerate() {
            for &(yl, yid, yf) in &list[i + 1..] {
                let linked = related.contains(&(xl.to_string(), yl.to_string()))
                    || related.contains(&(yl.to_string(), xl.to_string()));
                if xl == yl || linked || xf.co_claimable(yf) {
                    continue;
                }
                ids.insert(qualified(xl, xid));
                ids.insert(qualified(yl, yid));
            }
        }
        if !ids.is_empty() {
            let ids: Vec<String> = ids.into_iter().collect();
            let mut f = finding(
                "CROSS_LINE_FILE_OVERLAP",
                Severity::Error,
                format!(
                    "file '{path}' is claimed by {} in different plan lines, and at least one \
                     claim is exclusive; no line can order them",
                    ids.join(", ")
                ),
                ids,
            );
            f.path = Some(path);
            out.push(f);
        }
    }
    out
}

fn artifact_text(d: &Deliverable) -> Option<String> {
    match d.metadata.get("artifact")? {
        serde_json::Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn duplicates(focused: &[&ProjectLine]) -> Vec<LintFinding> {
    let mut seen: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for l in focused {
        for d in &l.graph.deliverables {
            if let Some(artifact) = artifact_text(d) {
                seen.entry((d.id.clone(), artifact))
                    .or_default()
                    .push(qualified(&l.line, &d.id));
            }
        }
    }
    seen.into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|((id, _), ids)| {
            finding(
                "CROSS_LINE_DUPLICATE",
                Severity::Warning,
                format!(
                    "'{id}' is defined with the same artifact in several plan lines ({}); keep \
                     it in one line and depend on it through a child plan node",
                    ids.join(", ")
                ),
                ids,
            )
        })
        .collect()
}

/// Whether `text` names plan line `line` (case-insensitive, not inside a
/// longer alphanumeric word).
fn names_line(text: &str, line: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(pos) = text[from..].find(line) {
        let start = from + pos;
        let end = start + line.len();
        let before = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before && after {
            return true;
        }
        from = start + 1;
    }
    false
}

/// The other lines named by `texts`, sorted.
fn named_lines<'a>(texts: &[String], own: &str, names: &[&'a str]) -> Vec<&'a str> {
    let mut out: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| *n != own && texts.iter().any(|t| names_line(t, n)))
        .collect();
    out.sort_unstable();
    out
}

fn is_manual(d: &Deliverable) -> bool {
    d.metadata.get("kind").and_then(serde_json::Value::as_str) == Some("manual")
}

fn placeholders(focused: &[&ProjectLine], names: &[&str]) -> Vec<LintFinding> {
    let mut out = Vec::new();
    for l in focused {
        for d in l.graph.deliverables.iter().filter(|d| is_manual(d)) {
            let mut texts = vec![d.id.clone()];
            texts.extend(artifact_text(d));
            texts.extend(
                d.prerequisites
                    .iter()
                    .filter_map(|p| p.consumes().map(str::to_string)),
            );
            let others = named_lines(&texts, &l.line, names);
            if !others.is_empty() {
                out.push(finding(
                    "CROSS_LINE_PLACEHOLDER",
                    Severity::Warning,
                    format!(
                        "manual deliverable '{}' stands in for work of plan line(s) {}; link the \
                         line with a child plan node (metadata.child_plan) instead of a placeholder",
                        qualified(&l.line, &d.id),
                        others.join(", ")
                    ),
                    vec![qualified(&l.line, &d.id)],
                ));
            }
        }
    }
    out
}

fn contradictions(
    focused: &[&ProjectLine],
    by_line: &HashMap<&str, &ProjectLine>,
) -> Vec<LintFinding> {
    let mut names: Vec<&str> = by_line.keys().copied().collect();
    names.sort_unstable();
    let mut out = Vec::new();
    for l in focused {
        for d in &l.graph.deliverables {
            if !l.is_complete(&d.id) {
                continue;
            }
            let mut texts = vec![d.id.clone()];
            texts.extend(artifact_text(d));
            if !texts.iter().any(|t| names_line(t, "merged")) {
                continue;
            }
            for other in named_lines(&texts, &l.line, &names) {
                let o = by_line[other];
                if o.statuses.is_none() {
                    continue;
                }
                let pending: Vec<String> = o
                    .graph
                    .deliverables
                    .iter()
                    .filter(|g| crate::waves::is_gate(g) && !o.is_complete(&g.id))
                    .map(|g| qualified(other, &g.id))
                    .collect();
                if pending.is_empty() {
                    continue;
                }
                let mut ids = vec![qualified(&l.line, &d.id)];
                ids.extend(pending.iter().cloned());
                out.push(finding(
                    "CROSS_LINE_STATUS_CONTRADICTION",
                    Severity::Warning,
                    format!(
                        "'{}' is complete and names plan line '{other}' as merged, but its \
                         gate(s) {} are not complete",
                        qualified(&l.line, &d.id),
                        pending.join(", ")
                    ),
                    ids,
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::names_line;

    #[test]
    fn names_line_matches_a_hyphenated_prefix() {
        assert!(names_line("workflow-catalog-merged", "workflow-catalog"));
    }

    #[test]
    fn names_line_ignores_a_longer_word() {
        assert!(!names_line("mainline", "main"));
    }
}
