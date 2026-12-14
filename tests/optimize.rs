//! Tests for the offline plan optimizer: deterministic, never mutates, and
//! rejects edits that lose acceptance, gates, contracts, ownership or
//! milestones.

use cpm_planner::edits::{GraphEdit, apply_edits};
use cpm_planner::lint::{LintFinding, Severity};
use cpm_planner::optimize::{
    OptimizeKind, OptimizeProposal, OptimizeReport, OptimizeRequest, RejectedCandidate,
    introduces_cycle, optimize, optimize_with_findings, validate_edits,
};
use cpm_planner::plan::{PlanGraph, PlannerError, Relation};
use cpm_planner::resource_schedule::ScheduleRequest;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn graph(v: Value) -> PlanGraph {
    serde_json::from_value(json!({ "deliverables": v })).expect("valid graph")
}

fn run(g: &PlanGraph) -> OptimizeReport {
    optimize(g, &OptimizeRequest::default()).expect("optimize")
}

fn proposal<'r>(report: &'r OptimizeReport, id: &str) -> Option<&'r OptimizeProposal> {
    report.proposals.iter().find(|p| p.id == id)
}

fn rejection<'r>(report: &'r OptimizeReport, id: &str) -> Option<&'r RejectedCandidate> {
    report.rejected.iter().find(|r| r.id == id)
}

fn reasons(report: &OptimizeReport, id: &str) -> String {
    rejection(report, id)
        .map(|r| r.reasons.join(" | "))
        .unwrap_or_default()
}

fn applied(g: &PlanGraph, p: &OptimizeProposal) -> PlanGraph {
    apply_edits(g, &p.edits).expect("proposal edits apply")
}

fn deliverable<'g>(g: &'g PlanGraph, id: &str) -> &'g cpm_planner::plan::Deliverable {
    g.deliverables
        .iter()
        .find(|d| d.id == id)
        .expect("deliverable present")
}

fn prereq_ids(g: &PlanGraph, id: &str) -> Vec<String> {
    deliverable(g, id)
        .prerequisites
        .iter()
        .map(|p| p.id().to_string())
        .collect()
}

fn rejected_edits(g: &PlanGraph, edits: Vec<GraphEdit>) -> String {
    match validate_edits(g, &OptimizeRequest::default(), &edits).expect("graph simulates") {
        Ok(p) => panic!("edits accepted: {p:?}"),
        Err(r) => r.reasons.join(" | "),
    }
}

// ------------------------------------------------------------ fixtures

/// `parse` and `parse-tests` share an owner and `src/parse.rs`.
fn merge_plan(second_owner: &str) -> PlanGraph {
    graph(json!([
        {"id": "parse", "owned_files": ["src/parse.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0,
         "metadata": {"owner": "alice", "artifact": "parser in src/parse.rs"}},
        {"id": "parse-tests", "owned_files": ["src/parse.rs", "tests/parse.rs"],
         "prerequisites": [{"id": "parse", "consumes": "parser entry point"}],
         "estimated_effort_hours": 1.0,
         "metadata": {"owner": second_owner, "artifact": "parser unit tests"}},
        {"id": "cli", "owned_files": ["src/cli.rs"],
         "prerequisites": [{"id": "parse-tests", "consumes": "tested parser module"}],
         "estimated_effort_hours": 2.0,
         "metadata": {"owner": "bob", "artifact": "cli in src/cli.rs"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "cli", "consumes": "shipped cli binary"}]}
    ]))
}

/// `report` waits on `ingest` only for worker availability.
fn false_dependency_plan() -> PlanGraph {
    graph(json!([
        {"id": "ingest", "owned_files": ["src/ingest.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0,
         "metadata": {"owner": "alice", "artifact": "ingest module"}},
        {"id": "report", "owned_files": ["src/report.rs"],
         "prerequisites": [{"id": "ingest", "consumes": "worker availability"}],
         "estimated_effort_hours": 3.0,
         "metadata": {"owner": "alice", "artifact": "report module"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "report", "consumes": "report module merged"}]}
    ]))
}

