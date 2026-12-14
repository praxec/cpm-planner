//! `plan.lint`: static checks over a [`PlanGraph`] that never submit it.
//!
//! Every submit-time rule of the planner is reported here as a finding
//! instead of an error, plus advisory checks (rationale, redundancy,
//! milestone coverage). Lint never panics on a malformed graph and its
//! output is deterministic.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::affinity::{MAX_THREAD_CHARS, THREAD_KEY, thread_of};
use crate::graph::{prerequisite_ids, reachability};
use crate::plan::{
    Deliverable, FINISH_ID, MAX_DELIVERABLES, PlanGraph, PrerequisiteKind, START_ID,
};
use crate::waves::{self, WaveReport};

/// How serious a finding is. Orders errors first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// One lint result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintFinding {
    /// Stable machine-readable code, e.g. `CYCLE`.
    pub code: String,
    pub severity: Severity,
    pub message: String,
    /// Deliverables involved (loop order for `CYCLE`).
    pub ids: Vec<String>,
    /// File path, for file findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// All findings for a graph. `clean` means no error or warning findings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintReport {
    pub clean: bool,
    pub findings: Vec<LintFinding>,
    /// The computed delivery-wave structure; absent when the graph is too
    /// malformed to analyse (a cycle, an unknown or duplicate id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waves: Option<WaveReport>,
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

fn has_legacy_rationale(d: &Deliverable, prereq: &str) -> bool {
    d.metadata
        .get("consumes")
        .and_then(|c| c.get(prereq))
        .is_some_and(serde_json::Value::is_string)
}

/// Back edges found by a DFS along prerequisite links, one loop per back
/// edge. Each loop starts and ends at the same id.
fn find_cycles(graph: &PlanGraph, known: &HashSet<&str>) -> Vec<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Active,
        Done,
    }
    let mut by_id: HashMap<&str, &Deliverable> = HashMap::new();
    for d in &graph.deliverables {
        by_id.entry(d.id.as_str()).or_insert(d);
    }
    let mut marks: HashMap<&str, Mark> = HashMap::new();
    let mut cycles = Vec::new();
    for root in &graph.deliverables {
        if marks.contains_key(root.id.as_str()) {
            continue;
        }
        // Iterative DFS: (node, index of next prerequisite to visit).
        let mut stack: Vec<(&str, usize)> = vec![(root.id.as_str(), 0)];
        marks.insert(root.id.as_str(), Mark::Active);
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            let prereqs: Vec<&str> = by_id.get(node).map_or_else(Vec::new, |d| {
                prerequisite_ids(d).filter(|p| known.contains(p)).collect()
            });
            if let Some(&p) = prereqs.get(*next) {
                *next += 1;
                match marks.get(p) {
                    None => {
                        marks.insert(p, Mark::Active);
                        stack.push((p, 0));
                    }
                    Some(Mark::Active) => {
                        if let Some(pos) = stack.iter().position(|(n, _)| *n == p) {
                            let mut ids: Vec<String> =
                                stack[pos..].iter().map(|(n, _)| (*n).to_string()).collect();
                            ids.push(p.to_string());
                            cycles.push(ids);
                        }
                    }
                    Some(Mark::Done) => {}
                }
            } else {
                marks.insert(node, Mark::Done);
                stack.pop();
            }
        }
    }
    cycles
}

/// Fixed-width set of node indices, one bit per node.
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(n: usize) -> Self {
        Self {
            words: vec![0; n.div_ceil(64)],
        }
    }

    fn insert(&mut self, i: usize) {
        self.words[i / 64] |= 1 << (i % 64);
    }

    fn union_with(&mut self, other: &Self) {
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            *a |= *b;
        }
    }

    fn intersects(&self, other: &Self) -> bool {
        self.words.iter().zip(&other.words).any(|(a, b)| a & b != 0)
    }
}

