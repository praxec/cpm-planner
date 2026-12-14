//! The plan-modelling lint rules of December 2026 (`src/lint_rules.rs`):
//! #145, #155, #156, #157, #158, #160 and #163, plus their `plan.lint` and
//! `plan.schedule` surface.

use std::sync::Arc;

use cpm_planner::lint::{LintOptions, LintReport, Severity, lint, lint_with};
use cpm_planner::lint_rules::{
    BlastRadius, caravan_schedule_findings, contract_summary, edge_ref_coverage, flag_on,
    glob_match, repeat_key,
};
use cpm_planner::plan::PlanGraph;
use cpm_planner::project::ProjectRoot;
use cpm_planner::resource_schedule::{ScheduleRequest, resource_schedule};
use cpm_planner::{BasicCpmPlanner, PlanServer, TOOL_STATUS, TOOL_SUBMIT};
use rmcp::model::{CallToolRequestParams, JsonObject};
use serde_json::{Value, json};

// ── fixtures ────────────────────────────────────────────────────────────────

fn graph(v: Value) -> PlanGraph {
    serde_json::from_value(json!({ "deliverables": v })).expect("fixture graph")
}

/// A work deliverable claiming `<id>.rs`, with `extra` merged in (keys
/// `metadata`, `owned_files`, ... replace the defaults; metadata merges).
fn d(id: &str, prereqs: Value, extra: Value) -> Value {
    let mut v = json!({
        "id": id,
        "owned_files": [format!("src/{id}.rs")],
        "prerequisites": prereqs,
        "estimated_effort_hours": 1.0,
        "metadata": { "artifact": format!("{id} output") },
    });
    if let Value::Object(m) = extra {
        for (k, val) in m {
            if k == "metadata"
                && let Value::Object(meta) = val
            {
                for (mk, mv) in meta {
                    v["metadata"][mk] = mv;
                }
            } else {
                v[k] = val;
            }
        }
    }
    v
}

fn e(id: &str, consumes: &str) -> Value {
    json!({ "id": id, "consumes": consumes })
}

fn codes_of(r: &LintReport, code: &str) -> Vec<Vec<String>> {
    r.findings
        .iter()
        .filter(|f| f.code == code)
        .map(|f| f.ids.clone())
        .collect()
}

fn has(r: &LintReport, code: &str) -> bool {
    r.findings.iter().any(|f| f.code == code)
}

fn severity(r: &LintReport, code: &str) -> Option<Severity> {
    r.findings
        .iter()
        .find(|f| f.code == code)
        .map(|f| f.severity)
}

fn strict() -> LintOptions<'static> {
    LintOptions {
        root: None,
        strict: true,
    }
}

fn example(path: &str) -> PlanGraph {
    let text = std::fs::read_to_string(path).expect("readable example");
    serde_json::from_str(&text).expect("example parses")
}

// ── #145 fix-cycle waves ───────────────────────────────────────────────────

/// Wave 1: three lanes and gate g1; wave 2: one fix `f` and gate g2.
fn fix_cycle_plan(fix_meta: Value) -> PlanGraph {
    let gate = |id: &str, prereqs: Value| {
        d(
            id,
            prereqs,
            json!({
                "owned_files": [],
                "duration_hours": 1.0,
                "metadata": { "kind": "gate", "evidence_scope": "gate", "boundary_reason": "the next fixes need this run's failure list" }
            }),
        )
    };
    graph(json!([
        d("a", json!([]), json!({})),
        d("b", json!([]), json!({})),
        d("c", json!([]), json!({})),
        gate(
            "g1",
            json!([e("a", "a.rs"), e("b", "b.rs"), e("c", "c.rs")])
        ),
        d(
            "f",
            json!([e("g1", "failure list of g1")]),
            json!({ "metadata": fix_meta })
        ),
        gate("g2", json!([e("f", "f.rs")])),
        d(
            "m",
            json!([e("g2", "green run")]),
            json!({ "owned_files": [], "milestone": true })
        ),
    ]))
}

#[test]
fn a_small_wave_without_a_fix_cycle_is_still_wave_too_small() {
    let mut g = fix_cycle_plan(json!({}));
    for d in &mut g.deliverables {
        if let Some(m) = d.metadata.as_object_mut() {
            m.remove("boundary_reason");
        }
    }
    assert!(has(&lint(&g), "WAVE_TOO_SMALL"));
}

#[test]
fn a_fix_cycle_wave_is_exempt_from_wave_too_small() {
    let g = fix_cycle_plan(json!({ "fix_cycle_of": "g1" }));
    assert!(!has(&lint(&g), "WAVE_TOO_SMALL"));
}