/// Three deliverables chained only by resource-constraint edges.
fn cohort_plan() -> PlanGraph {
    graph(json!([
        {"id": "a", "owned_files": ["src/a.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module a"}},
        {"id": "b", "owned_files": ["src/b.rs"],
         "prerequisites": [{"id": "a", "consumes": "same agent"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module b"}},
        {"id": "c", "owned_files": ["src/c.rs"],
         "prerequisites": [{"id": "b", "consumes": "one at a time"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module c"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "c", "consumes": "module c shipped"}]}
    ]))
}

fn work(id: &str, file: &str) -> Value {
    json!({"id": id, "owned_files": [file], "prerequisites": [],
           "estimated_effort_hours": 2.0, "metadata": {"artifact": format!("{id} code")}})
}

/// Two waves, each with three work items, a full-regression gate and a
/// milestone. `boundary` sets wave 1's `boundary_reason`.
fn two_wave_plan(boundary: Option<&str>) -> PlanGraph {
    let mut g1 = json!({"id": "regress-1", "owned_files": [], "duration_hours": 2.0,
        "estimated_effort_hours": 2.0,
        "prerequisites": [{"id": "a1", "consumes": "a1 code"}, {"id": "a2", "consumes": "a2 code"},
                          {"id": "a3", "consumes": "a3 code"}],
        "metadata": {"kind": "gate", "artifact": "wave 1 full regression green"}});
    if let Some(reason) = boundary {
        g1["metadata"]["boundary_reason"] = json!(reason);
    }
    graph(json!([
        work("a1", "src/a1.rs"), work("a2", "src/a2.rs"), work("a3", "src/a3.rs"),
        g1,
        {"id": "m1", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "regress-1", "consumes": "wave 1 regression report"}]},
        work("b1", "src/b1.rs"), work("b2", "src/b2.rs"), work("b3", "src/b3.rs"),
        {"id": "regress-2", "owned_files": [], "duration_hours": 2.0,
         "estimated_effort_hours": 2.0,
         "prerequisites": [{"id": "b1", "consumes": "b1 code"}, {"id": "b2", "consumes": "b2 code"},
                           {"id": "b3", "consumes": "b3 code"}],
         "metadata": {"kind": "gate", "artifact": "wave 2 full regression green"}},
        {"id": "m2", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "regress-2", "consumes": "wave 2 regression report"},
                           {"id": "m1", "consumes": "wave 1 accepted"}]}
    ]))
}

/// `docs` waits for the regression gate; `consumes` decides whether it
/// needs the gate's result.
fn gate_wait_plan(docs_consumes: &str) -> PlanGraph {
    graph(json!([
        work("c1", "src/c1.rs"), work("c2", "src/c2.rs"), work("c3", "src/c3.rs"),
        {"id": "regression", "owned_files": [], "duration_hours": 2.0,
         "estimated_effort_hours": 2.0,
         "prerequisites": [{"id": "c1", "consumes": "c1 code"}, {"id": "c2", "consumes": "c2 code"},
                           {"id": "c3", "consumes": "c3 code"}],
         "metadata": {"kind": "gate", "artifact": "full regression green"}},
        {"id": "docs", "owned_files": ["docs/guide.md"], "estimated_effort_hours": 1.0,
         "prerequisites": [{"id": "regression", "consumes": docs_consumes}],
         "metadata": {"artifact": "user guide"}},
        {"id": "release", "owned_files": [], "duration_hours": 1.0, "estimated_effort_hours": 1.0,
         "prerequisites": [{"id": "regression", "consumes": "green regression run"},
                           {"id": "docs", "consumes": "published user guide"}],
         "metadata": {"kind": "gate", "artifact": "release tag"}},
        {"id": "shipped", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "release", "consumes": "release tag pushed"}]}
    ]))
}

// ---------------------------------------------------------- determinism

#[test]
fn identical_inputs_give_identical_reports() {
    let g = two_wave_plan(None);
    assert_eq!(run(&g), run(&g));
}

#[test]
fn identical_inputs_give_identical_serialized_reports() {
    let g = merge_plan("alice");
    let a = serde_json::to_string(&run(&g)).expect("serialize");
    let b = serde_json::to_string(&run(&g)).expect("serialize");
    assert_eq!(a, b);
}

#[test]
fn declaration_order_does_not_change_proposal_ids() {
    let g = cohort_plan();
    let mut reversed = g.clone();
    reversed.deliverables.reverse();
    let ids = |r: &OptimizeReport| r.proposals.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&run(&g)), ids(&run(&reversed)));
}

#[test]
fn optimize_leaves_the_input_graph_unchanged() {
    let g = two_wave_plan(None);
    let before = serde_json::to_value(&g).expect("serialize");
    let _ = run(&g);
    assert_eq!(serde_json::to_value(&g).expect("serialize"), before);
}

#[test]
fn optimize_rejects_a_graph_that_does_not_simulate() {
    let g = graph(json!([
        {"id": "a", "owned_files": [], "prerequisites": ["b"]},
        {"id": "b", "owned_files": [], "prerequisites": ["a"]}
    ]));
    let err = optimize(&g, &OptimizeRequest::default()).expect_err("cycle");
    assert!(matches!(err, PlannerError::InvalidGraph { .. }));
}

