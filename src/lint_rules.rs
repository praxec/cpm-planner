//! The plan-modelling lint rules of December 2026 (#145, #155, #156, #157,
//! #158, #160 and #163), called by [`crate::lint::lint_with`].
//!
//! Every rule here is advisory: `warning` or `info` by default, so a plan
//! that submits today still submits. `strict` ([`LintOptions::strict`] or
//! `CPM_STRICT_LINT=1`) raises the rules marked "strict" in `docs/lint.md`;
//! `CPM_STRICT_EDGES=1` raises only `EDGE_NO_ARTIFACT_REF`.
//!
//! Rules that need a project root (`OWNED_FILE_UNROOTED`, the file count of
//! `OVERBROAD_CLAIM`, the owned-file search of `EDGE_ARTIFACT_UNRESOLVED`)
//! are skipped without one. Rules that need reachability or a topological
//! order run only on a well-formed graph (no cycle, unknown or duplicate id).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::estimator::EffortEstimator;
use crate::evidence::{CANDIDATE_KEY, Scope, scope_requirement};
use crate::graph::{prerequisite_ids, reachability};
use crate::lint::{LintFinding, LintOptions, Severity};
use crate::plan::{Deliverable, FileMode, OwnedFile, PlanGraph, Prerequisite, Relation};
use crate::resource_schedule::{ResourceSchedule, WaitKind};
use crate::schedule::scheduled_length;
use crate::waves;

/// Env switch raising every "strict" rule (same as `strict: true`).
pub const STRICT_LINT_ENV: &str = "CPM_STRICT_LINT";
/// Env switch raising `EDGE_NO_ARTIFACT_REF` alone to a per-edge warning.
pub const STRICT_EDGES_ENV: &str = "CPM_STRICT_EDGES";
/// Env override of the `OVERBROAD_CLAIM` file limit.
pub const OVERBROAD_FILES_ENV: &str = "CPM_OVERBROAD_FILES";
/// Default `OVERBROAD_CLAIM` file limit.
pub const DEFAULT_OVERBROAD_FILES: usize = 50;
/// An exclusive directory claim this shallow or shallower is overbroad.
pub const OVERBROAD_MAX_DEPTH: usize = 3;
/// `COPIED_PRODUCER_ARTIFACT`: consecutive characters copied.
pub const COPIED_ARTIFACT_CHARS: usize = 50;
/// `DUPLICATE_DECISION`: Jaccard word overlap.
pub const DUPLICATE_DECISION_JACCARD: f32 = 0.6;
/// `FAN_IN_CARAVAN` point 1 and 3: chain length.
pub const CARAVAN_MIN_CHAIN: usize = 3;
/// `FAN_IN_CARAVAN` point 2: direct work prerequisites of the candidate.
pub const CARAVAN_MAX_LANES: usize = 4;
/// `FAN_IN_CARAVAN` point 2: `a` and `b` of the `a + b * lanes` threshold.
pub const CARAVAN_BASE_HOURS_ENV: &str = "CPM_CARAVAN_BASE_HOURS";
pub const CARAVAN_LANE_HOURS_ENV: &str = "CPM_CARAVAN_LANE_HOURS";
pub const DEFAULT_CARAVAN_BASE_HOURS: f32 = 4.0;
pub const DEFAULT_CARAVAN_LANE_HOURS: f32 = 0.5;
/// Largest owned file read when looking for an `artifact_ref.symbol`.
const MAX_SYMBOL_FILE_BYTES: u64 = 1 << 20;

/// Owners that are executor pools (agents, workers, CI), not people.
pub const EXECUTOR_POOLS: [&str; 6] = ["agent", "junior", "worker", "frontier", "default", "ci"];

/// How many edges carry an `artifact_ref`. `plan.lint` reports it as
/// `edge_ref_coverage` instead of one info finding per edge, so a plan
/// that is clean today stays free of findings (see `docs/lint.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeRefCoverage {
    /// Edges counted (neither end a milestone nor a release node).
    pub edges: usize,
    pub with_artifact_ref: usize,
}

/// Whether an env flag value turns a switch on (`1`, `true`, `yes`, `on`).
pub fn flag_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn env_flag(name: &str) -> bool {
    flag_on(std::env::var(name).ok().as_deref())
}

fn env_number<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// Effective strictness: the option or `CPM_STRICT_LINT=1`.
pub(crate) fn strict(opts: &LintOptions) -> bool {
    opts.strict || env_flag(STRICT_LINT_ENV)
}

fn strict_edges(opts: &LintOptions) -> bool {
    strict(opts) || env_flag(STRICT_EDGES_ENV)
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

fn with_path(mut f: LintFinding, path: &Path) -> LintFinding {
    f.path = Some(path_text(path));
    f
}

fn edge_ids(dependent: &Deliverable, p: &Prerequisite) -> Vec<String> {
    vec![dependent.id.clone(), p.id().to_string()]
}

// ── text helpers ────────────────────────────────────────────────────────────

fn meta_str<'a>(d: &'a Deliverable, key: &str) -> Option<&'a str> {
    d.metadata.get(key).and_then(serde_json::Value::as_str)
}

/// String or string-array metadata values of `keys`, joined by spaces.
fn meta_text(d: &Deliverable, keys: &[&str]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for key in keys {
        match d.metadata.get(*key) {
            Some(serde_json::Value::String(s)) => parts.push(s),
            Some(serde_json::Value::Array(items)) => {
                parts.extend(items.iter().filter_map(serde_json::Value::as_str));
            }
            _ => {}
        }
    }
    parts.join(" ")
}