#[test]
fn a_fix_cycle_deliverable_is_exempt_from_work_waits_on_gate() {
    let g = fix_cycle_plan(json!({ "fix_cycle_of": "g1" }));
    assert!(!has(&lint(&g), "WORK_WAITS_ON_GATE"));
}

#[test]
fn a_boundary_reason_fix_cycle_exempts_the_wait_on_the_gate() {
    let g = fix_cycle_plan(json!({ "boundary_reason": "fix cycle 1" }));
    assert!(!has(&lint(&g), "WORK_WAITS_ON_GATE"));
}

#[test]
fn fix_cycle_of_naming_no_gate_prerequisite_is_fix_cycle_invalid() {
    let g = fix_cycle_plan(json!({ "fix_cycle_of": "a" }));
    assert_eq!(codes_of(&lint(&g), "FIX_CYCLE_INVALID"), vec![vec!["f"]]);
}

// ── #160 relationship types ────────────────────────────────────────────────

#[test]
fn a_start_to_finish_edge_is_sf_edge() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d(
            "b",
            json!([{ "id": "a", "consumes": "a.rs", "type": "sf" }]),
            json!({})
        ),
    ]));
    assert_eq!(codes_of(&lint(&g), "SF_EDGE"), vec![vec!["b", "a"]]);
}

#[test]
fn an_ss_edge_without_consumes_is_no_rationale() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d("b", json!([{ "id": "a", "type": "ss" }]), json!({})),
    ]));
    assert!(has(&lint(&g), "NO_RATIONALE"));
}

#[test]
fn an_ff_edge_with_a_resource_constraint_is_reported() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d(
            "b",
            json!([{ "id": "a", "consumes": "one writer at a time", "type": "ff" }]),
            json!({})
        ),
    ]));
    assert!(has(&lint(&g), "RESOURCE_CONSTRAINT_EDGE"));
}

// ── #155 artifact_ref and consumes quality ─────────────────────────────────

fn ref_edge(artifact_ref: Value) -> PlanGraph {
    graph(json!([
        d(
            "a",
            json!([]),
            json!({
                "owned_files": ["src/api/**"],
                "metadata": { "contract": true, "contract_text": "fn create_order(Order)" }
            })
        ),
        d(
            "dec",
            json!([]),
            json!({ "owned_files": [], "metadata": { "kind": "manual", "owner": "owner" } })
        ),
        d(
            "b",
            json!([
                { "id": "a", "consumes": "create_order", "artifact_ref": artifact_ref },
                e("dec", "masking choice")
            ]),
            json!({})
        ),
    ]))
}

#[test]
fn an_artifact_ref_path_inside_a_producer_glob_resolves() {
    let g = ref_edge(json!({ "path": "src/api/orders.rs" }));
    assert!(!has(&lint(&g), "EDGE_ARTIFACT_UNRESOLVED"));
}

#[test]
fn an_artifact_ref_path_outside_the_producer_claims_is_unresolved() {
    let g = ref_edge(json!({ "path": "src/web/orders.ts" }));
    assert_eq!(
        codes_of(&lint(&g), "EDGE_ARTIFACT_UNRESOLVED"),
        vec![vec!["b", "a"]]
    );
}

#[test]
fn an_artifact_ref_symbol_in_the_contract_text_resolves() {
    let g = ref_edge(json!({ "symbol": "create_order" }));
    assert!(!has(&lint(&g), "EDGE_ARTIFACT_UNRESOLVED"));
}

#[test]
fn an_artifact_ref_symbol_missing_without_a_root_is_unresolved() {
    let g = ref_edge(json!({ "symbol": "cancel_order" }));
    assert!(has(&lint(&g), "EDGE_ARTIFACT_UNRESOLVED"));
}

#[test]
fn an_artifact_ref_symbol_found_in_an_owned_file_under_the_root_resolves() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    std::fs::write(dir.path().join("src/a.rs"), "pub fn cancel_order() {}").expect("write");
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d(
            "b",
            json!([{ "id": "a", "consumes": "cancel_order", "artifact_ref": { "symbol": "cancel_order" } }]),
            json!({})
        ),
    ]));
    let opts = LintOptions {
        root: Some(dir.path()),
        strict: false,
    };
    assert!(!has(&lint_with(&g, &opts), "EDGE_ARTIFACT_UNRESOLVED"));
}

#[test]
fn an_artifact_ref_decision_naming_a_manual_prerequisite_resolves() {
    let g = ref_edge(json!({ "decision": "dec" }));
    assert!(!has(&lint(&g), "EDGE_ARTIFACT_UNRESOLVED"));
}