#[test]
fn max_proposals_caps_the_list_and_marks_it_truncated() {
    let req = OptimizeRequest {
        max_proposals: Some(0),
        ..OptimizeRequest::default()
    };
    let report = optimize(&cohort_plan(), &req).expect("optimize");
    assert!(report.truncated && report.proposals.is_empty());
}

// ---------------------------------------------------------------- merge

#[test]
fn same_owner_overlapping_files_yield_a_merge_proposal() {
    let report = run(&merge_plan("alice"));
    assert!(proposal(&report, "merge:parse+parse-tests").is_some());
}

#[test]
fn merge_proposal_removes_one_deliverable() {
    let report = run(&merge_plan("alice"));
    let p = proposal(&report, "merge:parse+parse-tests").expect("merge proposed");
    assert_eq!(p.deltas.deliverables, -1);
}

#[test]
fn merge_keeps_both_acceptance_criteria() {
    let g = merge_plan("alice");
    let report = run(&g);
    let merged = applied(
        &g,
        proposal(&report, "merge:parse+parse-tests").expect("merge"),
    );
    assert_eq!(
        deliverable(&merged, "parse").metadata["artifact"],
        json!("parser in src/parse.rs; parser unit tests")
    );
}

#[test]
fn merge_keeps_every_owned_file() {
    let g = merge_plan("alice");
    let report = run(&g);
    let merged = applied(
        &g,
        proposal(&report, "merge:parse+parse-tests").expect("merge"),
    );
    let files: Vec<String> = deliverable(&merged, "parse")
        .owned_files
        .iter()
        .map(|f| f.path().display().to_string())
        .collect();
    assert_eq!(files, ["src/parse.rs", "tests/parse.rs"]);
}

#[test]
fn merge_rewires_dependents_to_the_merged_deliverable() {
    let g = merge_plan("alice");
    let report = run(&g);
    let merged = applied(
        &g,
        proposal(&report, "merge:parse+parse-tests").expect("merge"),
    );
    assert_eq!(prereq_ids(&merged, "cli"), ["parse"]);
}

#[test]
fn merge_keeps_the_combined_effort() {
    let report = run(&merge_plan("alice"));
    let p = proposal(&report, "merge:parse+parse-tests").expect("merge");
    assert_eq!(p.deltas.effort_hours, 0.0);
}

#[test]
fn different_owners_yield_no_merge_candidate() {
    let report = run(&merge_plan("bob"));
    let any_merge = report
        .proposals
        .iter()
        .map(|p| p.kind)
        .chain(report.rejected.iter().map(|r| r.kind))
        .any(|k| k == OptimizeKind::Merge);
    assert!(!any_merge);
}

#[test]
fn merge_with_a_manual_approval_is_rejected_with_the_reason() {
    let mut g = merge_plan("alice");
    g.deliverables[1].metadata["kind"] = json!("manual");
    assert!(reasons(&run(&g), "merge:parse+parse-tests").contains("manual or external approval"));
}

#[test]
fn merge_with_an_interface_contract_is_rejected_with_the_reason() {
    let mut g = merge_plan("alice");
    g.deliverables[0].metadata["contract"] = json!(true);
    assert!(reasons(&run(&g), "merge:parse+parse-tests").contains("interface contract"));
}

// ----------------------------------------------------- false dependency

#[test]
fn resource_constraint_edge_yields_a_false_dependency_proposal() {
    let report = run(&false_dependency_plan());
    assert!(proposal(&report, "false_dependency:ingest->report").is_some());
}

#[test]
fn false_dependency_proposal_reports_the_makespan_saving() {
    let report = run(&false_dependency_plan());
    let p = proposal(&report, "false_dependency:ingest->report").expect("proposed");
    assert_eq!(p.deltas.makespan_hours, -2.0);
}

#[test]
fn false_dependency_removal_keeps_the_milestone_waiting_for_the_producer() {
    let g = false_dependency_plan();
    let report = run(&g);
    let edited = applied(
        &g,
        proposal(&report, "false_dependency:ingest->report").expect("p"),
    );
    assert!(prereq_ids(&edited, "done").contains(&"ingest".to_string()));
}

#[test]
fn false_dependency_with_a_file_collision_is_rejected_with_the_reason() {
    let mut g = false_dependency_plan();
    g.deliverables[1].owned_files.push("src/ingest.rs".into());
    assert!(reasons(&run(&g), "false_dependency:ingest->report").contains("file collision"));
}

#[test]
fn false_dependency_on_an_interface_edge_is_rejected_with_the_reason() {
    let mut g = false_dependency_plan();
    g.deliverables[0].metadata["contract"] = json!(true);
    g.deliverables[1].prerequisites = vec![
        serde_json::from_value(
            json!({"id": "ingest", "consumes": "worker availability", "kind": "interface"}),
        )
        .expect("edge"),
    ];
    assert!(reasons(&run(&g), "false_dependency:ingest->report").contains("interface contract"));
}