/// Lowercase, whitespace collapsed, punctuation kept.
fn lower_norm(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Lowercase words (alphanumerics only), space separated, padded with one
/// space at each end so `contains(" word ")` matches whole words.
fn words(text: &str) -> String {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    format!(
        " {} ",
        spaced.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

fn has_word(text: &str, word: &str) -> bool {
    words(text).contains(&format!(" {word} "))
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn kind_is(d: &Deliverable, kind: &str) -> bool {
    meta_str(d, "kind") == Some(kind)
}

fn is_manual(d: &Deliverable) -> bool {
    kind_is(d, "manual")
}

fn is_work(d: &Deliverable) -> bool {
    !waves::is_gate(d) && !d.is_milestone() && !is_manual(d)
}

fn is_release_node(d: &Deliverable) -> bool {
    d.metadata.get("release").is_some()
}

fn is_contract(d: &Deliverable) -> bool {
    d.metadata
        .get("contract")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// Owner pools: [`EXECUTOR_POOLS`] plus every `metadata.modes[].pool`.
fn executor_pools(graph: &PlanGraph) -> HashSet<String> {
    let mut pools: HashSet<String> = EXECUTOR_POOLS.iter().map(|s| (*s).to_string()).collect();
    for d in &graph.deliverables {
        if let Some(modes) = d
            .metadata
            .get("modes")
            .and_then(serde_json::Value::as_array)
        {
            pools.extend(
                modes
                    .iter()
                    .filter_map(|m| m.get("pool").and_then(serde_json::Value::as_str))
                    .map(str::to_string),
            );
        }
    }
    pools
}

fn executor_owned(d: &Deliverable, pools: &HashSet<String>) -> bool {
    meta_str(d, "owner").is_some_and(|o| pools.contains(o))
}

// ── #155 consumes normalisation and resource patterns (used by lint.rs) ────

/// `consumes` with the consumer id, a `(consumed by …)` note and a `-> X`
/// suffix removed, whitespace collapsed: the key `REPEATED_CONSUMES`
/// (reported as `LOW_INFORMATION_CONSUMES`) groups edges by.
pub fn repeat_key(consumes: &str, consumer_id: &str) -> String {
    let mut text = consumes.to_string();
    if let Some(at) = text.find("->") {
        text.truncate(at);
    }
    loop {
        let lowered = text.to_lowercase();
        let Some(open) = lowered.find("(consumed by") else {
            break;
        };
        let close = lowered[open..]
            .find(')')
            .map_or(text.len(), |c| open + c + 1);
        text.replace_range(open..close, " ");
    }
    let is_id_char = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '.';
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = (!consumer_id.is_empty())
        .then(|| rest.find(consumer_id))
        .flatten()
    {
        let before = rest[..at].chars().next_back();
        let after = rest[at + consumer_id.len()..].chars().next();
        out.push_str(&rest[..at]);
        if before.is_some_and(is_id_char) || after.is_some_and(is_id_char) {
            out.push_str(consumer_id);
        } else {
            out.push(' ');
        }
        rest = &rest[at + consumer_id.len()..];
    }
    out.push_str(rest);
    let trimmed = out.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';'));
    trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Words that never name a tool before `lane` ("the lane", "from lane A").
const LANE_STOPWORDS: [&str; 21] = [
    "a", "an", "the", "this", "that", "each", "every", "per", "from", "of", "in", "on", "by", "to",
    "for", "its", "their", "our", "my", "your", "another",
];

/// Pattern-based resource wording (#155): `one <noun>( run)? at a time`,
/// `writer at a time`, `<word> lane` and `slot`, on space-separated
/// lowercase words.
pub fn names_resource_pattern(spaced_words: &str) -> bool {
    let t: Vec<&str> = spaced_words.split_whitespace().collect();
    let at_a_time = |i: usize| t.get(i..i + 3) == Some(&["at", "a", "time"][..]);
    t.iter().enumerate().any(|(i, &w)| match w {
        "one" => at_a_time(i + 2) || (t.get(i + 2) == Some(&"run") && at_a_time(i + 3)),
        "writer" | "writers" => at_a_time(i + 1),
        "lane" => i > 0 && !LANE_STOPWORDS.contains(&t[i - 1]),
        "slot" | "slots" => true,
        _ => false,
    })
}

// ── glob ────────────────────────────────────────────────────────────────────

/// Glob match of a `/`-separated path: `**` any run of characters, `*` any
/// run without `/`, `?` one character other than `/`. `**/` also matches no
/// directory.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = text.chars().collect();
    let mut memo: HashMap<(usize, usize), bool> = HashMap::new();
    glob_at(&p, &s, 0, 0, &mut memo)
}

fn glob_at(
    p: &[char],
    s: &[char],
    i: usize,
    j: usize,
    memo: &mut HashMap<(usize, usize), bool>,
) -> bool {
    if let Some(&hit) = memo.get(&(i, j)) {
        return hit;
    }
    let result = if i == p.len() {
        j == s.len()
    } else if p[i] == '*' && p.get(i + 1) == Some(&'*') {
        let next = i + 2;
        let skip_slash = p.get(next) == Some(&'/') && glob_at(p, s, next + 1, j, memo);
        skip_slash || (j..=s.len()).any(|k| glob_at(p, s, next, k, memo))
    } else if p[i] == '*' {
        let mut k = j;
        loop {
            if glob_at(p, s, i + 1, k, memo) {
                break true;
            }
            if k == s.len() || s[k] == '/' {
                break false;
            }
            k += 1;
        }
    } else if j < s.len() && (p[i] == s[j] || (p[i] == '?' && s[j] != '/')) {
        glob_at(p, s, i + 1, j + 1, memo)
    } else {
        false
    };
    memo.insert((i, j), result);
    result
}

fn clean_rel(path: &str) -> &str {
    path.trim_start_matches("./")
}

/// Whether a referenced path and an owned-file claim name the same files.
fn path_covers(owned: &str, reference: &str) -> bool {
    let (o, r) = (clean_rel(owned), clean_rel(reference));
    glob_match(o, r)
        || glob_match(r, o)
        || (o.ends_with('/') && r.starts_with(o))
        || (r.ends_with('/') && o.starts_with(r))
}

fn has_glob(path: &str) -> bool {
    path.contains(['*', '?'])
}

// ── per-deliverable and per-edge rules (any graph) ─────────────────────────

/// Rules that look at one deliverable, one edge or one path at a time.
pub(crate) fn local_findings(graph: &PlanGraph, opts: &LintOptions) -> Vec<LintFinding> {
    let strict = strict(opts);
    let pools = executor_pools(graph);
    let by_id: HashMap<&str, &Deliverable> = {
        let mut m = HashMap::new();
        for d in &graph.deliverables {
            m.entry(d.id.as_str()).or_insert(d);
        }
        m
    };
    let mut out = Vec::new();
    out.extend(fix_cycle_findings(graph, &by_id));
    out.extend(edge_findings(graph, &by_id, opts));
    out.extend(file_claim_findings(graph, &pools, opts.root, strict));
    out.extend(shared_file_findings(graph, &by_id));
    out.extend(manual_findings(graph, &pools));
    out.extend(contract_review_findings(graph, &by_id, strict));
    out
}

/// Env override of the `CONTRACT_UNREVIEWED` consumer threshold.
pub const CONTRACT_REVIEW_CONSUMERS_ENV: &str = "CPM_CONTRACT_REVIEW_CONSUMERS";
/// A contract with at least this many interface consumers needs a review.
pub const DEFAULT_CONTRACT_REVIEW_CONSUMERS: usize = 3;

/// Whether `d` is a review deliverable (#164): its id or `metadata.kind`
/// contains `review` (case-insensitive), or `metadata.review` is `true`.
pub fn is_review(d: &Deliverable) -> bool {
    d.id.to_lowercase().contains("review")
        || meta_str(d, "kind").is_some_and(|k| k.to_lowercase().contains("review"))
        || d.metadata
            .get("review")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
}

/// Whether `d`'s `metadata.acceptance` (string or array) mentions a review
/// (`review`, `reviewed`, `reviews`).
fn has_review_acceptance(d: &Deliverable) -> bool {
    let text = meta_text(d, &["acceptance"]);
    ["review", "reviewed", "reviews"]
        .iter()
        .any(|w| has_word(&text, w))
}

/// Ids of the deliverables with an `interface` edge to `contract`.
fn interface_consumers<'a>(graph: &'a PlanGraph, contract: &str) -> Vec<&'a Deliverable> {
    graph
        .deliverables
        .iter()
        .filter(|d| {
            d.prerequisites.iter().any(|p| {
                p.id() == contract && p.kind() == Some(crate::plan::PrerequisiteKind::Interface)
            })
        })
        .collect()
}

/// `CONTRACT_UNREVIEWED` (#164): a contract with
/// [`DEFAULT_CONTRACT_REVIEW_CONSUMERS`] or more interface consumers needs a
/// review deliverable among its direct prerequisites ([`is_review`]) or
/// review acceptance criteria.
fn contract_review_findings(
    graph: &PlanGraph,
    by_id: &HashMap<&str, &Deliverable>,
    strict: bool,
) -> Vec<LintFinding> {
    let min = env_number(
        CONTRACT_REVIEW_CONSUMERS_ENV,
        DEFAULT_CONTRACT_REVIEW_CONSUMERS,
    );
    let mut out = Vec::new();
    for c in graph.deliverables.iter().filter(|d| is_contract(d)) {
        let consumers = interface_consumers(graph, &c.id).len();
        if consumers < min {
            continue;
        }
        let reviewed = has_review_acceptance(c)
            || prerequisite_ids(c).any(|p| by_id.get(p).is_some_and(|x| is_review(x)));
        if reviewed {
            continue;
        }
        out.push(finding(
            "CONTRACT_UNREVIEWED",
            if strict {
                Severity::Error
            } else {
                Severity::Warning
            },
            format!(
                "contract '{}' has {consumers} interface consumers but no review: add a \
                 frontier-owned review deliverable (id or metadata.kind containing \
                 \"review\", or metadata.review = true) as its prerequisite, or review \
                 acceptance criteria, before lanes fan out on it",
                c.id
            ),
            vec![c.id.clone()],
        ));
    }
    out
}

/// One contract's blast radius: how many deliverables a change reopens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlastRadius {
    pub id: String,
    /// Transitive dependents of the contract (afferent coupling).
    pub reopened: usize,
}