/// `REDUNDANT_EDGE` and `FEEDS_NO_MILESTONE` for an acyclic graph with
/// unique, known ids. Descendant sets are bitsets filled in reverse
/// topological order, so the cost is O(V + E * V / 64).
fn structure_findings(graph: &PlanGraph) -> Vec<LintFinding> {
    let n = graph.deliverables.len();
    let index: HashMap<&str, usize> = graph
        .deliverables
        .iter()
        .enumerate()
        .map(|(i, d)| (d.id.as_str(), i))
        .collect();
    // Distinct prerequisite indices per node, in declaration order.
    let preds: Vec<Vec<usize>> = graph
        .deliverables
        .iter()
        .map(|d| {
            let mut ps: Vec<usize> = Vec::new();
            for p in prerequisite_ids(d) {
                if let Some(&pi) = index.get(p)
                    && !ps.contains(&pi)
                {
                    ps.push(pi);
                }
            }
            ps
        })
        .collect();
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, ps) in preds.iter().enumerate() {
        for &p in ps {
            succs[p].push(i);
        }
    }
    let mut indeg: Vec<usize> = preds.iter().map(Vec::len).collect();
    let mut order: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut head = 0;
    while head < order.len() {
        let u = order[head];
        head += 1;
        for &v in &succs[u] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                order.push(v);
            }
        }
    }
    if order.len() != n {
        // Callers only pass acyclic graphs; never report on a bad order.
        return Vec::new();
    }

    let milestone: Vec<bool> = graph
        .deliverables
        .iter()
        .map(Deliverable::is_milestone)
        .collect();
    let mut desc: Vec<BitSet> = (0..n).map(|_| BitSet::new(n)).collect();
    let mut feeds = vec![false; n];
    for &i in order.iter().rev() {
        let mut set = BitSet::new(n);
        for &s in &succs[i] {
            set.insert(s);
            set.union_with(&desc[s]);
            feeds[i] |= milestone[s] || feeds[s];
        }
        desc[i] = set;
    }

    let mut out = Vec::new();
    for (i, d) in graph.deliverables.iter().enumerate() {
        if preds[i].len() > 1 {
            let mut prereq_set = BitSet::new(n);
            for &p in &preds[i] {
                prereq_set.insert(p);
            }
            for &p in &preds[i] {
                // A DAG node is never its own descendant, so any hit is
                // another prerequisite reachable from `p`.
                if desc[p].intersects(&prereq_set) {
                    let pid = &graph.deliverables[p].id;
                    out.push(finding(
                        "REDUNDANT_EDGE",
                        Severity::Warning,
                        format!(
                            "'{}' <- '{pid}' is redundant: '{pid}' is already an ancestor of another prerequisite",
                            d.id
                        ),
                        vec![d.id.clone(), pid.clone()],
                    ));
                }
            }
        }
    }
    if milestone.iter().any(|&m| m) {
        for (i, d) in graph.deliverables.iter().enumerate() {
            if !milestone[i] && !feeds[i] {
                out.push(finding(
                    "FEEDS_NO_MILESTONE",
                    Severity::Warning,
                    format!("'{}' is neither a milestone nor an ancestor of one", d.id),
                    vec![d.id.clone()],
                ));
            }
        }
    }
    out
}

const REPEATED_CONSUMES_THRESHOLD: usize = 3;
const MILESTONE_FANOUT_THRESHOLD: usize = 3;

fn normalized_consumes(consumes: &str) -> String {
    consumes.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_low_information_consumes(consumes: &str) -> bool {
    let normalized = normalized_consumes(consumes).to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "upstream artifact" | "batch item" | "lane fix merged"
    ) || normalized.starts_with("dev head with ")
}