#[test]
fn an_artifact_ref_decision_naming_work_is_unresolved() {
    let g = ref_edge(json!({ "decision": "a" }));
    assert!(has(&lint(&g), "EDGE_ARTIFACT_UNRESOLVED"));
}

#[test]
fn an_edge_without_artifact_ref_raises_no_finding_by_default() {
    let g = ref_edge(json!({ "symbol": "create_order" }));
    assert!(!has(&lint(&g), "EDGE_NO_ARTIFACT_REF"));
}

#[test]
fn an_edge_without_artifact_ref_is_a_warning_under_strict() {
    let g = ref_edge(json!({ "symbol": "create_order" }));
    assert_eq!(
        codes_of(&lint_with(&g, &strict()), "EDGE_NO_ARTIFACT_REF"),
        vec![vec!["b", "dec"]]
    );
}

#[test]
fn edge_ref_coverage_counts_edges_with_an_artifact_ref() {
    let g = ref_edge(json!({ "symbol": "create_order" }));
    let c = edge_ref_coverage(&g);
    assert_eq!((c.edges, c.with_artifact_ref), (2, 1));
}

#[test]
fn consumes_copying_the_producer_artifact_is_copied_producer_artifact() {
    let artifact = "orders service with create, cancel and refund handlers plus their tests";
    let g = graph(json!([
        d(
            "a",
            json!([]),
            json!({ "metadata": { "artifact": artifact } })
        ),
        d(
            "b",
            json!([e("a", &format!("builds on a: {artifact}"))]),
            json!({})
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "COPIED_PRODUCER_ARTIFACT"),
        vec![vec!["b", "a"]]
    );
}

#[test]
fn consumes_naming_a_branch_base_is_branch_base_edge() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d(
            "b",
            json!([e("a", "W-GEN merged into the integration branch")]),
            json!({})
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "BRANCH_BASE_EDGE"),
        vec![vec!["b", "a"]]
    );
}

#[test]
fn repeat_key_drops_the_consumer_id_and_suffixes() {
    assert_eq!(
        repeat_key(
            "S4-E2 builds on S2-E: handlers (consumed by fix-4750) -> S4",
            "S4-E2"
        ),
        "builds on S2-E: handlers"
    );
}

#[test]
fn repeat_key_keeps_the_consumer_id_inside_a_longer_token() {
    assert_eq!(repeat_key("schema-a fields", "a"), "schema-a fields");
}

#[test]
fn consumes_repeated_once_consumer_ids_are_removed_is_low_information() {
    let g = graph(json!([
        d("p", json!([]), json!({})),
        d("x", json!([e("p", "x builds on p: handlers")]), json!({})),
        d("y", json!([e("p", "y builds on p: handlers")]), json!({})),
        d(
            "z",
            json!([e("p", "z builds on p: handlers (consumed by z)")]),
            json!({})
        ),
    ]));
    let r = lint(&g);
    assert!(
        r.findings
            .iter()
            .any(|f| f.code == "LOW_INFORMATION_CONSUMES"
                && f.message.contains("repeated on 3 dependency edges"))
    );
}

#[test]
fn one_codegen_run_at_a_time_is_a_resource_constraint() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d("b", json!([e("a", "one codegen run at a time")]), json!({})),
    ]));
    assert!(has(&lint(&g), "RESOURCE_CONSTRAINT_EDGE"));
}

#[test]
fn a_tool_lane_is_a_resource_constraint() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d("b", json!([e("a", "the codegen lane")]), json!({})),
    ]));
    assert!(has(&lint(&g), "RESOURCE_CONSTRAINT_EDGE"));
}

#[test]
fn lane_after_an_article_is_not_a_resource_constraint() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d("b", json!([e("a", "handlers.rs from lane A")]), json!({})),
    ]));
    assert!(!has(&lint(&g), "RESOURCE_CONSTRAINT_EDGE"));
}

#[test]
fn a_slot_is_a_resource_constraint() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d("b", json!([e("a", "the integrator slot")]), json!({})),
    ]));
    assert!(has(&lint(&g), "RESOURCE_CONSTRAINT_EDGE"));
}

#[test]
fn glob_double_star_matches_nested_paths() {
    assert!(glob_match("src/**/*.rs", "src/a/b/c.rs"));
}

#[test]
fn glob_single_star_stops_at_a_slash() {
    assert!(!glob_match("src/*.rs", "src/a/b.rs"));
}

// ── #156 rooted, bounded owned_files ───────────────────────────────────────

#[test]
fn work_without_files_is_a_warning() {
    let g = graph(json!([d("a", json!([]), json!({ "owned_files": [] }))]));
    assert_eq!(
        severity(&lint(&g), "WORK_WITHOUT_FILES"),
        Some(Severity::Warning)
    );
}