/// Contract coupling summary (#164) for `plan.lint` and `plan.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractSummary {
    /// Every `metadata.contract: true` deliverable, largest radius first.
    pub blast_radius: Vec<BlastRadius>,
    /// Contracts with no `interface` consumer.
    pub dead_seams: usize,
    /// Contracts with a tagged seam (`metadata.seam_side`) missing a side.
    pub one_sided: usize,
}

/// The contract summary, or `None` for a plan without contracts.
pub fn contract_summary(graph: &PlanGraph) -> Option<ContractSummary> {
    let contracts: Vec<&Deliverable> = graph
        .deliverables
        .iter()
        .filter(|d| is_contract(d))
        .collect();
    if contracts.is_empty() {
        return None;
    }
    let reach = reachability(graph);
    let mut summary = ContractSummary {
        blast_radius: Vec::new(),
        dead_seams: 0,
        one_sided: 0,
    };
    for c in contracts {
        summary.blast_radius.push(BlastRadius {
            id: c.id.clone(),
            reopened: reach.get(&c.id).map_or(0, |r| r.len()),
        });
        let consumers = interface_consumers(graph, &c.id);
        if consumers.is_empty() {
            summary.dead_seams += 1;
            continue;
        }
        let mut sides: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
        for d in &consumers {
            let key = meta_str(d, "seam").unwrap_or(&c.id);
            match side_of(d) {
                Some(Side::Producer) => sides.entry(key).or_default().0 = true,
                Some(Side::Consumer) => sides.entry(key).or_default().1 = true,
                None => {}
            }
        }
        if sides.values().any(|(p, q)| !(*p && *q)) {
            summary.one_sided += 1;
        }
    }
    summary
        .blast_radius
        .sort_by(|a, b| b.reopened.cmp(&a.reopened).then_with(|| a.id.cmp(&b.id)));
    Some(summary)
}

/// `FIX_CYCLE_INVALID` (#145): `metadata.fix_cycle_of` must name a gate
/// that is a direct prerequisite.
fn fix_cycle_findings(graph: &PlanGraph, by_id: &HashMap<&str, &Deliverable>) -> Vec<LintFinding> {
    let mut out = Vec::new();
    for d in &graph.deliverables {
        let Some(value) = d.metadata.get(waves::FIX_CYCLE_KEY) else {
            continue;
        };
        let named = value.as_str();
        let valid = named.is_some_and(|g| {
            prerequisite_ids(d).any(|p| p == g) && by_id.get(g).is_some_and(|x| waves::is_gate(x))
        });
        if !valid {
            out.push(finding(
                "FIX_CYCLE_INVALID",
                Severity::Warning,
                format!(
                    "'{}' declares metadata.{} = {value}, which is not a gate it directly \
                     depends on; name the gate whose failure list it fixes and add that edge",
                    d.id,
                    waves::FIX_CYCLE_KEY
                ),
                vec![d.id.clone()],
            ));
        }
    }
    out
}

const BRANCH_BASE_PHRASES: [&str; 5] = [
    "merged into the integration branch",
    "dev holds",
    "wave base",
    "cut after",
    "builds on the integrated chain",
];

const ID_ALLOCATION_PHRASES: [&str; 3] = ["next free id", "sequential id", "pinned count"];