#[test]
fn false_dependency_from_a_manual_approval_is_rejected_with_the_reason() {
    let mut g = false_dependency_plan();
    g.deliverables[0].metadata["kind"] = json!("manual");
    assert!(reasons(&run(&g), "false_dependency:ingest->report").contains("manual or external"));
}

#[test]
fn unstated_edge_into_a_milestone_is_rejected_with_the_reason() {
    let mut g = false_dependency_plan();
    g.deliverables[2].prerequisites = vec!["report".into()];
    assert!(reasons(&run(&g), "false_dependency:report->done").contains("is a milestone"));
}

#[test]
fn leveled_resource_wait_is_reported_in_the_baseline() {
    let mut g = cohort_plan();
    for d in g.deliverables.iter_mut().filter(|d| !d.is_milestone()) {
        d.metadata["owner"] = json!("dev");
    }
    for d in &mut g.deliverables[1..3] {
        d.prerequisites.clear();
    }
    let req = OptimizeRequest {
        schedule: Some(ScheduleRequest {
            capacities: BTreeMap::from([("dev".to_string(), 1)]),
            resource_key: "owner".to_string(),
            project_buffer_pct: 0.0,
        }),
        max_proposals: None,
        risk: None,
    };
    let report = optimize(&g, &req).expect("optimize");
    assert_eq!(report.baseline.resource_wait_hours, 4.0);
}

// ------------------------------------------------------ parallel cohort

#[test]
fn chain_of_resource_edges_yields_a_parallel_cohort() {
    let report = run(&cohort_plan());
    assert!(proposal(&report, "parallel_cohort:a,b,c").is_some());
}

#[test]
fn parallel_cohort_shortens_the_makespan_to_one_member() {
    let report = run(&cohort_plan());
    let p = proposal(&report, "parallel_cohort:a,b,c").expect("cohort");
    assert_eq!(p.after.makespan, 2.0);
}

#[test]
fn parallel_cohort_ranks_above_its_single_edges() {
    let report = run(&cohort_plan());
    assert_eq!(report.proposals[0].id, "parallel_cohort:a,b,c");
}

#[test]
fn parallel_cohort_with_a_file_collision_is_rejected_with_the_reason() {
    let mut g = cohort_plan();
    g.deliverables[2].owned_files.push("src/a.rs".into());
    assert!(reasons(&run(&g), "parallel_cohort:a,b,c").contains("file collision on 'src/a.rs'"));
}

// ---------------------------------------------------- gate consolidation

#[test]
fn two_unjustified_waves_yield_a_gate_consolidation() {
    let report = run(&two_wave_plan(None));
    assert!(proposal(&report, "gate_consolidation:regress-1->regress-2").is_some());
}

#[test]
fn gate_consolidation_saves_the_first_gate_hours() {
    let report = run(&two_wave_plan(None));
    let p = proposal(&report, "gate_consolidation:regress-1->regress-2").expect("p");
    assert_eq!(p.deltas.gate_hours, -2.0);
}

#[test]
fn gate_consolidation_carries_the_removed_gate_acceptance() {
    let g = two_wave_plan(None);
    let report = run(&g);
    let edited = applied(
        &g,
        proposal(&report, "gate_consolidation:regress-1->regress-2").expect("p"),
    );
    assert_eq!(
        deliverable(&edited, "regress-2").metadata["artifact"],
        json!("wave 2 full regression green; wave 1 full regression green")
    );
}

#[test]
fn gate_consolidation_keeps_the_first_milestone_behind_the_remaining_gate() {
    let g = two_wave_plan(None);
    let report = run(&g);
    let edited = applied(
        &g,
        proposal(&report, "gate_consolidation:regress-1->regress-2").expect("p"),
    );
    assert!(prereq_ids(&edited, "m1").contains(&"regress-2".to_string()));
}

#[test]
fn justified_wave_boundary_rejects_the_consolidation_with_the_reason() {
    let report = run(&two_wave_plan(Some("wave 1 ships to the customer first")));
    assert!(
        reasons(&report, "gate_consolidation:regress-1->regress-2")
            .contains("wave 1 ships to the customer first")
    );
}

#[test]
fn milestone_upstream_of_the_next_wave_rejects_the_consolidation() {
    let mut g = two_wave_plan(None);
    let b1 = g
        .deliverables
        .iter_mut()
        .find(|d| d.id == "b1")
        .expect("b1");
    b1.prerequisites = vec![
        serde_json::from_value(json!({"id": "m1", "consumes": "wave 1 sign-off record"}))
            .expect("edge"),
    ];
    assert!(
        reasons(&run(&g), "gate_consolidation:regress-1->regress-2")
            .contains("'m1' would stop waiting")
    );
}