#[test]
fn executor_owned_work_without_files_is_an_error_under_strict() {
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": [], "metadata": { "owner": "junior" } })
    )]));
    assert_eq!(
        severity(&lint_with(&g, &strict()), "WORK_WITHOUT_FILES"),
        Some(Severity::Error)
    );
}

#[test]
fn a_mode_pool_counts_as_an_executor_pool() {
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": [], "metadata": { "owner": "gpu", "modes": [{ "pool": "gpu", "cost": 1.0 }] } })
    )]));
    assert_eq!(
        severity(&lint_with(&g, &strict()), "WORK_WITHOUT_FILES"),
        Some(Severity::Error)
    );
}

#[test]
fn a_child_plan_node_needs_no_files() {
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": [], "metadata": { "child_plan": "orders" } })
    )]));
    assert!(!has(&lint(&g), "WORK_WITHOUT_FILES"));
}

#[test]
fn a_template_claim_is_owned_file_template() {
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": ["Sections/Slice<N>/view.tsx"] })
    )]));
    assert!(has(&lint(&g), "OWNED_FILE_TEMPLATE"));
}

#[test]
fn a_claim_whose_first_segment_is_missing_from_the_root_is_unrooted() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": ["hooks/useA.ts"] })
    )]));
    let opts = LintOptions {
        root: Some(dir.path()),
        strict: false,
    };
    assert!(has(&lint_with(&g, &opts), "OWNED_FILE_UNROOTED"));
}

#[test]
fn a_rooted_claim_is_not_unrooted() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    let g = graph(json!([d("a", json!([]), json!({}))]));
    let opts = LintOptions {
        root: Some(dir.path()),
        strict: false,
    };
    assert!(!has(&lint_with(&g, &opts), "OWNED_FILE_UNROOTED"));
}

#[test]
fn an_exclusive_shallow_directory_claim_is_overbroad() {
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": ["PresentationTier/Api.Autopilot/Controllers/"] })
    )]));
    assert!(has(&lint(&g), "OVERBROAD_CLAIM"));
}

#[test]
fn an_append_directory_claim_is_not_overbroad() {
    let g = graph(json!([d(
        "a",
        json!([]),
        json!({ "owned_files": [{ "path": "src/**", "mode": "append" }] })
    )]));
    assert!(!has(&lint(&g), "OVERBROAD_CLAIM"));
}

#[test]
fn a_deep_directory_covering_many_files_is_overbroad_with_a_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let deep = dir.path().join("a/b/c/d");
    std::fs::create_dir_all(&deep).expect("mkdir");
    for i in 0..51 {
        std::fs::write(deep.join(format!("f{i}.rs")), "").expect("write");
    }
    let g = graph(json!([d(
        "x",
        json!([]),
        json!({ "owned_files": ["a/b/c/d/"] })
    )]));
    let opts = LintOptions {
        root: Some(dir.path()),
        strict: false,
    };
    assert!(has(&lint_with(&g, &opts), "OVERBROAD_CLAIM"));
}

// ── #157 shared files ──────────────────────────────────────────────────────

