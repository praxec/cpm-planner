//! Tests for least-cost crashing across executor pools (`plan.crash`,
//! docs/crash.md): the least-cost start, the cost-slope order, the
//! time-cost curve, pool saturation and the protected deliverables.

use std::collections::BTreeMap;

use cpm_planner::crash::{CrashReport, CrashRequest, crash};
use cpm_planner::edits::apply_edits;
use cpm_planner::plan::{PlanGraph, PlannerError};
use cpm_planner::resource_schedule::ScheduleRequest;
use serde_json::{Value, json};

fn graph(v: Value) -> PlanGraph {
    serde_json::from_value(json!({ "deliverables": v })).expect("valid graph")
}

/// `build` (worker 8 h / frontier 4 h / human 2 h) and `docs` (worker 6 h
/// / frontier 3 h) feed milestone `done`.
fn modes_plan() -> PlanGraph {
    graph(json!([
        {"id": "build", "owned_files": ["src/build.rs"], "prerequisites": [],
         "duration_hours": 8.0, "estimated_effort_hours": 8.0,
         "metadata": {"owner": "worker", "cost_unit": "usd", "modes": [
             {"pool": "worker", "duration_hours": 8.0, "cost": 1.0},
             {"pool": "frontier", "duration_hours": 4.0, "cost": 5.0},
             {"pool": "human", "duration_hours": 2.0, "cost": 20.0}]}},
        {"id": "docs", "owned_files": ["docs/guide.md"], "prerequisites": [],
         "duration_hours": 6.0, "estimated_effort_hours": 6.0,
         "metadata": {"owner": "worker", "modes": [
             {"pool": "worker", "duration_hours": 6.0, "cost": 1.0},
             {"pool": "frontier", "duration_hours": 3.0, "cost": 2.0}]}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "build", "consumes": "built binary"},
                           {"id": "docs", "consumes": "user guide"}]}
    ]))
}

fn run(g: &PlanGraph, target: f32) -> CrashReport {
    crash(
        g,
        &CrashRequest {
            target_hours: target,
            schedule: None,
            near_critical_hours: None,
        },
        None,
    )
    .expect("crash")
}

fn pool_of(report: &CrashReport, id: &str) -> String {
    report
        .assignment
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.pool.clone())
        .unwrap_or_default()
}

#[test]
fn a_reachable_target_starts_every_deliverable_in_its_cheapest_mode() {
    assert_eq!(pool_of(&run(&modes_plan(), 100.0), "build"), "worker");
}

#[test]
fn a_target_met_by_the_least_cost_assignment_has_a_single_curve_point() {
    assert_eq!(run(&modes_plan(), 100.0).curve.len(), 1);
}

#[test]
fn crashing_picks_the_least_cost_slope_of_the_critical_deliverable() {
    assert_eq!(pool_of(&run(&modes_plan(), 6.0), "build"), "frontier");
}

#[test]
fn crashing_reports_the_cost_of_the_final_assignment() {
    assert_eq!(run(&modes_plan(), 6.0).cost, 6.0);
}

#[test]
fn crashing_reports_the_cost_unit_of_the_plan() {
    assert_eq!(run(&modes_plan(), 6.0).cost_unit, "usd");
}

#[test]
fn the_curve_lists_one_point_per_kept_step() {
    let makespans: Vec<f32> = run(&modes_plan(), 3.0)
        .curve
        .iter()
        .map(|p| p.makespan)
        .collect();
    assert_eq!(makespans, [8.0, 6.0, 4.0, 3.0]);
}

#[test]
fn the_curve_cost_rises_with_each_step() {
    let costs: Vec<f32> = run(&modes_plan(), 3.0)
        .curve
        .iter()
        .map(|p| p.cost)
        .collect();
    assert_eq!(costs, [2.0, 6.0, 7.0, 22.0]);
}

#[test]
fn a_reached_target_is_met() {
    assert!(run(&modes_plan(), 3.0).met);
}

#[test]
fn an_unreachable_target_is_not_met() {
    assert!(!run(&modes_plan(), 1.0).met);
}

#[test]
fn an_unreachable_target_stops_at_the_fastest_makespan() {
    assert_eq!(run(&modes_plan(), 1.0).makespan, 3.0);
}

#[test]
fn crash_edits_turn_the_input_into_the_final_assignment() {
    let g = modes_plan();
    let report = run(&g, 6.0);
    let after = apply_edits(&g, &report.edits).expect("edits apply");
    let build = after
        .deliverables
        .iter()
        .find(|d| d.id == "build")
        .expect("build");
    assert_eq!(
        (build.metadata["owner"].clone(), build.duration_hours),
        (json!("frontier"), Some(4.0))
    );
}