fn matched_phrase(text: &str, phrases: &[&'static str]) -> Option<&'static str> {
    let lowered = lower_norm(text);
    phrases.iter().find(|p| lowered.contains(*p)).copied()
}

/// Longest run of characters of `artifact` that `consumes` contains is at
/// least [`COPIED_ARTIFACT_CHARS`] long (case and whitespace normalised).
fn copies_artifact(consumes: &str, artifact: &str) -> bool {
    let c = lower_norm(consumes);
    let a: Vec<char> = lower_norm(artifact).chars().collect();
    if a.len() < COPIED_ARTIFACT_CHARS || c.chars().count() < COPIED_ARTIFACT_CHARS {
        return false;
    }
    (0..=a.len() - COPIED_ARTIFACT_CHARS).any(|i| {
        let window: String = a[i..i + COPIED_ARTIFACT_CHARS].iter().collect();
        c.contains(&window)
    })
}

/// An edge counted by `EDGE_NO_ARTIFACT_REF` and [`EdgeRefCoverage`].
fn ref_counted(dependent: &Deliverable, producer: Option<&&Deliverable>) -> bool {
    !dependent.is_milestone()
        && !is_release_node(dependent)
        && producer.is_none_or(|p| !p.is_milestone() && !is_release_node(p))
}

/// Edge coverage of `artifact_ref` for `plan.lint`'s summary.
pub fn edge_ref_coverage(graph: &PlanGraph) -> EdgeRefCoverage {
    let by_id: HashMap<&str, &Deliverable> = graph
        .deliverables
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect();
    let mut coverage = EdgeRefCoverage {
        edges: 0,
        with_artifact_ref: 0,
    };
    for d in &graph.deliverables {
        for p in &d.prerequisites {
            if ref_counted(d, by_id.get(p.id())) {
                coverage.edges += 1;
                coverage.with_artifact_ref += usize::from(p.artifact_ref().is_some());
            }
        }
    }
    coverage
}

fn edge_findings(
    graph: &PlanGraph,
    by_id: &HashMap<&str, &Deliverable>,
    opts: &LintOptions,
) -> Vec<LintFinding> {
    let strict_edges = strict_edges(opts);
    let mut out = Vec::new();
    for d in graph.deliverables.iter().filter(|d| !is_release_node(d)) {
        for p in &d.prerequisites {
            let producer = by_id.get(p.id());
            if producer.is_some_and(|x| is_release_node(x)) {
                continue;
            }
            if p.relation() == Relation::Sf {
                out.push(finding(
                    "SF_EDGE",
                    Severity::Warning,
                    format!(
                        "'{}' <- '{}' is start-to-finish (the dependent may not finish before \
                         the prerequisite starts), which is rare; confirm it, or use fs, ss or ff",
                        d.id,
                        p.id()
                    ),
                    edge_ids(d, p),
                ));
            }
            if let (Some(r), Some(producer)) = (p.artifact_ref(), producer) {
                let problems = unresolved_parts(d, producer, r, opts.root, by_id);
                if !problems.is_empty() {
                    out.push(finding(
                        "EDGE_ARTIFACT_UNRESOLVED",
                        Severity::Warning,
                        format!(
                            "'{}' <- '{}' artifact_ref does not resolve: {}",
                            d.id,
                            p.id(),
                            problems.join("; ")
                        ),
                        edge_ids(d, p),
                    ));
                }
            }
            if strict_edges && p.artifact_ref().is_none() && ref_counted(d, producer) {
                out.push(finding(
                    "EDGE_NO_ARTIFACT_REF",
                    Severity::Warning,
                    format!(
                        "'{}' <- '{}' has no artifact_ref; add {{path, symbol}} naming what it \
                         reads from the producer, or {{decision}} for a decision it follows",
                        d.id,
                        p.id()
                    ),
                    edge_ids(d, p),
                ));
            }
            if let Some(consumes) = p.consumes() {
                if let Some(artifact) = producer.and_then(|x| meta_str(x, "artifact"))
                    && copies_artifact(consumes, artifact)
                {
                    out.push(finding(
                        "COPIED_PRODUCER_ARTIFACT",
                        Severity::Warning,
                        format!(
                            "'{}' <- '{}' consumes a copy of the producer's metadata.artifact; \
                             name the specific file, symbol or field this edge reads",
                            d.id,
                            p.id()
                        ),
                        edge_ids(d, p),
                    ));
                }
                if let Some(phrase) = matched_phrase(consumes, &BRANCH_BASE_PHRASES) {
                    out.push(finding(
                        "BRANCH_BASE_EDGE",
                        Severity::Warning,
                        format!(
                            "'{}' <- '{}' consumes a branch base ('{phrase}'), not an artifact; \
                             build both against the frozen contract and fan in as one union",
                            d.id,
                            p.id()
                        ),
                        edge_ids(d, p),
                    ));
                }
                if let Some(phrase) = matched_phrase(consumes, &ID_ALLOCATION_PHRASES) {
                    out.push(finding(
                        "ID_ALLOCATION_EDGE",
                        Severity::Warning,
                        format!(
                            "'{}' <- '{}' orders lanes to allocate ids ('{phrase}'); allocate an \
                             id range per lane in the contract deliverable instead",
                            d.id,
                            p.id()
                        ),
                        edge_ids(d, p),
                    ));
                }
            }
        }
        if let Some(artifact) = meta_str(d, "artifact")
            && let Some(phrase) = matched_phrase(artifact, &ID_ALLOCATION_PHRASES)
        {
            out.push(finding(
                "ID_ALLOCATION_EDGE",
                Severity::Warning,
                format!(
                    "'{}' allocates ids in sequence ('{phrase}'); allocate an id range per lane \
                     in the contract deliverable instead",
                    d.id
                ),
                vec![d.id.clone()],
            ));
        }
    }
    out
}

/// Why an `artifact_ref` does not resolve; empty when it does.
fn unresolved_parts(
    dependent: &Deliverable,
    producer: &Deliverable,
    r: &crate::plan::ArtifactRef,
    root: Option<&Path>,
    by_id: &HashMap<&str, &Deliverable>,
) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(path) = &r.path
        && !producer
            .owned_files
            .iter()
            .any(|f| path_covers(&path_text(f.path()), path))
    {
        problems.push(format!(
            "path '{path}' matches none of '{}' owned_files",
            producer.id
        ));
    }
    if let Some(symbol) = &r.symbol
        && !symbol_found(producer, symbol, root)
    {
        let searched = if root.is_some() {
            "contract/artifact text or owned files"
        } else {
            "contract/artifact text (no project root to search its files)"
        };
        problems.push(format!(
            "symbol '{symbol}' not found in '{}' {searched}",
            producer.id
        ));
    }
    if let Some(decision) = &r.decision {
        let is_prereq = prerequisite_ids(dependent).any(|p| p == decision);
        let manual = by_id.get(decision.as_str()).is_some_and(|x| is_manual(x));
        if !is_prereq || !manual {
            problems.push(format!(
                "decision '{decision}' is not a manual prerequisite of '{}'",
                dependent.id
            ));
        }
    }
    problems
}

fn symbol_found(producer: &Deliverable, symbol: &str, root: Option<&Path>) -> bool {
    let keys: Vec<String> = producer
        .metadata
        .as_object()
        .map(|m| {
            m.keys()
                .filter(|k| k.starts_with("contract") || *k == "artifact")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    if meta_text(producer, &key_refs).contains(symbol) {
        return true;
    }
    let Some(root) = root else {
        return false;
    };
    producer.owned_files.iter().any(|f| {
        let rel = path_text(f.path());
        if has_glob(&rel) || f.path().is_absolute() {
            return false;
        }
        let file = root.join(f.path());
        std::fs::symlink_metadata(&file)
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_SYMBOL_FILE_BYTES)
            && std::fs::read(&file)
                .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(symbol))
    })
}

/// `WORK_WITHOUT_FILES`, `OWNED_FILE_UNROOTED`, `OWNED_FILE_TEMPLATE` and
/// `OVERBROAD_CLAIM` (#156).
fn file_claim_findings(
    graph: &PlanGraph,
    pools: &HashSet<String>,
    root: Option<&Path>,
    strict: bool,
) -> Vec<LintFinding> {
    let limit = env_number(OVERBROAD_FILES_ENV, DEFAULT_OVERBROAD_FILES);
    let mut out = Vec::new();
    for d in &graph.deliverables {
        let exempt = !is_work(d) || d.metadata.get("child_plan").is_some() || is_release_node(d);
        if !exempt && d.owned_files.is_empty() {
            let executor = executor_owned(d, pools);
            let severity = if strict && executor {
                Severity::Error
            } else {
                Severity::Warning
            };
            out.push(finding(
                "WORK_WITHOUT_FILES",
                severity,
                format!(
                    "'{}' is work but claims no owned_files, so no file check or lease \
                     conflict can see it; list the files it writes",
                    d.id
                ),
                vec![d.id.clone()],
            ));
        }
        for f in &d.owned_files {
            let text = path_text(f.path());
            let template = text
                .find('<')
                .is_some_and(|open| text[open..].contains('>'));
            if template {
                out.push(with_path(
                    finding(
                        "OWNED_FILE_TEMPLATE",
                        Severity::Warning,
                        format!(
                            "'{}' claims '{text}', a template placeholder; claim the real path",
                            d.id
                        ),
                        vec![d.id.clone()],
                    ),
                    f.path(),
                ));
            }
            if let Some(root) = root
                && !template
                && unrooted(f.path(), root)
            {
                out.push(with_path(
                    finding(
                        "OWNED_FILE_UNROOTED",
                        Severity::Warning,
                        format!(
                            "'{}' claims '{text}', whose first segment is not an entry of the \
                             project root; claim the path from the root",
                            d.id
                        ),
                        vec![d.id.clone()],
                    ),
                    f.path(),
                ));
            }
            if f.mode() == FileMode::Exclusive
                && let Some(reason) = overbroad(f, root, limit)
            {
                out.push(with_path(
                    finding(
                        "OVERBROAD_CLAIM",
                        Severity::Warning,
                        format!(
                            "'{}' claims '{text}' exclusively, {reason}; claim the files it \
                             writes, or an append/region claim for a shared file",
                            d.id
                        ),
                        vec![d.id.clone()],
                    ),
                    f.path(),
                ));
            }
        }
    }
    out
}

fn unrooted(path: &Path, root: &Path) -> bool {
    if path.is_absolute() {
        return !path.starts_with(root);
    }
    let first = path.components().find(|c| !matches!(c, Component::CurDir));
    match first {
        Some(Component::Normal(seg)) => {
            let seg = seg.to_string_lossy();
            has_glob(&seg) || std::fs::symlink_metadata(root.join(seg.as_ref())).is_err()
        }
        _ => true,
    }
}

/// Why an exclusive claim is overbroad, if it is.
fn overbroad(f: &OwnedFile, root: Option<&Path>, limit: usize) -> Option<String> {
    let text = path_text(f.path());
    let dir = if let Some(stripped) = text.strip_suffix("/**") {
        Some(stripped.to_string())
    } else if text.ends_with('/') {
        Some(text.trim_end_matches('/').to_string())
    } else if let Some(root) = root
        && !f.path().is_absolute()
        && root.join(f.path()).is_dir()
    {
        Some(text.clone())
    } else {
        None
    };
    let dir = dir?;
    let depth = Path::new(&dir)
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if depth <= OVERBROAD_MAX_DEPTH {
        return Some(format!(
            "a directory {depth} level(s) deep (at most {OVERBROAD_MAX_DEPTH} is a whole tier)"
        ));
    }
    let root = root?;
    if Path::new(&dir).is_absolute() || has_glob(&dir) {
        return None;
    }
    let count = count_files(&root.join(&dir), limit + 1);
    (count > limit).then(|| format!("a directory covering more than {limit} existing files"))
}

/// Regular files under `dir`, counting at most `cap`. Symlinks are skipped.
fn count_files(dir: &Path, cap: usize) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                count += 1;
                if count >= cap {
                    return count;
                }
            }
        }
    }
    count
}