#[test]
fn an_edge_handing_over_a_shared_file_is_file_handover_edge() {
    let g = graph(json!([
        d(
            "a",
            json!([]),
            json!({ "owned_files": ["src/registry.rs"] })
        ),
        d(
            "b",
            json!([e("a", "files a leaves")]),
            json!({ "owned_files": ["src/registry.rs"] })
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "FILE_HANDOVER_EDGE"),
        vec![vec!["b", "a"]]
    );
}

#[test]
fn an_edge_naming_a_symbol_of_the_shared_file_is_not_a_handover() {
    let g = graph(json!([
        d(
            "a",
            json!([]),
            json!({ "owned_files": ["src/registry.rs"] })
        ),
        d(
            "b",
            json!([{ "id": "a", "consumes": "Registry::add", "artifact_ref": { "symbol": "Registry::add" } }]),
            json!({ "owned_files": ["src/registry.rs"] })
        ),
    ]));
    assert!(!has(&lint(&g), "FILE_HANDOVER_EDGE"));
}

#[test]
fn exclusive_and_append_claims_on_one_path_are_mixed_claim_modes() {
    let g = graph(json!([
        d("a", json!([]), json!({ "owned_files": ["src/audit.rs"] })),
        d(
            "b",
            json!([e("a", "a.rs")]),
            json!({ "owned_files": [{ "path": "src/audit.rs", "mode": "append" }] })
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "MIXED_CLAIM_MODES"),
        vec![vec!["a", "b"]]
    );
}

#[test]
fn next_free_ids_in_consumes_is_id_allocation_edge() {
    let g = graph(json!([
        d("a", json!([]), json!({})),
        d(
            "b",
            json!([e("a", "next free ids after a's rows")]),
            json!({})
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "ID_ALLOCATION_EDGE"),
        vec![vec!["b", "a"]]
    );
}

// ── #158 manual items ──────────────────────────────────────────────────────

fn manual(id: &str, artifact: &str, owner: &str) -> Value {
    d(
        id,
        json!([]),
        json!({ "owned_files": [], "metadata": { "kind": "manual", "owner": owner, "artifact": artifact } }),
    )
}

#[test]
fn a_manual_merge_under_an_auto_merge_decision_is_merge_modelled_as_manual() {
    let g = graph(json!([
        manual(
            "owner-decisions",
            "decision: auto-merge the batch PR when green",
            "owner"
        ),
        manual("pr-merged", "batch PR merged", "owner"),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "MERGE_MODELLED_AS_MANUAL"),
        vec![vec!["pr-merged", "owner-decisions"]]
    );
}

#[test]
fn a_manual_merge_without_a_standing_approval_is_not_reported() {
    let g = graph(json!([manual("pr-merged", "batch PR merged", "owner")]));
    assert!(!has(&lint(&g), "MERGE_MODELLED_AS_MANUAL"));
}

#[test]
fn a_manual_item_owned_by_an_agent_is_manual_owned_by_executor() {
    let g = graph(json!([manual(
        "delete-evidence",
        "chunk evidence deleted",
        "agent"
    )]));
    assert_eq!(
        codes_of(&lint(&g), "MANUAL_OWNED_BY_EXECUTOR"),
        vec![vec!["delete-evidence"]]
    );
}

#[test]
fn two_overlapping_decisions_are_duplicate_decision() {
    let g = graph(json!([
        manual(
            "decisions-start",
            "decision: auto-merge batch PR and promote dev to staging",
            "owner"
        ),
        manual(
            "decisions-w1",
            "decision: auto-merge batch PR and promote dev to staging w1",
            "owner"
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "DUPLICATE_DECISION"),
        vec![vec!["decisions-start", "decisions-w1"]]
    );
}

// ── #163 fan-in caravan and contract seams ─────────────────────────────────

#[test]
fn three_lanes_merging_one_after_another_are_a_fan_in_caravan() {
    let g = graph(json!([
        d("l1", json!([]), json!({})),
        d(
            "l2",
            json!([e("l1", "l1 merged into integrate/x")]),
            json!({})
        ),
        d(
            "l3",
            json!([e("l2", "l2 merged into integrate/x")]),
            json!({})
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "FAN_IN_CARAVAN"),
        vec![vec!["l1", "l2", "l3"]]
    );
}

fn lane_integration(candidate_extra: Value) -> PlanGraph {
    let lanes: Vec<Value> = (1..=5)
        .map(|i| d(&format!("l{i}"), json!([]), json!({})))
        .collect();
    let mut all = lanes;
    let edges: Vec<Value> = (1..=5)
        .map(|i| e(&format!("l{i}"), &format!("l{i}.rs")))
        .collect();
    all.push(d("cand", json!(edges), candidate_extra));
    all.push(d(
        "gate",
        json!([e("cand", "integrated tree")]),
        json!({
            "owned_files": [],
            "metadata": { "kind": "gate", "evidence_scope": "gate", "candidate": "cand" }
        }),
    ));
    graph(json!(all))
}

#[test]
fn a_candidate_whose_effort_grows_per_lane_is_a_fan_in_caravan() {
    let g = lane_integration(json!({ "metadata": { "per_lane_hours": 1.5 } }));
    assert!(has(&lint(&g), "FAN_IN_CARAVAN"));
}

#[test]
fn a_constant_size_candidate_is_not_a_fan_in_caravan() {
    let g = lane_integration(json!({}));
    assert!(!has(&lint(&g), "FAN_IN_CARAVAN"));
}

#[test]
fn a_lane_building_on_an_integration_its_sibling_feeds_is_a_fan_in_caravan() {
    let g = graph(json!([
        d("c", json!([]), json!({ "metadata": { "contract": true } })),
        d(
            "s",
            json!([{ "id": "c", "consumes": "api", "kind": "interface" }]),
            json!({})
        ),
        d("cand", json!([e("s", "s.rs")]), json!({})),
        d(
            "gate",
            json!([e("cand", "tree")]),
            json!({ "owned_files": [], "metadata": { "kind": "gate", "evidence_scope": "gate", "candidate": "cand" } })
        ),
        d(
            "w",
            json!([{ "id": "c", "consumes": "api", "kind": "interface" }, e("cand", "integrated s")]),
            json!({})
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "FAN_IN_CARAVAN"),
        vec![vec!["w", "cand", "s"]]
    );
}

#[test]
fn caravan_schedule_findings_report_a_serial_integrator() {
    let g = graph(json!([
        d(
            "merge-1",
            json!([]),
            json!({ "metadata": { "owner": "integrator" } })
        ),
        d(
            "merge-2",
            json!([e("merge-1", "m1.rs")]),
            json!({ "metadata": { "owner": "integrator" } })
        ),
        d(
            "merge-3",
            json!([e("merge-2", "m2.rs")]),
            json!({ "metadata": { "owner": "integrator" } })
        ),
    ]));
    let req = ScheduleRequest {
        capacities: [("integrator".to_string(), 1)].into_iter().collect(),
        resource_key: "owner".to_string(),
        project_buffer_pct: 25.0,
    };
    let sched = resource_schedule(&g, &req).expect("schedule");
    let ids: Vec<Vec<String>> = caravan_schedule_findings(&g, &sched)
        .into_iter()
        .map(|f| f.ids)
        .collect();
    assert_eq!(ids, vec![vec!["merge-1", "merge-2", "merge-3"]]);
}

fn seam_plan(ui_meta: Value, check: bool) -> PlanGraph {
    let iface = json!({ "id": "contract", "consumes": "orders.yaml", "kind": "interface" });
    let mut v = vec![
        d(
            "contract",
            json!([]),
            json!({ "metadata": { "contract": true } }),
        ),
        d(
            "api",
            json!([iface.clone()]),
            json!({ "metadata": { "seam": "orders", "seam_side": "producer" } }),
        ),
        d("ui", json!([iface]), json!({ "metadata": ui_meta })),
    ];
    if check {
        v.push(d(
            "check",
            json!([e("api", "api.rs"), e("ui", "ui.rs")]),
            json!({}),
        ));
    }
    graph(json!(v))
}

#[test]
fn a_seam_with_an_untagged_side_is_contract_seam_unpaired() {
    let g = seam_plan(json!({}), true);
    assert_eq!(
        codes_of(&lint(&g), "CONTRACT_SEAM_UNPAIRED"),
        vec![vec!["contract", "ui"]]
    );
}

#[test]
fn an_untagged_contract_is_unpaired_only_under_strict() {
    let mut g = seam_plan(json!({}), true);
    for d in &mut g.deliverables {
        if let Some(m) = d.metadata.as_object_mut() {
            m.remove("seam_side");
        }
    }
    assert_eq!(
        (
            has(&lint(&g), "CONTRACT_SEAM_UNPAIRED"),
            has(&lint_with(&g, &strict()), "CONTRACT_SEAM_UNPAIRED")
        ),
        (false, true)
    );
}

#[test]
fn a_paired_seam_is_not_unpaired() {
    let g = seam_plan(json!({ "seam": "orders", "seam_side": "consumer" }), true);
    assert!(!has(&lint(&g), "CONTRACT_SEAM_UNPAIRED"));
}

#[test]
fn a_seam_nobody_checks_is_contract_seam_unchecked_info() {
    let g = seam_plan(json!({ "seam": "orders", "seam_side": "consumer" }), false);
    assert_eq!(
        severity(&lint(&g), "CONTRACT_SEAM_UNCHECKED"),
        Some(Severity::Info)
    );
}

#[test]
fn an_unchecked_seam_is_a_warning_under_strict() {
    let g = seam_plan(json!({ "seam": "orders", "seam_side": "consumer" }), false);
    assert_eq!(
        severity(&lint_with(&g, &strict()), "CONTRACT_SEAM_UNCHECKED"),
        Some(Severity::Warning)
    );
}

#[test]
fn a_deliverable_after_both_sides_checks_the_seam() {
    let g = seam_plan(json!({ "seam": "orders", "seam_side": "consumer" }), true);
    assert!(!has(&lint(&g), "CONTRACT_SEAM_UNCHECKED"));
}

#[test]
fn a_declared_seam_check_checks_the_seam() {
    let mut g = seam_plan(json!({ "seam": "orders", "seam_side": "consumer" }), false);
    let extra: cpm_planner::plan::Deliverable = serde_json::from_value(d(
        "contract-test",
        json!([]),
        json!({ "metadata": { "seam_check": ["orders"] } }),
    ))
    .expect("deliverable");
    g.deliverables.push(extra);
    assert!(!has(&lint(&g), "CONTRACT_SEAM_UNCHECKED"));
}

#[test]
fn ordered_seam_sides_are_seam_sides_ordered() {
    let iface = json!({ "id": "contract", "consumes": "orders.yaml", "kind": "interface" });
    let g = graph(json!([
        d(
            "contract",
            json!([]),
            json!({ "metadata": { "contract": true } })
        ),
        d(
            "api",
            json!([iface.clone()]),
            json!({ "metadata": { "seam": "orders", "seam_side": "producer" } })
        ),
        d(
            "ui",
            json!([iface, e("api", "api.rs")]),
            json!({ "metadata": { "seam": "orders", "seam_side": "consumer" } })
        ),
    ]));
    assert_eq!(
        codes_of(&lint(&g), "SEAM_SIDES_ORDERED"),
        vec![vec!["api", "ui"]]
    );
}

// ── options, env and examples ──────────────────────────────────────────────

#[test]
fn strict_env_flag_accepts_one() {
    assert!(flag_on(Some("1")));
}

#[test]
fn strict_env_flag_rejects_zero() {
    assert!(!flag_on(Some("0")));
}

#[test]
fn the_skill_examples_stay_free_of_findings_by_default() {
    let noisy: Vec<String> = [
        "skills/deliverable-cpm/examples/small-plan.json",
        "skills/deliverable-cpm/examples/milestone-plan.json",
        "skills/deliverable-cpm/examples/contracts-first-batch.json",
    ]
    .iter()
    .filter(|p| !lint(&example(p)).findings.is_empty())
    .map(|p| (*p).to_string())
    .collect();
    assert!(noisy.is_empty(), "{noisy:?}");
}

// ── server surface ─────────────────────────────────────────────────────────

fn call(name: &str, args: Value) -> CallToolRequestParams {
    let map: JsonObject = match args {
        Value::Object(m) => m,
        _ => panic!("object args"),
    };
    CallToolRequestParams::new(name.to_string()).with_arguments(map)
}

fn no_ref_graph() -> Value {
    json!({ "deliverables": [
        d("a", json!([]), json!({})),
        d("b", json!([e("a", "a.rs")]), json!({})),
    ]})
}

#[tokio::test]
async fn plan_lint_reports_edge_ref_coverage() {
    let server = PlanServer::new(Arc::new(BasicCpmPlanner::new()));
    let resp = server
        .dispatch_call(call("plan.lint", json!({ "graph": no_ref_graph() })))
        .await
        .expect("plan.lint");
    assert_eq!(
        resp["edge_ref_coverage"],
        json!({ "edges": 1, "with_artifact_ref": 0 })
    );
}

#[tokio::test]
async fn plan_lint_strict_raises_edge_no_artifact_ref() {
    let server = PlanServer::new(Arc::new(BasicCpmPlanner::new()));
    let resp = server
        .dispatch_call(call(
            "plan.lint",
            json!({ "graph": no_ref_graph(), "strict": true }),
        ))
        .await
        .expect("plan.lint");
    let found = resp["findings"]
        .as_array()
        .is_some_and(|f| f.iter().any(|x| x["code"] == "EDGE_NO_ARTIFACT_REF"));
    assert!(found);
}

#[tokio::test]
async fn plan_lint_checks_claims_against_the_project_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ProjectRoot::from_path(dir.path()).expect("root");
    let server = PlanServer::new(Arc::new(BasicCpmPlanner::new().with_project_root(root)));
    let resp = server
        .dispatch_call(call("plan.lint", json!({ "graph": no_ref_graph() })))
        .await
        .expect("plan.lint");
    let found = resp["findings"]
        .as_array()
        .is_some_and(|f| f.iter().any(|x| x["code"] == "OWNED_FILE_UNROOTED"));
    assert!(found);
}

#[tokio::test]
async fn plan_schedule_returns_caravan_findings() {
    let server = PlanServer::new(Arc::new(BasicCpmPlanner::new()));
    let g = json!({ "deliverables": [
        d("merge-1", json!([]), json!({ "metadata": { "owner": "integrator" } })),
        d("merge-2", json!([e("merge-1", "m1.rs")]), json!({ "metadata": { "owner": "integrator" } })),
        d("merge-3", json!([e("merge-2", "m2.rs")]), json!({ "metadata": { "owner": "integrator" } })),
    ]});
    let resp = server
        .dispatch_call(call(
            "plan.schedule",
            json!({ "graph": g, "capacities": { "integrator": 1 } }),
        ))
        .await
        .expect("plan.schedule");
    assert_eq!(resp["findings"][0]["code"], json!("FAN_IN_CARAVAN"));
}

// ── #164 contract review and blast radius ──────────────────────────────────

/// A contract (with `contract_prereqs`) and three interface consumers, the
/// third followed by `after`.
fn reviewed_contract(
    contract_prereqs: Value,
    contract_meta: Value,
    extra: Vec<Value>,
) -> PlanGraph {
    let iface = json!({ "id": "api", "consumes": "api.yaml", "kind": "interface" });
    let mut meta = json!({ "contract": true });
    if let (Some(m), Value::Object(more)) = (meta.as_object_mut(), contract_meta) {
        m.extend(more);
    }
    let mut v = vec![
        d("api", contract_prereqs, json!({ "metadata": meta })),
        d("core", json!([iface.clone()]), json!({})),
        d("frontend", json!([iface.clone()]), json!({})),
        d("mapping", json!([iface]), json!({})),
        d("after", json!([e("mapping", "mapping.rs")]), json!({})),
    ];
    v.extend(extra);
    graph(json!(v))
}

#[test]
fn a_contract_with_three_consumers_and_no_review_is_contract_unreviewed() {
    let g = reviewed_contract(json!([]), json!({}), vec![]);
    assert_eq!(
        codes_of(&lint(&g), "CONTRACT_UNREVIEWED"),
        vec![vec!["api"]]
    );
}

#[test]
fn an_unreviewed_contract_is_an_error_under_strict() {
    let g = reviewed_contract(json!([]), json!({}), vec![]);
    assert_eq!(
        severity(&lint_with(&g, &strict()), "CONTRACT_UNREVIEWED"),
        Some(Severity::Error)
    );
}

#[test]
fn a_review_prerequisite_satisfies_contract_unreviewed() {
    let review = d(
        "contract-review",
        json!([]),
        json!({ "owned_files": ["docs/reviews/api.md"], "metadata": { "owner": "frontier" } }),
    );
    let g = reviewed_contract(
        json!([e("contract-review", "review record")]),
        json!({}),
        vec![review],
    );
    assert!(!has(&lint(&g), "CONTRACT_UNREVIEWED"));
}

#[test]
fn review_acceptance_criteria_satisfy_contract_unreviewed() {
    let g = reviewed_contract(
        json!([]),
        json!({ "acceptance": ["contract reviewed against the change scenarios"] }),
        vec![],
    );
    assert!(!has(&lint(&g), "CONTRACT_UNREVIEWED"));
}

#[test]
fn a_contract_with_two_consumers_needs_no_review() {
    let mut g = reviewed_contract(json!([]), json!({}), vec![]);
    g.deliverables
        .retain(|d| d.id != "after" && d.id != "mapping");
    assert!(!has(&lint(&g), "CONTRACT_UNREVIEWED"));
}

#[test]
fn contract_summary_counts_transitive_dependents_as_blast_radius() {
    let g = reviewed_contract(json!([]), json!({}), vec![]);
    let radius = contract_summary(&g).map(|s| s.blast_radius);
    assert_eq!(
        radius,
        Some(vec![BlastRadius {
            id: "api".to_string(),
            reopened: 4
        }])
    );
}

#[test]
fn a_contract_without_consumers_is_a_dead_seam() {
    let g = graph(json!([d(
        "api",
        json!([]),
        json!({ "metadata": { "contract": true } })
    )]));
    assert_eq!(contract_summary(&g).map(|s| s.dead_seams), Some(1));
}

#[test]
fn a_tagged_seam_missing_a_side_is_one_sided() {
    let g = seam_plan(json!({}), true);
    assert_eq!(contract_summary(&g).map(|s| s.one_sided), Some(1));
}

#[test]
fn a_plan_without_contracts_has_no_contract_summary() {
    let g = graph(json!([d("a", json!([]), json!({}))]));
    assert_eq!(contract_summary(&g), None);
}

#[tokio::test]
async fn plan_lint_reports_contract_blast_radius() {
    let server = PlanServer::new(Arc::new(BasicCpmPlanner::new()));
    let g = serde_json::to_value(reviewed_contract(json!([]), json!({}), vec![])).expect("json");
    let resp = server
        .dispatch_call(call("plan.lint", json!({ "graph": g })))
        .await
        .expect("plan.lint");
    assert_eq!(
        resp["contracts"]["blast_radius"],
        json!([{ "id": "api", "reopened": 4 }])
    );
}

#[tokio::test]
async fn plan_status_reports_contract_blast_radius() {
    let server = PlanServer::new(Arc::new(BasicCpmPlanner::new()));
    let g = serde_json::to_value(reviewed_contract(json!([]), json!({}), vec![])).expect("json");
    let sub = server
        .dispatch_call(call(TOOL_SUBMIT, json!({ "graph": g })))
        .await
        .expect("plan.submit");
    let resp = server
        .dispatch_call(call(TOOL_STATUS, json!({ "plan_id": sub["plan_id"] })))
        .await
        .expect("plan.status");
    assert_eq!(
        resp["contracts"]["blast_radius"],
        json!([{ "id": "api", "reopened": 4 }])
    );
}
