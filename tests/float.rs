//! Free, independent and interfering float, levelled free float and
//! near-critical deliverables (#161, `docs/precedence.md`).

use std::collections::BTreeMap;
use std::sync::Arc;

use cpm_planner::plan::{PlanGraph, ScheduleRow};
use cpm_planner::resource_schedule::{ScheduleRequest, resource_schedule};
use cpm_planner::schedule::{NearCritical, compute_cpm, near_critical, schedule_rows};
use cpm_planner::{BasicCpmPlanner, PlanServer};
use rmcp::model::{CallToolRequestParams, JsonObject};
use serde_json::{Value, json};

fn graph(deliverables: Value) -> PlanGraph {
    serde_json::from_value(json!({ "deliverables": deliverables })).expect("graph")
}

fn work(id: &str, hours: f32, prereqs: Value) -> Value {
    json!({"id": id, "owned_files": [format!("{id}.md")], "prerequisites": prereqs,
           "estimated_effort_hours": hours, "metadata": {"owner": "agent"}})
}

/// Textbook network: `a` (2) -> `d` (1) -> `c` (2); `b` (6) -> `c`;
/// `g` (1) -> `c`. Makespan 8, critical `b`, `c`.
fn textbook() -> PlanGraph {
    graph(json!([
        work("a", 2.0, json!([])),
        work("b", 6.0, json!([])),
        work("d", 1.0, json!(["a"])),
        work("g", 1.0, json!([])),
        work("c", 2.0, json!(["d", "b", "g"])),
    ]))
}

fn rows(g: &PlanGraph) -> Vec<ScheduleRow> {
    schedule_rows(g, &compute_cpm(g).expect("cpm"))
}

/// (total, free, independent, interfering) of `id`.
fn floats(g: &PlanGraph, id: &str) -> (f32, f32, f32, f32) {
    let r = rows(g).into_iter().find(|r| r.id == id).expect("row");
    (
        r.float,
        r.free_float,
        r.independent_float,
        r.interfering_float,
    )
}

// ── Unlevelled float kinds ──────────────────────────────────────────────────

#[test]
fn float_shared_with_a_successor_is_interfering_not_free() {
    // `a` can slip 3 h in total, but any slip delays `d`'s early start.
    assert_eq!(floats(&textbook(), "a"), (3.0, 0.0, 0.0, 3.0));
}

#[test]
fn last_link_of_a_chain_owns_the_chains_free_float() {
    // `d` can slip 3 h before `c`; with `a` finishing late (5) none is left.
    assert_eq!(floats(&textbook(), "d"), (3.0, 3.0, 0.0, 0.0));
}

#[test]
fn float_of_an_isolated_feeder_is_independent() {
    assert_eq!(floats(&textbook(), "g"), (5.0, 5.0, 5.0, 0.0));
}

#[test]
fn critical_deliverable_has_no_float_of_any_kind() {
    assert_eq!(floats(&textbook(), "b"), (0.0, 0.0, 0.0, 0.0));
}

#[test]
fn ff_free_float_runs_to_the_successors_finish() {
    // `b` (5 h) need only finish after `a` (2 h) finishes: `a` may slip 3 h.
    let g = graph(json!([
        work("a", 2.0, json!([])),
        work("b", 5.0, json!([{"id": "a", "type": "ff"}])),
    ]));
    assert_eq!(floats(&g, "a").1, 3.0);
}

#[test]
fn ss_free_float_runs_to_the_successors_start() {
    // `b` starts 1 h after `a` starts, but `x` (fs) holds `b` until 3.
    let g = graph(json!([
        work("a", 4.0, json!([])),
        work("x", 3.0, json!([])),
        work(
            "b",
            4.0,
            json!([{"id": "a", "type": "ss", "lag_hours": 1.0}, "x"])
        ),
    ]));
    assert_eq!(floats(&g, "a").1, 2.0);
}

// ── Levelled free float ─────────────────────────────────────────────────────

fn one_agent() -> ScheduleRequest {
    ScheduleRequest {
        capacities: BTreeMap::from([("agent".to_string(), 1)]),
        resource_key: "owner".to_string(),
        project_buffer_pct: 25.0,
    }
}