/// Consumes text describing who is free rather than what is handed over.
/// Capacity belongs in `plan.schedule`; as an edge it fixes a worker limit
/// into the critical path. Whole words, on the normalised lower-case text.
fn names_resource_constraint(consumes: &str) -> bool {
    const PHRASES: [&str; 12] = [
        "agent availability",
        "agent available",
        "capacity",
        "free worker",
        "one at a time",
        "same agent",
        "same worker",
        "scheduling",
        "sequencing",
        "worker availability",
        "worker available",
        "worker slot",
    ];
    let lowered = normalized_consumes(consumes).to_ascii_lowercase();
    let spaced: String = lowered
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    let text = format!(
        " {} ",
        spaced.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    PHRASES
        .iter()
        .any(|phrase| text.contains(&format!(" {phrase} ")))
        || crate::lint_rules::names_resource_pattern(&text)
}

fn is_manual_merge(d: &Deliverable) -> bool {
    d.metadata.get("kind").and_then(serde_json::Value::as_str) == Some("manual")
        || waves::is_gate(d)
}

/// Advisory findings for rationale text which technically exists, but does not
/// identify a real producer/consumer contract. These are deliberately warnings:
/// they make suspect schedule edges visible without rejecting valid plans.
fn consumes_quality_findings(graph: &PlanGraph) -> Vec<LintFinding> {
    let mut out = Vec::new();
    let mut repeated: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut fanout: HashMap<(String, String), Vec<String>> = HashMap::new();
    let by_id: HashMap<&str, &Deliverable> = graph
        .deliverables
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect();

    for dependent in &graph.deliverables {
        for prerequisite in &dependent.prerequisites {
            let Some(consumes) = prerequisite.consumes() else {
                continue;
            };
            let normalized = normalized_consumes(consumes);
            if names_resource_constraint(&normalized) {
                out.push(finding(
                    "RESOURCE_CONSTRAINT_EDGE",
                    Severity::Warning,
                    format!(
                        "'{}' <- '{}' consumes '{consumes}', a resource constraint rather than an \
                         artifact; delete the edge and set capacity in plan.schedule",
                        dependent.id,
                        prerequisite.id()
                    ),
                    vec![dependent.id.clone(), prerequisite.id().to_string()],
                ));
            }
            if is_low_information_consumes(&normalized) {
                out.push(finding(
                    "LOW_INFORMATION_CONSUMES",
                    Severity::Warning,
                    format!(
                        "'{}' consumes '{}' from '{}', which does not identify a specific artifact or interface",
                        dependent.id,
                        consumes,
                        prerequisite.id()
                    ),
                    vec![dependent.id.clone(), prerequisite.id().to_string()],
                ));
            }
            repeated
                .entry(if dependent.metadata.get("release").is_some() {
                    // Compiler-generated release edges name their consumer
                    // by design; keep their exact text as the key.
                    normalized.clone()
                } else {
                    crate::lint_rules::repeat_key(&normalized, &dependent.id)
                })
                .or_default()
                .push((dependent.id.clone(), prerequisite.id().to_string()));
            if by_id
                .get(prerequisite.id())
                .is_some_and(|producer| producer.is_milestone() || is_manual_merge(producer))
            {
                fanout
                    .entry((prerequisite.id().to_string(), normalized))
                    .or_default()
                    .push(dependent.id.clone());
            }
        }
    }

    for (consumes, edges) in repeated {
        if edges.len() < REPEATED_CONSUMES_THRESHOLD {
            continue;
        }
        let mut ids: Vec<String> = edges
            .iter()
            .flat_map(|(dependent, producer)| [dependent.clone(), producer.clone()])
            .collect();
        ids.sort();
        ids.dedup();
        out.push(finding(
            "LOW_INFORMATION_CONSUMES",
            Severity::Warning,
            format!(
                "'{}' is repeated on {} dependency edges; name the specific artifact or interface each edge consumes",
                consumes,
                edges.len()
            ),
            ids,
        ));
    }

    for ((producer, consumes), mut dependents) in fanout {
        if dependents.len() < MILESTONE_FANOUT_THRESHOLD {
            continue;
        }
        dependents.sort();
        let mut ids = vec![producer.clone()];
        ids.extend(dependents);
        out.push(finding(
            "MILESTONE_FANOUT",
            Severity::Warning,
            format!(
                "milestone/manual merge '{producer}' fans out to {} dependents with identical consumes '{}'; check whether this is scheduling order disguised as a dependency",
                ids.len() - 1,
                consumes
            ),
            ids,
        ));
    }
    out
}

/// `THREAD_INVALID`: a `metadata.thread` value that breaks the token rule of
/// [`crate::affinity::thread_token_problem`], so the planner treats the
/// deliverable as unthreaded. Holds on any graph.
fn thread_token_findings(graph: &PlanGraph) -> Vec<LintFinding> {
    graph
        .deliverables
        .iter()
        .filter_map(|d| {
            let value = d.metadata.get(THREAD_KEY)?;
            let problem = crate::affinity::thread_token_error(value)?;
            Some(finding(
                "THREAD_INVALID",
                Severity::Warning,
                format!(
                    "'{}' has metadata.{THREAD_KEY} = {value}, which is not a thread token \
                     ({problem}), so it is treated as unthreaded; use 1 to \
                     {MAX_THREAD_CHARS} ASCII letters, digits, '.', '_' or '-' starting with a \
                     letter or digit, or remove the key",
                    d.id
                ),
                vec![d.id.clone()],
            ))
        })
        .collect()
}

/// `THREAD_BROKEN` for an acyclic graph with unique, known ids. A thread is
/// meant to stay with one agent session, which holds only when its
/// deliverables form one dependency chain that no other thread's deliverable
/// sits inside. Deliverables without a valid `metadata.thread` (see
/// [`thread_of`]) are never checked.
fn thread_findings(graph: &PlanGraph) -> Vec<LintFinding> {
    // Thread token -> members sorted by id, so findings never depend on
    // declaration order.
    let mut threads: std::collections::BTreeMap<&str, Vec<&str>> =
        std::collections::BTreeMap::new();
    let mut threaded: Vec<(&str, &str)> = Vec::new();
    for d in &graph.deliverables {
        if let Some(t) = thread_of(d) {
            threads.entry(t).or_default().push(d.id.as_str());
            threaded.push((d.id.as_str(), t));
        }
    }
    threaded.sort_unstable();
    threads.retain(|_, members| members.len() > 1);
    for members in threads.values_mut() {
        members.sort_unstable();
    }
    if threads.is_empty() {
        return Vec::new();
    }
    let reach = reachability(graph);
    let reaches = |from: &str, to: &str| reach.get(from).is_some_and(|r| r.contains(to));

    let mut out = Vec::new();
    for (thread, members) in threads {
        let unordered = members.iter().enumerate().find_map(|(i, &x)| {
            members[i + 1..]
                .iter()
                .find(|&&y| !reaches(x, y) && !reaches(y, x))
                .map(|&y| (x, y))
        });
        if let Some((x, y)) = unordered {
            out.push(finding(
                "THREAD_BROKEN",
                Severity::Warning,
                format!(
                    "thread '{thread}' is not one dependency chain: '{x}' and '{y}' are not \
                     ordered by prerequisites, so one agent cannot carry its context through \
                     both; add the edge if one consumes the other's artifact, or move one into \
                     its own metadata.{THREAD_KEY}"
                ),
                vec![x.to_string(), y.to_string()],
            ));
            continue;
        }
        // A chain: sort by how many thread members each one precedes.
        let mut chain = members.clone();
        chain.sort_by_key(|&x| {
            std::cmp::Reverse(members.iter().filter(|&&y| reaches(x, y)).count())
        });
        for pair in chain.windows(2) {
            let (x, y) = (pair[0], pair[1]);
            let between: Vec<(&str, &str)> = threaded
                .iter()
                .copied()
                .filter(|&(z, t)| t != thread && reaches(x, z) && reaches(z, y))
                .collect();
            if between.is_empty() {
                continue;
            }
            let named = between
                .iter()
                .map(|(z, t)| format!("'{z}' (thread '{t}')"))
                .collect::<Vec<_>>()
                .join(", ");
            let mut ids = vec![x.to_string(), y.to_string()];
            ids.extend(between.iter().map(|(z, _)| (*z).to_string()));
            out.push(finding(
                "THREAD_BROKEN",
                Severity::Warning,
                format!(
                    "thread '{thread}' is interleaved between '{x}' and '{y}' by {named}, so \
                     its agent must wait on another thread mid-chain; move that work into \
                     thread '{thread}', order it outside the chain, or end the thread at '{x}' \
                     and start a new one at '{y}'"
                ),
                ids,
            ));
        }
    }
    out
}

/// Inputs of [`lint_with`] beyond the graph.
#[derive(Debug, Clone, Copy, Default)]
pub struct LintOptions<'a> {
    /// Project root, for the rules that look at the files a plan claims
    /// (`OWNED_FILE_UNROOTED`, `OVERBROAD_CLAIM`'s file count,
    /// `EDGE_ARTIFACT_UNRESOLVED`'s owned-file symbol search).
    pub root: Option<&'a std::path::Path>,
    /// Raise the "strict" rules of `docs/lint.md` (also `CPM_STRICT_LINT=1`).
    pub strict: bool,
}