// ------------------------------------------------------------ gate bypass

#[test]
fn work_consuming_code_through_a_gate_yields_a_bypass() {
    let report = run(&gate_wait_plan("parser source code"));
    assert!(proposal(&report, "gate_bypass:regression->docs").is_some());
}

#[test]
fn gate_bypass_depends_on_the_gate_prerequisites() {
    let g = gate_wait_plan("parser source code");
    let report = run(&g);
    let edited = applied(
        &g,
        proposal(&report, "gate_bypass:regression->docs").expect("p"),
    );
    assert_eq!(prereq_ids(&edited, "docs"), ["c1", "c2", "c3"]);
}

#[test]
fn gate_bypass_reports_the_makespan_saving() {
    let report = run(&gate_wait_plan("parser source code"));
    let p = proposal(&report, "gate_bypass:regression->docs").expect("p");
    assert_eq!(p.deltas.makespan_hours, -1.0);
}

#[test]
fn work_consuming_the_gate_result_yields_no_bypass() {
    let report = run(&gate_wait_plan("regression report for the guide"));
    let id = "gate_bypass:regression->docs";
    assert!(proposal(&report, id).is_none() && rejection(&report, id).is_none());
}

// ------------------------------------------------------- validate_edits

#[test]
fn caller_edits_that_drop_acceptance_criteria_are_rejected() {
    let g = false_dependency_plan();
    let edits = vec![
        GraphEdit::RemoveEdge {
            from: "ingest".into(),
            to: "report".into(),
        },
        GraphEdit::SetMetadata {
            id: "report".into(),
            key: "artifact".into(),
            value: json!(""),
        },
    ];
    assert!(rejected_edits(&g, edits).contains("acceptance criteria of 'report' lost"));
}