/// `p` (2) and `q` (3) on one agent, both feeding `r` (1): levelled
/// `q` 0-3, `p` 3-5, `r` 5-6.
fn contended() -> PlanGraph {
    graph(json!([
        work("p", 2.0, json!([])),
        work("q", 3.0, json!([])),
        work("r", 1.0, json!(["p", "q"])),
    ]))
}

fn levelled_free(id: &str) -> Option<f32> {
    resource_schedule(&contended(), &one_agent())
        .expect("schedule")
        .rows
        .into_iter()
        .find(|r| r.id == id)
        .expect("row")
        .free_float
}

#[test]
fn levelled_free_float_is_slack_before_the_successors_levelled_start() {
    assert_eq!(levelled_free("q"), Some(2.0));
}

#[test]
fn levelled_free_float_is_zero_on_the_levelled_driving_chain() {
    assert_eq!(levelled_free("p"), Some(0.0));
}

#[test]
fn levelled_free_float_differs_from_unlevelled_free_float() {
    // Unlevelled, `q` is critical (free 0) and `p` has 1 h free.
    assert_eq!(floats(&contended(), "q").1, 0.0);
}

// ── Near-critical ───────────────────────────────────────────────────────────

/// `long` (10) and `near` (9) and `far` (1) feed `end` (10): makespan 20.
fn near_graph() -> PlanGraph {
    graph(json!([
        work("long", 10.0, json!([])),
        work("near", 9.0, json!([])),
        work("far", 1.0, json!([])),
        work("end", 10.0, json!(["long", "near", "far"])),
    ]))
}

fn near(id: &str, total_float: f32) -> NearCritical {
    NearCritical {
        id: id.to_string(),
        total_float,
    }
}

#[test]
fn near_critical_defaults_to_ten_percent_of_the_makespan() {
    assert_eq!(
        near_critical(&rows(&near_graph()), None),
        [near("near", 1.0)]
    );
}

#[test]
fn near_critical_threshold_is_inclusive_and_configurable() {
    assert_eq!(
        near_critical(&rows(&near_graph()), Some(9.0)),
        [near("near", 1.0), near("far", 9.0)]
    );
}

#[test]
fn near_critical_excludes_critical_deliverables() {
    assert!(
        near_critical(&rows(&near_graph()), Some(100.0))
            .iter()
            .all(|n| n.id != "long" && n.id != "end")
    );
}

// ── Server ──────────────────────────────────────────────────────────────────

fn call(name: &str, args: Value) -> CallToolRequestParams {
    let map: JsonObject = match args {
        Value::Object(m) => m,
        _ => panic!("object"),
    };
    CallToolRequestParams::new(name.to_string()).with_arguments(map)
}

async fn schedule(args: Value) -> Result<Value, rmcp::ErrorData> {
    PlanServer::new(Arc::new(BasicCpmPlanner::new()))
        .dispatch_call(call("plan.schedule", args))
        .await
}

fn near_graph_json() -> Value {
    serde_json::to_value(near_graph()).expect("json")
}

#[tokio::test]
async fn plan_schedule_reports_near_critical() {
    let resp = schedule(json!({"graph": near_graph_json(), "capacities": {"agent": 4}}))
        .await
        .expect("schedule");
    assert_eq!(
        resp["near_critical"],
        json!([{"id": "near", "total_float": 1.0}])
    );
}

#[tokio::test]
async fn plan_schedule_near_critical_hours_widens_the_list() {
    let resp = schedule(
        json!({"graph": near_graph_json(), "capacities": {"agent": 4},
                               "near_critical_hours": 9.0}),
    )
    .await
    .expect("schedule");
    assert_eq!(resp["near_critical"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn plan_schedule_rejects_negative_near_critical_hours() {
    let err = schedule(
        json!({"graph": near_graph_json(), "capacities": {"agent": 4},
                              "near_critical_hours": -1.0}),
    )
    .await
    .expect_err("invalid");
    assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn plan_status_reports_near_critical() {
    let planner = Arc::new(BasicCpmPlanner::new());
    let server = PlanServer::new(planner.clone());
    let submitted = server
        .dispatch_call(call("plan.submit", json!({"graph": near_graph_json()})))
        .await
        .expect("submit");
    let status = server
        .dispatch_call(call(
            "plan.status",
            json!({"plan_id": submitted["plan_id"].clone()}),
        ))
        .await
        .expect("status");
    assert_eq!(
        status["near_critical"],
        json!([{"id": "near", "total_float": 1.0}])
    );
}