/// Lint `graph` with default options (no project root, not strict). Never
/// errors or panics.
pub fn lint(graph: &PlanGraph) -> LintReport {
    lint_with(graph, &LintOptions::default())
}

/// Lint `graph` with `opts`. Never errors or panics.
pub fn lint_with(graph: &PlanGraph, opts: &LintOptions) -> LintReport {
    use Severity::{Error, Info, Warning};
    let mut out: Vec<LintFinding> = Vec::new();

    // Size: an oversized graph gets one finding and no further (quadratic)
    // analysis. Same limit and message as submit.
    if graph.deliverables.len() > MAX_DELIVERABLES {
        out.push(finding(
            "TOO_MANY_DELIVERABLES",
            Error,
            format!(
                "plan has {} deliverables; maximum is {MAX_DELIVERABLES}",
                graph.deliverables.len()
            ),
            Vec::new(),
        ));
        return LintReport {
            clean: false,
            findings: out,
            waves: None,
        };
    }

    // Identity.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut dup_reported: HashSet<&str> = HashSet::new();
    for d in &graph.deliverables {
        if d.id == START_ID || d.id == FINISH_ID {
            out.push(finding(
                "RESERVED_ID",
                Error,
                format!("deliverable id '{}' is reserved", d.id),
                vec![d.id.clone()],
            ));
        }
        if !seen.insert(d.id.as_str()) && dup_reported.insert(d.id.as_str()) {
            out.push(finding(
                "DUPLICATE_ID",
                Error,
                format!("duplicate deliverable id '{}'", d.id),
                vec![d.id.clone()],
            ));
        }
    }
    let duplicated = !dup_reported.is_empty();
    let known: HashSet<&str> = seen;

    // Values: same rules and messages as submit.
    for problem in crate::graph::value_problems(graph) {
        out.push(finding(
            "INVALID_VALUE",
            Error,
            problem.message,
            problem.ids,
        ));
    }

    // References and cycles.
    let mut unknown = false;
    for d in &graph.deliverables {
        for p in prerequisite_ids(d) {
            if !known.contains(p) {
                unknown = true;
                out.push(finding(
                    "UNKNOWN_PREREQUISITE",
                    Error,
                    format!(
                        "prerequisite '{p}' for deliverable '{}' does not exist",
                        d.id
                    ),
                    vec![d.id.clone(), p.to_string()],
                ));
            }
        }
    }
    let cycles = find_cycles(graph, &known);
    let cyclic = !cycles.is_empty();
    for ids in cycles {
        out.push(finding(
            "CYCLE",
            Error,
            format!("prerequisite cycle: {}", ids.join(" -> ")),
            ids,
        ));
    }

    // Shared files: same rule as submit. Reachability is only computed when
    // a shared path actually needs an ordering check.
    let mut reach: Option<HashMap<String, HashSet<String>>> = None;
    let mut claimants: HashMap<&std::path::Path, Vec<(&str, &crate::plan::OwnedFile)>> =
        HashMap::new();
    let mut path_order: Vec<&std::path::Path> = Vec::new();
    for d in &graph.deliverables {
        for f in &d.owned_files {
            claimants
                .entry(f.path())
                .or_insert_with(|| {
                    path_order.push(f.path());
                    Vec::new()
                })
                .push((d.id.as_str(), f));
        }
    }
    for path in path_order {
        let list = &claimants[path];
        for (i, &(x, xf)) in list.iter().enumerate() {
            for &(y, yf) in &list[i + 1..] {
                if x == y || xf.co_claimable(yf) {
                    continue;
                }
                let reach = reach.get_or_insert_with(|| reachability(graph));
                let ordered = reach.get(x).is_some_and(|r| r.contains(y))
                    || reach.get(y).is_some_and(|r| r.contains(x));
                if !ordered {
                    let mut f = finding(
                        "UNORDERED_FILE_OVERLAP",
                        Error,
                        format!(
                            "file '{}' is claimed by '{x}' and '{y}', which are not ordered by prerequisites",
                            path.display()
                        ),
                        vec![x.to_string(), y.to_string()],
                    );
                    f.path = Some(path.display().to_string());
                    out.push(f);
                }
            }
        }
    }

    // Edge quality.
    let by_id: HashMap<&str, &Deliverable> = {
        let mut m = HashMap::new();
        for d in &graph.deliverables {
            m.entry(d.id.as_str()).or_insert(d);
        }
        m
    };
    for d in &graph.deliverables {
        for p in &d.prerequisites {
            if p.consumes().is_none() && !has_legacy_rationale(d, p.id()) {
                out.push(finding(
                    "NO_RATIONALE",
                    Warning,
                    format!(
                        "'{}' depends on '{}' without saying what it consumes",
                        d.id,
                        p.id()
                    ),
                    vec![d.id.clone(), p.id().to_string()],
                ));
            }
            if p.kind() == Some(PrerequisiteKind::Interface)
                && let Some(target) = by_id.get(p.id())
                && target
                    .metadata
                    .get("contract")
                    .and_then(serde_json::Value::as_bool)
                    != Some(true)
            {
                out.push(finding(
                    "INTERFACE_EDGE_NOT_CONTRACT",
                    Warning,
                    format!(
                        "'{}' has an interface edge to '{}', which is not marked metadata.contract = true",
                        d.id,
                        p.id()
                    ),
                    vec![d.id.clone(), p.id().to_string()],
                ));
            }
        }
    }
    out.extend(consumes_quality_findings(graph));
    out.extend(crate::lint_rules::local_findings(graph, opts));

    // Structure checks need a well-formed DAG with unique ids.
    let mut wave_report = None;
    if !cyclic && !unknown && !duplicated {
        out.extend(structure_findings(graph));
        out.extend(thread_findings(graph));
        out.extend(crate::lint_rules::graph_findings(graph, opts));
        wave_report = waves::analyze(graph);
        if let Some(report) = &wave_report {
            out.extend(waves::wave_findings(graph, report));
        }
    }
    out.extend(waves::undeclared_gate_findings(graph));
    out.extend(thread_token_findings(graph));
    out.extend(waves::evidence_scope_findings(graph));
    out.extend(waves::scope_folded_findings(graph));

    if !graph.deliverables.iter().any(Deliverable::is_milestone) {
        out.push(finding(
            "NO_MILESTONE",
            Info,
            "the graph defines no milestone".to_string(),
            Vec::new(),
        ));
    }
    for d in graph.deliverables.iter().filter(|d| !d.is_milestone()) {
        if d.metadata.get("artifact").is_none() {
            out.push(finding(
                "NO_ARTIFACT",
                Info,
                format!("'{}' declares no metadata.artifact", d.id),
                vec![d.id.clone()],
            ));
        }
    }

    out.sort_by(|a, b| {
        (a.severity, &a.code, &a.ids, &a.path, &a.message)
            .cmp(&(b.severity, &b.code, &b.ids, &b.path, &b.message))
    });
    out.dedup();
    let clean = out.iter().all(|f| f.severity == Info);
    LintReport {
        clean,
        findings: out,
        waves: wave_report,
    }
}

/// Append `finding` to `report`, restoring the deterministic finding order
/// and recomputing `clean` ("clean means no error or warning finding").
/// Callers outside `lint` (e.g. `plan.lint` on a stored plan) use this to
/// add a finding without duplicating the ordering rule.
pub fn push_finding(report: &mut LintReport, finding: LintFinding) {
    report.findings.push(finding);
    report.findings.sort_by(|a, b| {
        (a.severity, &a.code, &a.ids, &a.path, &a.message)
            .cmp(&(b.severity, &b.code, &b.ids, &b.path, &b.message))
    });
    report.findings.dedup();
    report.clean = report.findings.iter().all(|f| f.severity == Severity::Info);
}