#[test]
fn caller_edits_that_remove_a_manual_approval_are_rejected() {
    let g = graph(json!([
        {"id": "code", "owned_files": ["src/x.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "x"}},
        {"id": "sign-off", "owned_files": [], "estimated_effort_hours": 1.0,
         "prerequisites": [{"id": "code", "consumes": "x module for review"}],
         "metadata": {"kind": "manual", "artifact": "owner approval"}}
    ]));
    let edits = vec![GraphEdit::RemoveDeliverable {
        id: "sign-off".into(),
    }];
    assert!(rejected_edits(&g, edits).contains("'sign-off' is removed"));
}

#[test]
fn caller_edits_that_turn_a_gate_into_work_are_rejected() {
    let g = gate_wait_plan("parser source code");
    let edits = vec![GraphEdit::SetMetadata {
        id: "regression".into(),
        key: "kind".into(),
        value: json!("work"),
    }];
    assert!(rejected_edits(&g, edits).contains("'regression' is a gate"));
}

#[test]
fn caller_edits_that_change_an_owner_are_rejected() {
    let g = merge_plan("alice");
    let edits = vec![GraphEdit::SetMetadata {
        id: "cli".into(),
        key: "owner".into(),
        value: json!("carol"),
    }];
    assert!(rejected_edits(&g, edits).contains("owner of 'cli' would change"));
}

#[test]
fn caller_edits_that_drop_an_interface_edge_are_rejected() {
    let mut g = false_dependency_plan();
    g.deliverables[0].metadata["contract"] = json!(true);
    g.deliverables[1].prerequisites = vec![
        serde_json::from_value(
            json!({"id": "ingest", "consumes": "ingest trait", "kind": "interface"}),
        )
        .expect("edge"),
    ];
    let edits = vec![GraphEdit::RemoveEdge {
        from: "ingest".into(),
        to: "report".into(),
    }];
    assert!(
        rejected_edits(&g, edits).contains("interface contract edge 'ingest' -> 'report' lost")
    );
}

#[test]
fn caller_edits_that_lengthen_the_schedule_are_rejected() {
    let g = false_dependency_plan();
    let edits = vec![GraphEdit::SetEffort {
        id: "report".into(),
        hours: 9.0,
    }];
    assert!(rejected_edits(&g, edits).contains("makespan grows by 6 h"));
}

// ------------------------------------------------- DAG guard (#151)

/// `a -> x -> b`, and `a`/`b` share an owner and a file: merging them would
/// fold `x` into a cycle.
fn transitive_pair_plan() -> PlanGraph {
    graph(json!([
        {"id": "a", "owned_files": ["src/stub.rs"], "prerequisites": [],
         "estimated_effort_hours": 1.0,
         "metadata": {"owner": "alice", "artifact": "stub in src/stub.rs"}},
        {"id": "x", "owned_files": ["src/x.rs"],
         "prerequisites": [{"id": "a", "consumes": "stub signature in src/stub.rs"}],
         "estimated_effort_hours": 2.0, "metadata": {"owner": "bob", "artifact": "x module"}},
        {"id": "b", "owned_files": ["src/stub.rs", "src/b.rs"],
         "prerequisites": [{"id": "x", "consumes": "x module api"}],
         "estimated_effort_hours": 2.0,
         "metadata": {"owner": "alice", "artifact": "real stub body"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "b", "consumes": "real stub body merged"}]}
    ]))
}

#[test]
fn merge_is_never_generated_for_a_pair_joined_through_another_deliverable() {
    let report = run(&transitive_pair_plan());
    let ids: Vec<&str> = report
        .proposals
        .iter()
        .map(|p| p.id.as_str())
        .chain(report.rejected.iter().map(|r| r.id.as_str()))
        .collect();
    assert!(!ids.contains(&"merge:a+b"), "{ids:?}");
}

#[test]
fn introduces_cycle_detects_a_back_edge() {
    let edits = vec![GraphEdit::AddEdge {
        from: "b".into(),
        to: "a".into(),
        consumes: None,
    }];
    assert!(introduces_cycle(&transitive_pair_plan(), &edits));
}

#[test]
fn introduces_cycle_accepts_an_edge_removal() {
    let edits = vec![GraphEdit::RemoveEdge {
        from: "a".into(),
        to: "x".into(),
    }];
    assert!(!introduces_cycle(&transitive_pair_plan(), &edits));
}

// --------------------------------- lint-code proposal sources (#155, #163)

fn finding(code: &str, ids: &[&str]) -> LintFinding {
    LintFinding {
        code: code.to_string(),
        severity: Severity::Warning,
        message: format!("{code} (test)"),
        ids: ids.iter().map(|s| (*s).to_string()).collect(),
        path: None,
    }
}

fn run_with(g: &PlanGraph, findings: Vec<LintFinding>) -> OptimizeReport {
    optimize_with_findings(g, &OptimizeRequest::default(), findings).expect("optimize")
}

/// `report` waits on `ingest` with specific-sounding `consumes` text that
/// today's lint accepts.
fn specific_edge_plan() -> PlanGraph {
    graph(json!([
        {"id": "ingest", "owned_files": ["src/ingest.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0,
         "metadata": {"owner": "alice", "artifact": "ingest module"}},
        {"id": "report", "owned_files": ["src/report.rs"],
         "prerequisites": [{"id": "ingest", "consumes": "ingest merged into the integration branch"}],
         "estimated_effort_hours": 3.0,
         "metadata": {"owner": "alice", "artifact": "report module"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "report", "consumes": "report module merged"}]}
    ]))
}

#[test]
fn edge_artifact_unresolved_yields_a_false_dependency_proposal() {
    let report = run_with(
        &specific_edge_plan(),
        vec![finding("EDGE_ARTIFACT_UNRESOLVED", &["report", "ingest"])],
    );
    assert!(
        proposal(&report, "false_dependency:ingest->report").is_some(),
        "{report:?}"
    );
}

#[test]
fn copied_producer_artifact_yields_a_false_dependency_proposal() {
    let report = run_with(
        &specific_edge_plan(),
        vec![finding("COPIED_PRODUCER_ARTIFACT", &["report", "ingest"])],
    );
    assert!(
        proposal(&report, "false_dependency:ingest->report").is_some(),
        "{report:?}"
    );
}

#[test]
fn branch_base_edge_yields_a_false_dependency_proposal() {
    let report = run_with(
        &specific_edge_plan(),
        vec![finding("BRANCH_BASE_EDGE", &["report", "ingest"])],
    );
    assert!(
        proposal(&report, "false_dependency:ingest->report").is_some(),
        "{report:?}"
    );
}

#[test]
fn edge_finding_ids_in_producer_first_order_still_name_the_edge() {
    let report = run_with(
        &specific_edge_plan(),
        vec![finding("BRANCH_BASE_EDGE", &["ingest", "report"])],
    );
    assert!(
        proposal(&report, "false_dependency:ingest->report").is_some(),
        "{report:?}"
    );
}

/// `a -> b -> c`, each edge naming a branch base.
fn branch_chain_plan() -> PlanGraph {
    graph(json!([
        {"id": "a", "owned_files": ["src/a.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module a"}},
        {"id": "b", "owned_files": ["src/b.rs"],
         "prerequisites": [{"id": "a", "consumes": "a merged into the integration branch"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module b"}},
        {"id": "c", "owned_files": ["src/c.rs"],
         "prerequisites": [{"id": "b", "consumes": "builds on the integrated chain"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module c"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "c", "consumes": "module c shipped"}]}
    ]))
}

#[test]
fn branch_base_edges_yield_a_parallel_cohort() {
    let report = run_with(
        &branch_chain_plan(),
        vec![
            finding("BRANCH_BASE_EDGE", &["b", "a"]),
            finding("BRANCH_BASE_EDGE", &["c", "b"]),
        ],
    );
    assert!(
        proposal(&report, "parallel_cohort:a,b,c").is_some(),
        "{report:?}"
    );
}

/// The chain of [`branch_chain_plan`] with neutral `consumes` text, so the
/// real lint adds no `BRANCH_BASE_EDGE` of its own.
fn neutral_chain_plan() -> PlanGraph {
    graph(json!([
        {"id": "a", "owned_files": ["src/a.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module a"}},
        {"id": "b", "owned_files": ["src/b.rs"],
         "prerequisites": [{"id": "a", "consumes": "src/a.rs: Parser"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module b"}},
        {"id": "c", "owned_files": ["src/c.rs"],
         "prerequisites": [{"id": "b", "consumes": "src/b.rs: Checker"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "module c"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "c", "consumes": "module c shipped"}]}
    ]))
}

#[test]
fn unresolved_artifact_edges_yield_no_parallel_cohort() {
    let report = run_with(
        &neutral_chain_plan(),
        vec![
            finding("EDGE_ARTIFACT_UNRESOLVED", &["b", "a"]),
            finding("EDGE_ARTIFACT_UNRESOLVED", &["c", "b"]),
        ],
    );
    let cohorts = report
        .proposals
        .iter()
        .map(|p| p.kind)
        .chain(report.rejected.iter().map(|r| r.kind))
        .filter(|k| *k == OptimizeKind::ParallelCohort)
        .count();
    assert_eq!(cohorts, 0);
}

/// Lanes `l1 -> l2 -> l3` caravan into `integrate`, the candidate of gate
/// `regress`.
fn caravan_plan() -> PlanGraph {
    graph(json!([
        {"id": "l1", "owned_files": ["src/l1.rs"], "prerequisites": [],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "lane 1"}},
        {"id": "l2", "owned_files": ["src/l2.rs"],
         "prerequisites": [{"id": "l1", "consumes": "lane 1 module api"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "lane 2"}},
        {"id": "l3", "owned_files": ["src/l3.rs"],
         "prerequisites": [{"id": "l2", "consumes": "lane 2 module api"}],
         "estimated_effort_hours": 2.0, "metadata": {"artifact": "lane 3"}},
        {"id": "integrate", "owned_files": ["src/lib.rs"],
         "prerequisites": [{"id": "l3", "consumes": "lane 3 module api"}],
         "estimated_effort_hours": 1.0, "metadata": {"artifact": "integrated crate"}},
        {"id": "regress", "owned_files": [], "duration_hours": 1.0,
         "estimated_effort_hours": 1.0,
         "prerequisites": [{"id": "integrate", "consumes": "integrated crate"}],
         "metadata": {"kind": "gate", "candidate": "integrate",
                      "artifact": "full regression green"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "regress", "consumes": "regression report"}]}
    ]))
}

fn caravan_report() -> OptimizeReport {
    run_with(
        &caravan_plan(),
        vec![finding("FAN_IN_CARAVAN", &["l1", "l2", "l3"])],
    )
}

#[test]
fn fan_in_caravan_yields_a_fan_in_union_proposal() {
    let report = caravan_report();
    assert!(
        proposal(&report, "fan_in_union:l1,l2,l3=>integrate").is_some(),
        "{report:?}"
    );
}

#[test]
fn fan_in_union_points_every_lane_at_the_integration_candidate() {
    let report = caravan_report();
    let p = proposal(&report, "fan_in_union:l1,l2,l3=>integrate").expect("proposal");
    let mut prereqs = prereq_ids(&applied(&caravan_plan(), p), "integrate");
    prereqs.sort();
    assert_eq!(prereqs, ["l1", "l2", "l3"]);
}

#[test]
fn fan_in_union_removes_the_chain_edges() {
    let report = caravan_report();
    let p = proposal(&report, "fan_in_union:l1,l2,l3=>integrate").expect("proposal");
    let g = applied(&caravan_plan(), p);
    assert!(prereq_ids(&g, "l2").is_empty() && prereq_ids(&g, "l3").is_empty());
}

#[test]
fn fan_in_union_shortens_the_makespan() {
    let report = caravan_report();
    let p = proposal(&report, "fan_in_union:l1,l2,l3=>integrate").expect("proposal");
    assert_eq!(p.deltas.makespan_hours, -4.0);
}

// ---------------------------------------- relationship type (#160)

fn available_at_plan(available_at: Option<f64>) -> PlanGraph {
    let mut contract = json!({"id": "contract", "owned_files": ["src/api.rs"], "prerequisites": [],
        "estimated_effort_hours": 4.0, "metadata": {"artifact": "api draft then final"}});
    if let Some(f) = available_at {
        contract["metadata"]["available_at"] = json!(f);
    }
    graph(json!([
        contract,
        {"id": "client", "owned_files": ["src/client.rs"],
         "prerequisites": [{"id": "contract", "consumes": "api draft in src/api.rs"}],
         "estimated_effort_hours": 4.0, "metadata": {"artifact": "client"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "client", "consumes": "client shipped"},
                           {"id": "contract", "consumes": "final api"}]}
    ]))
}

fn candidate_edits(report: &OptimizeReport, id: &str) -> Option<Vec<GraphEdit>> {
    proposal(report, id)
        .map(|p| p.edits.clone())
        .or_else(|| rejection(report, id).map(|r| r.edits.clone()))
}

#[test]
fn available_at_yields_a_start_to_start_edge_with_lag() {
    let report = run(&available_at_plan(Some(0.5)));
    assert_eq!(
        candidate_edits(&report, "relationship_type:contract->client"),
        Some(vec![GraphEdit::SetEdge {
            from: "contract".into(),
            to: "client".into(),
            relation: Some(Relation::Ss),
            lag_hours: Some(2.0),
        }])
    );
}

#[test]
fn no_available_at_yields_no_relationship_type_candidate() {
    let report = run(&available_at_plan(None));
    assert_eq!(
        candidate_edits(&report, "relationship_type:contract->client"),
        None
    );
}

// ------------------------------------------------ pool route (#161)

/// `side` runs beside the 6 h `long` on pool `frontier` and could move to
/// `worker` (`worker_hours`, cost 2 instead of 10). `long` sits on
/// `long_pool`.
fn pool_plan(worker_hours: f32, long_pool: &str) -> PlanGraph {
    graph(json!([
        {"id": "long", "owned_files": ["src/long.rs"], "prerequisites": [],
         "duration_hours": 6.0, "estimated_effort_hours": 6.0,
         "metadata": {"owner": long_pool, "artifact": "long module"}},
        {"id": "side", "owned_files": ["src/side.rs"], "prerequisites": [],
         "duration_hours": 2.0, "estimated_effort_hours": 2.0,
         "metadata": {"owner": "frontier", "artifact": "side module", "modes": [
             {"pool": "frontier", "duration_hours": 2.0, "cost": 10.0},
             {"pool": "worker", "duration_hours": worker_hours, "cost": 2.0}]}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "long", "consumes": "long module"},
                           {"id": "side", "consumes": "side module"}]}
    ]))
}

fn leveled(g: &PlanGraph) -> OptimizeReport {
    let req = OptimizeRequest {
        schedule: Some(ScheduleRequest {
            capacities: BTreeMap::from([
                ("frontier".to_string(), 1),
                ("worker".to_string(), 1),
                ("human".to_string(), 1),
            ]),
            resource_key: "owner".to_string(),
            project_buffer_pct: 25.0,
        }),
        max_proposals: None,
        risk: None,
    };
    optimize(g, &req).expect("optimize")
}

#[test]
fn cheaper_pool_within_free_float_yields_a_pool_route() {
    let report = leveled(&pool_plan(4.0, "human"));
    assert!(
        proposal(&report, "pool_route:side@worker").is_some(),
        "{report:?}"
    );
}

#[test]
fn pool_route_sets_the_pool_and_the_mode_duration() {
    let report = leveled(&pool_plan(4.0, "human"));
    let p = proposal(&report, "pool_route:side@worker").expect("proposal");
    let side = deliverable(&applied(&pool_plan(4.0, "human"), p), "side").clone();
    assert_eq!(
        (side.metadata["owner"].clone(), side.duration_hours),
        (json!("worker"), Some(4.0))
    );
}

#[test]
fn pool_route_reports_the_mode_cost_saving() {
    let report = leveled(&pool_plan(4.0, "human"));
    let p = proposal(&report, "pool_route:side@worker").expect("proposal");
    assert_eq!(p.deltas.mode_cost, Some(-8.0));
}

#[test]
fn pool_route_beyond_the_free_float_is_rejected_with_the_reason() {
    let report = leveled(&pool_plan(8.0, "human"));
    assert!(reasons(&report, "pool_route:side@worker").contains("free float"));
}

#[test]
fn pool_route_whose_target_queue_lengthens_the_schedule_is_rejected() {
    let report = leveled(&pool_plan(3.0, "worker"));
    assert!(reasons(&report, "pool_route:side@worker").contains("makespan grows"));
}