/// `FILE_HANDOVER_EDGE` and `MIXED_CLAIM_MODES` (#157).
fn shared_file_findings(
    graph: &PlanGraph,
    by_id: &HashMap<&str, &Deliverable>,
) -> Vec<LintFinding> {
    let mut out = Vec::new();
    for d in graph.deliverables.iter().filter(|d| !is_release_node(d)) {
        for p in &d.prerequisites {
            let Some(producer) = by_id.get(p.id()) else {
                continue;
            };
            if producer.id == d.id || is_release_node(producer) {
                continue;
            }
            let r = p.artifact_ref();
            if r.is_some_and(|r| r.symbol.is_some()) {
                continue;
            }
            for mine in &d.owned_files {
                let shared = producer
                    .owned_files
                    .iter()
                    .any(|f| f.path() == mine.path() && !f.co_claimable(mine));
                if !shared {
                    continue;
                }
                let path = path_text(mine.path());
                let named = r
                    .and_then(|r| r.path.as_deref())
                    .is_some_and(|rp| path_covers(&path, rp));
                if named {
                    continue;
                }
                out.push(with_path(
                    finding(
                        "FILE_HANDOVER_EDGE",
                        Severity::Warning,
                        format!(
                            "'{}' <- '{}' hands over '{path}', which both claim, without naming \
                             a symbol from it; give both `mode: \"append\"` (or a `region` \
                             claim) and drop the edge unless it reads the producer's code",
                            d.id,
                            p.id()
                        ),
                        edge_ids(d, p),
                    ),
                    mine.path(),
                ));
            }
        }
    }

    let mut modes: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    for d in &graph.deliverables {
        for f in &d.owned_files {
            let entry = modes.entry(path_text(f.path())).or_default();
            match f.mode() {
                FileMode::Exclusive => entry.0.insert(d.id.clone()),
                FileMode::Append => entry.1.insert(d.id.clone()),
            };
        }
    }
    for (path, (exclusive, append)) in modes {
        let distinct = exclusive.iter().any(|x| append.iter().any(|y| x != y));
        if !exclusive.is_empty() && !append.is_empty() && distinct {
            let ids: Vec<String> = exclusive.union(&append).cloned().collect();
            out.push(with_path(
                finding(
                    "MIXED_CLAIM_MODES",
                    Severity::Warning,
                    format!(
                        "'{path}' is claimed exclusively by {} and append-only by {}; make every \
                         claim on a shared file append (or a region claim)",
                        quoted(&exclusive),
                        quoted(&append)
                    ),
                    ids,
                ),
                Path::new(&path),
            ));
        }
    }
    out
}