#[test]
fn crashing_never_changes_a_gate() {
    let g = graph(json!([
        {"id": "regress", "owned_files": [], "prerequisites": [],
         "duration_hours": 8.0, "estimated_effort_hours": 8.0,
         "metadata": {"kind": "gate", "owner": "ci", "artifact": "regression green", "modes": [
             {"pool": "ci", "duration_hours": 8.0, "cost": 1.0},
             {"pool": "fast-ci", "duration_hours": 2.0, "cost": 2.0}]}}
    ]));
    assert!(run(&g, 2.0).assignment.is_empty());
}

#[test]
fn crashing_never_changes_a_contract() {
    let g = graph(json!([
        {"id": "api", "owned_files": ["src/api.rs"], "prerequisites": [],
         "duration_hours": 8.0, "estimated_effort_hours": 8.0,
         "metadata": {"contract": true, "owner": "worker", "modes": [
             {"pool": "worker", "duration_hours": 8.0, "cost": 1.0},
             {"pool": "frontier", "duration_hours": 2.0, "cost": 2.0}]}}
    ]));
    assert!(run(&g, 2.0).edits.is_empty());
}

/// `x` (worker 4 h, or frontier 2 h) runs beside `z`, 4 h on the single
/// frontier slot.
fn saturation_plan() -> PlanGraph {
    graph(json!([
        {"id": "x", "owned_files": ["src/x.rs"], "prerequisites": [],
         "duration_hours": 4.0, "estimated_effort_hours": 4.0,
         "metadata": {"owner": "worker", "modes": [
             {"pool": "worker", "duration_hours": 4.0, "cost": 1.0},
             {"pool": "frontier", "duration_hours": 2.0, "cost": 3.0}]}},
        {"id": "z", "owned_files": ["src/z.rs"], "prerequisites": [],
         "duration_hours": 4.0, "estimated_effort_hours": 4.0,
         "metadata": {"owner": "frontier"}},
        {"id": "done", "milestone": true, "owned_files": [],
         "prerequisites": [{"id": "x", "consumes": "x module"},
                           {"id": "z", "consumes": "z module"}]}
    ]))
}

fn leveled(g: &PlanGraph, capacities: &[(&str, u32)], target: f32) -> CrashReport {
    crash(
        g,
        &CrashRequest {
            target_hours: target,
            schedule: Some(ScheduleRequest {
                capacities: capacities
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), *v))
                    .collect::<BTreeMap<_, _>>(),
                resource_key: "owner".to_string(),
                project_buffer_pct: 25.0,
            }),
            near_critical_hours: None,
        },
        None,
    )
    .expect("crash")
}

#[test]
fn a_crash_that_saturates_its_pool_is_rejected_and_reported() {
    let report = leveled(&saturation_plan(), &[("worker", 1), ("frontier", 1)], 3.0);
    let rejected: Vec<(&str, &str)> = report
        .rejected
        .iter()
        .map(|r| (r.id.as_str(), r.pool.as_str()))
        .collect();
    assert_eq!(rejected, [("x", "frontier")]);
}

#[test]
fn a_saturating_crash_leaves_the_cheap_mode_in_place() {
    let report = leveled(&saturation_plan(), &[("worker", 1), ("frontier", 1)], 3.0);
    assert_eq!(pool_of(&report, "x"), "worker");
}

#[test]
fn a_faster_pool_without_capacity_is_rejected_with_the_reason() {
    let g = graph(json!([
        {"id": "x", "owned_files": ["src/x.rs"], "prerequisites": [],
         "duration_hours": 4.0, "estimated_effort_hours": 4.0,
         "metadata": {"owner": "worker", "modes": [
             {"pool": "worker", "duration_hours": 4.0, "cost": 1.0},
             {"pool": "frontier", "duration_hours": 2.0, "cost": 3.0}]}}
    ]));
    let report = leveled(&g, &[("worker", 1)], 2.0);
    assert!(
        report.rejected[0].reason.contains("no capacity"),
        "{report:?}"
    );
}

#[test]
fn malformed_modes_are_invalid_value() {
    let g = graph(json!([
        {"id": "x", "owned_files": ["src/x.rs"], "prerequisites": [],
         "estimated_effort_hours": 4.0,
         "metadata": {"modes": [{"pool": "worker", "cost": -1.0}]}}
    ]));
    let err = crash(
        &g,
        &CrashRequest {
            target_hours: 1.0,
            schedule: None,
            near_critical_hours: None,
        },
        None,
    )
    .expect_err("negative cost");
    assert!(matches!(err, PlannerError::InvalidValue { .. }), "{err}");
}

#[test]
fn identical_inputs_give_identical_crash_reports() {
    assert_eq!(run(&modes_plan(), 3.0), run(&modes_plan(), 3.0));
}