fn quoted(ids: &BTreeSet<String>) -> String {
    ids.iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

const MERGE_WORDS: [&str; 9] = [
    "merge",
    "merged",
    "merges",
    "merging",
    "promote",
    "promoted",
    "promotes",
    "promotion",
    "promoting",
];

const AUTO_MERGE_PHRASES: [&str; 7] = [
    "auto-merge",
    "auto merge",
    "automerge",
    "merge when green",
    "merge-when-green",
    "pre-authorised",
    "pre-authorized",
];

fn is_decision(d: &Deliverable) -> bool {
    is_manual(d)
        && !is_release_node(d)
        && (d.id.to_lowercase().contains("decision")
            || meta_str(d, "artifact").is_some_and(|a| a.to_lowercase().contains("decision")))
}

/// `MERGE_MODELLED_AS_MANUAL`, `MANUAL_OWNED_BY_EXECUTOR` and
/// `DUPLICATE_DECISION` (#158).
fn manual_findings(graph: &PlanGraph, pools: &HashSet<String>) -> Vec<LintFinding> {
    let mut out = Vec::new();
    let decisions: Vec<&Deliverable> = graph
        .deliverables
        .iter()
        .filter(|d| is_decision(d))
        .collect();
    let authorizing: Vec<&str> = decisions
        .iter()
        .filter(|d| {
            let text = lower_norm(&meta_text(d, &["artifact", "description", "acceptance"]));
            AUTO_MERGE_PHRASES.iter().any(|p| text.contains(p))
        })
        .map(|d| d.id.as_str())
        .collect();
    for d in graph
        .deliverables
        .iter()
        .filter(|d| is_manual(d) && !is_release_node(d))
    {
        if executor_owned(d, pools) {
            out.push(finding(
                "MANUAL_OWNED_BY_EXECUTOR",
                Severity::Warning,
                format!(
                    "'{}' is metadata.kind = \"manual\" but owned by executor pool '{}'; make it \
                     work or a gate if an executor does it, or give it a human owner",
                    d.id,
                    meta_str(d, "owner").unwrap_or_default()
                ),
                vec![d.id.clone()],
            ));
        }
        if is_decision(d) {
            continue;
        }
        let text = format!("{} {}", d.id, meta_str(d, "artifact").unwrap_or_default());
        let merge_like = MERGE_WORDS.iter().any(|w| has_word(&text, w));
        let authorized_by = meta_str(d, "authorized_by");
        if merge_like && (authorized_by.is_some() || !authorizing.is_empty()) {
            let mut ids = vec![d.id.clone()];
            ids.extend(authorizing.iter().map(|s| (*s).to_string()));
            let source = authorized_by.map_or_else(
                || format!("decision(s) {}", authorizing.join(", ")),
                |a| format!("metadata.authorized_by '{a}'"),
            );
            out.push(finding(
                "MERGE_MODELLED_AS_MANUAL",
                Severity::Warning,
                format!(
                    "'{}' is a manual merge/promotion step, but {source} already authorises \
                     it; make it metadata.kind = \"gate\" with evidence_scope \"merge\", owner \
                     \"ci\" and an edge from the decision",
                    d.id
                ),
                ids,
            ));
        }
    }
    let word_sets: Vec<HashSet<String>> = decisions
        .iter()
        .map(|d| {
            words(meta_str(d, "artifact").unwrap_or_default())
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
        .collect();
    for i in 0..decisions.len() {
        for j in i + 1..decisions.len() {
            let (a, b) = (&word_sets[i], &word_sets[j]);
            let union = a.union(b).count();
            if union == 0 {
                continue;
            }
            let jaccard = a.intersection(b).count() as f32 / union as f32;
            if jaccard >= DUPLICATE_DECISION_JACCARD {
                out.push(finding(
                    "DUPLICATE_DECISION",
                    Severity::Warning,
                    format!(
                        "decisions '{}' and '{}' overlap ({:.0}% of their artifact words); \
                         keep one and point the other's dependents at it",
                        decisions[i].id,
                        decisions[j].id,
                        jaccard * 100.0
                    ),
                    vec![decisions[i].id.clone(), decisions[j].id.clone()],
                ));
            }
        }
    }
    out
}

// ── graph rules (well-formed DAG only) ──────────────────────────────────────

/// Index-based view of a well-formed graph.
struct Dag<'a> {
    graph: &'a PlanGraph,
    index: HashMap<&'a str, usize>,
    reach: HashMap<String, HashSet<String>>,
}

impl<'a> Dag<'a> {
    fn new(graph: &'a PlanGraph) -> Self {
        Self {
            graph,
            index: graph
                .deliverables
                .iter()
                .enumerate()
                .map(|(i, d)| (d.id.as_str(), i))
                .collect(),
            reach: reachability(graph),
        }
    }

    fn get(&self, id: &str) -> Option<&'a Deliverable> {
        self.index.get(id).map(|&i| &self.graph.deliverables[i])
    }

    /// Whether `to` is downstream of `from`.
    fn reaches(&self, from: &str, to: &str) -> bool {
        self.reach.get(from).is_some_and(|r| r.contains(to))
    }

    /// Candidates of gates whose evidence scope is `gate`.
    fn integration_candidates(&self) -> Vec<(&'a Deliverable, &'a Deliverable)> {
        self.graph
            .deliverables
            .iter()
            .filter(|g| waves::is_gate(g))
            .filter(|g| {
                scope_requirement(g)
                    .ok()
                    .and_then(|r| r.required)
                    .is_some_and(|s| s == Scope::Gate)
            })
            .filter_map(|g| {
                let c = meta_str(g, CANDIDATE_KEY)?;
                prerequisite_ids(g)
                    .any(|p| p == c)
                    .then(|| self.get(c))
                    .flatten()
                    .map(|c| (g, c))
            })
            .collect()
    }
}

/// Rules that need reachability or a topological order.
pub(crate) fn graph_findings(graph: &PlanGraph, opts: &LintOptions) -> Vec<LintFinding> {
    let dag = Dag::new(graph);
    let mut out = caravan_findings(&dag);
    out.extend(seam_findings(&dag, strict(opts)));
    out
}

const CARAVAN_FIX: &str = "fan in as one order-free union plus one gate; give shared rows to the \
                           contract or append claims; for big batches integrate per module and \
                           then integrate module heads";

const CHAIN_PHRASES: [&str; 6] = [
    "merged into",
    "integrated chain",
    "builds on",
    "integration branch",
    "cut after",
    "wave base",
];

/// `FAN_IN_CARAVAN` points 1, 2 and 4 of #163.
fn caravan_findings(dag: &Dag) -> Vec<LintFinding> {
    let graph = dag.graph;
    let n = graph.deliverables.len();
    let mut out = Vec::new();

    // 1. Chained integration: work -> work edges worded as a branch base.
    let mut chain_preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut has_chain_succ = vec![false; n];
    for (i, d) in graph.deliverables.iter().enumerate() {
        if !is_work(d) {
            continue;
        }
        for p in &d.prerequisites {
            let Some(&pi) = dag.index.get(p.id()) else {
                continue;
            };
            let producer = &graph.deliverables[pi];
            let worded = p
                .consumes()
                .is_some_and(|c| matched_phrase(c, &CHAIN_PHRASES).is_some())
                || meta_str(producer, "artifact")
                    .is_some_and(|a| matched_phrase(a, &CHAIN_PHRASES).is_some());
            if is_work(producer) && worded && !chain_preds[i].contains(&pi) {
                chain_preds[i].push(pi);
                has_chain_succ[pi] = true;
            }
        }
    }
    // Longest chain ending at each node, memoised (the graph is a DAG).
    let mut best: Vec<Option<(usize, Option<usize>)>> = vec![None; n];
    fn longest(
        i: usize,
        preds: &[Vec<usize>],
        best: &mut Vec<Option<(usize, Option<usize>)>>,
    ) -> usize {
        if let Some((len, _)) = best[i] {
            return len;
        }
        let mut result = (1, None);
        for &p in &preds[i] {
            let len = longest(p, preds, best) + 1;
            if len > result.0 {
                result = (len, Some(p));
            }
        }
        best[i] = Some(result);
        result.0
    }
    for end in 0..n {
        if has_chain_succ[end] || chain_preds[end].is_empty() {
            continue;
        }
        if longest(end, &chain_preds, &mut best) < CARAVAN_MIN_CHAIN {
            continue;
        }
        let mut chain = vec![end];
        let mut at = end;
        while let Some((_, Some(prev))) = best[at] {
            chain.push(prev);
            at = prev;
        }
        chain.reverse();
        let ids: Vec<String> = chain
            .iter()
            .map(|&i| graph.deliverables[i].id.clone())
            .collect();
        out.push(finding(
            "FAN_IN_CARAVAN",
            Severity::Warning,
            format!(
                "{} lanes merge one after another ({}), each building on the previous one's \
                 branch; {CARAVAN_FIX}",
                ids.len(),
                ids.join(" -> ")
            ),
            ids,
        ));
    }

    // 2. Lane-proportional integration.
    let estimator = EffortEstimator::new();
    let base = env_number(CARAVAN_BASE_HOURS_ENV, DEFAULT_CARAVAN_BASE_HOURS);
    let per_lane = env_number(CARAVAN_LANE_HOURS_ENV, DEFAULT_CARAVAN_LANE_HOURS);
    let mut seen: HashSet<&str> = HashSet::new();
    for (_, candidate) in dag.integration_candidates() {
        if !seen.insert(candidate.id.as_str()) {
            continue;
        }
        let lanes: BTreeSet<&str> = prerequisite_ids(candidate)
            .filter(|p| dag.get(p).is_some_and(is_work))
            .collect();
        if lanes.len() <= CARAVAN_MAX_LANES {
            continue;
        }
        let threshold = base + per_lane * lanes.len() as f32;
        let hours = scheduled_length(candidate, &estimator);
        let scales = candidate.metadata.get("per_lane_hours").is_some() || hours > threshold;
        if scales {
            let mut ids = vec![candidate.id.clone()];
            ids.extend(lanes.iter().map(|s| (*s).to_string()));
            out.push(finding(
                "FAN_IN_CARAVAN",
                Severity::Warning,
                format!(
                    "integration candidate '{}' takes {} lanes and its effort grows with them \
                     ({hours:.1}h, threshold {threshold:.1}h); {CARAVAN_FIX}, and add a \
                     merge-cleanliness dry run (git merge-tree) to each lane's metadata.verify",
                    candidate.id,
                    lanes.len()
                ),
                ids,
            ));
        }
    }

    // 4. Building on a moving branch.
    let candidates: BTreeSet<&str> = dag
        .integration_candidates()
        .iter()
        .map(|(_, c)| c.id.as_str())
        .collect();
    for w in graph.deliverables.iter().filter(|w| is_work(w)) {
        let contracts: Vec<&str> = w
            .prerequisites
            .iter()
            .filter(|p| p.kind() == Some(crate::plan::PrerequisiteKind::Interface))
            .map(Prerequisite::id)
            .filter(|c| dag.get(c).is_some_and(is_contract))
            .collect();
        for integration in prerequisite_ids(w).filter(|p| candidates.contains(p)) {
            let sibling = contracts.iter().find_map(|c| {
                graph.deliverables.iter().find(|s| {
                    s.id != w.id
                        && s.prerequisites.iter().any(|p| {
                            p.id() == *c
                                && p.kind() == Some(crate::plan::PrerequisiteKind::Interface)
                        })
                        && dag.reaches(&s.id, integration)
                })
            });
            if let Some(sibling) = sibling {
                out.push(finding(
                    "FAN_IN_CARAVAN",
                    Severity::Warning,
                    format!(
                        "'{}' builds on integration '{integration}' while its sibling lane '{}' \
                         is still upstream of it (a moving branch); {CARAVAN_FIX}",
                        w.id, sibling.id
                    ),
                    vec![w.id.clone(), integration.to_string(), sibling.id.clone()],
                ));
            }
        }
    }
    out
}

/// A seam side tag.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Producer,
    Consumer,
}

fn side_of(d: &Deliverable) -> Option<Side> {
    match meta_str(d, "seam_side") {
        Some("producer") => Some(Side::Producer),
        Some("consumer") => Some(Side::Consumer),
        _ => None,
    }
}

fn seam_checks(d: &Deliverable) -> Vec<&str> {
    match d.metadata.get("seam_check") {
        Some(serde_json::Value::String(s)) => vec![s.as_str()],
        Some(serde_json::Value::Array(items)) => {
            items.iter().filter_map(serde_json::Value::as_str).collect()
        }
        _ => Vec::new(),
    }
}

/// `CONTRACT_SEAM_UNPAIRED`, `CONTRACT_SEAM_UNCHECKED` and
/// `SEAM_SIDES_ORDERED` (#163). Seam tagging is opt-in: a contract none of
/// whose interface dependents carries `metadata.seam_side` is only reported
/// under strict.
fn seam_findings(dag: &Dag, strict: bool) -> Vec<LintFinding> {
    let graph = dag.graph;
    let mut out = Vec::new();
    let candidates: Vec<&str> = dag
        .integration_candidates()
        .iter()
        .map(|(_, c)| c.id.as_str())
        .collect();
    for contract in graph.deliverables.iter().filter(|d| is_contract(d)) {
        let dependents: Vec<&Deliverable> = graph
            .deliverables
            .iter()
            .filter(|d| {
                d.prerequisites.iter().any(|p| {
                    p.id() == contract.id
                        && p.kind() == Some(crate::plan::PrerequisiteKind::Interface)
                })
            })
            .collect();
        if dependents.is_empty() {
            continue;
        }
        let tagged = dependents.iter().any(|d| side_of(d).is_some());
        if !tagged && !strict {
            continue;
        }
        // seam key -> (producers, consumers)
        let mut seams: BTreeMap<String, (Vec<&Deliverable>, Vec<&Deliverable>)> = BTreeMap::new();
        let mut untagged: Vec<String> = Vec::new();
        for d in &dependents {
            let key = meta_str(d, "seam").unwrap_or(&contract.id).to_string();
            match side_of(d) {
                Some(Side::Producer) => seams.entry(key).or_default().0.push(d),
                Some(Side::Consumer) => seams.entry(key).or_default().1.push(d),
                None => untagged.push(d.id.clone()),
            }
        }
        let one_sided: Vec<&String> = seams
            .iter()
            .filter(|(_, (p, c))| p.is_empty() || c.is_empty())
            .map(|(k, _)| k)
            .collect();
        if !untagged.is_empty() || !one_sided.is_empty() {
            let mut problems = Vec::new();
            if !untagged.is_empty() {
                problems.push(format!(
                    "interface dependent(s) {} carry no metadata.seam_side",
                    untagged
                        .iter()
                        .map(|id| format!("'{id}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            for key in &one_sided {
                problems.push(format!("seam '{key}' has only one side"));
            }
            let mut ids = vec![contract.id.clone()];
            ids.extend(untagged.iter().cloned());
            out.push(finding(
                "CONTRACT_SEAM_UNPAIRED",
                Severity::Warning,
                format!(
                    "contract '{}': {}; tag each interface dependent metadata.seam_side \
                     \"producer\" or \"consumer\" (keyed by metadata.seam) so both sides of \
                     every seam build against it",
                    contract.id,
                    problems.join("; ")
                ),
                ids,
            ));
        }
        for (key, (producers, consumers)) in &seams {
            if producers.is_empty() || consumers.is_empty() {
                continue;
            }
            let declared = graph
                .deliverables
                .iter()
                .any(|d| seam_checks(d).iter().any(|k| k == key));
            let checked = declared
                || graph.deliverables.iter().any(|x| {
                    !waves::is_gate(x)
                        && !candidates.contains(&x.id.as_str())
                        && !candidates.iter().any(|c| dag.reaches(c, &x.id))
                        && producers.iter().any(|p| dag.reaches(&p.id, &x.id))
                        && consumers.iter().any(|c| dag.reaches(&c.id, &x.id))
                });
            if !checked {
                let severity = if strict {
                    Severity::Warning
                } else {
                    Severity::Info
                };
                out.push(finding(
                    "CONTRACT_SEAM_UNCHECKED",
                    severity,
                    format!(
                        "seam '{key}' of contract '{}' is first checked in the full regression; \
                         add a small seam-check deliverable after both sides that runs the \
                         contract test (metadata.seam_check = \"{key}\")",
                        contract.id
                    ),
                    vec![contract.id.clone()],
                ));
            }
            for p in producers {
                for c in consumers {
                    if dag.reaches(&p.id, &c.id) || dag.reaches(&c.id, &p.id) {
                        out.push(finding(
                            "SEAM_SIDES_ORDERED",
                            Severity::Info,
                            format!(
                                "seam '{key}': producer '{}' and consumer '{}' are ordered; \
                                 both can build against the frozen contract in parallel",
                                p.id, c.id
                            ),
                            vec![p.id.clone(), c.id.clone()],
                        ));
                    }
                }
            }
        }
    }
    out
}

// ── plan.schedule ───────────────────────────────────────────────────────────

fn is_merge_step(d: &Deliverable) -> bool {
    let scoped_merge = meta_str(d, "evidence_scope") == Some("merge")
        || meta_str(d, "gate_class") == Some("merge");
    let text = format!("{} {}", d.id, meta_str(d, "artifact").unwrap_or_default());
    scoped_merge
        || ["merge", "merged", "merges", "integrate", "integration"]
            .iter()
            .any(|w| has_word(&text, w))
}

/// `FAN_IN_CARAVAN` point 3 of #163: the levelled driving chain runs
/// through [`CARAVAN_MIN_CHAIN`] or more consecutive merge deliverables on
/// one pool of capacity 1 (a serial integrator). A capacity effect, so it is
/// reported by `plan.schedule`, not `plan.lint`.
pub fn caravan_schedule_findings(graph: &PlanGraph, sched: &ResourceSchedule) -> Vec<LintFinding> {
    let by_id: HashMap<&str, &Deliverable> = graph
        .deliverables
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect();
    let resource_of: HashMap<&str, &str> = sched
        .rows
        .iter()
        .map(|r| (r.id.as_str(), r.resource.as_str()))
        .collect();
    let single: HashSet<&str> = sched
        .load
        .iter()
        .filter(|l| l.capacity == 1)
        .map(|l| l.resource.as_str())
        .collect();
    let mut out = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    let mut run_pool: Option<&str> = None;
    let flush = |run: &mut Vec<&str>, pool: Option<&str>, out: &mut Vec<LintFinding>| {
        if run.len() >= CARAVAN_MIN_CHAIN
            && let Some(pool) = pool
        {
            out.push(finding(
                "FAN_IN_CARAVAN",
                Severity::Warning,
                format!(
                    "the levelled driving chain runs {} merge deliverables one after another on \
                     '{pool}' (capacity 1): {}; {CARAVAN_FIX}",
                    run.len(),
                    run.join(" -> ")
                ),
                run.iter().map(|s| (*s).to_string()).collect(),
            ));
        }
        run.clear();
    };
    for link in &sched.driving_chain {
        let pool = resource_of.get(link.id.as_str()).copied();
        let serial = pool.is_some_and(|p| single.contains(p))
            && by_id
                .get(link.id.as_str())
                .is_some_and(|d| is_merge_step(d));
        let continues = serial
            && pool == run_pool
            && !run.is_empty()
            && matches!(link.waited_on, WaitKind::Resource | WaitKind::Dependency);
        if !continues {
            flush(&mut run, run_pool, &mut out);
            run_pool = None;
        }
        if serial {
            run.push(link.id.as_str());
            run_pool = pool;
        }
    }
    flush(&mut run, run_pool, &mut out);
    out
}
