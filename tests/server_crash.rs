//! `plan.crash` through the MCP server (docs/crash.md): the graph and plan
//! selectors, the target forms, levelling inputs and parameter errors.

use std::sync::Arc;

use cpm_planner::crash::{CrashRequest, crash};
use cpm_planner::plan::PlanGraph;
use cpm_planner::server::{PLAN_TOOL_NAMES, TOOL_CRASH, plan_tool_definitions};
use cpm_planner::{BasicCpmPlanner, PlanServer};
use rmcp::model::{CallToolRequestParams, ErrorCode, JsonObject};
use serde_json::{Value, json};

fn server() -> PlanServer {
    PlanServer::new(Arc::new(BasicCpmPlanner::new()))
}

fn call_args(name: &str, args: Value) -> CallToolRequestParams {
    let map: JsonObject = match args {
        Value::Object(m) => m,
        _ => panic!("call_args expects a JSON object"),
    };
    CallToolRequestParams::new(name.to_string()).with_arguments(map)
}

async fn crash_tool(server: &PlanServer, args: Value) -> Value {
    server
        .dispatch_call(call_args(TOOL_CRASH, args))
        .await
        .unwrap_or_else(|e| panic!("plan.crash failed: {}", e.message))
}

async fn crash_err(server: &PlanServer, args: Value) -> rmcp::ErrorData {
    server
        .dispatch_call(call_args(TOOL_CRASH, args))
        .await
        .expect_err("plan.crash should fail")
}

/// `build` (worker 8 h cost 1, frontier 4 h cost 5) feeds milestone `done`.
fn graph() -> Value {
    json!({
        "deliverables": [
            { "id": "build", "owned_files": ["src/build.rs"], "prerequisites": [],
              "duration_hours": 8.0, "estimated_effort_hours": 8.0,
              "metadata": { "owner": "worker", "modes": [
                  { "pool": "worker", "duration_hours": 8.0, "cost": 1.0 },
                  { "pool": "frontier", "duration_hours": 4.0, "cost": 5.0 }] } },
            { "id": "done", "owned_files": [], "milestone": true,
              "prerequisites": [{ "id": "build", "consumes": "built binary" }] }
        ]
    })
}

fn library(target_hours: f32) -> Value {
    let g: PlanGraph = serde_json::from_value(graph()).expect("graph decodes");
    let req = CrashRequest {
        target_hours,
        schedule: None,
        near_critical_hours: None,
    };
    serde_json::to_value(crash(&g, &req, None).expect("crash")).expect("report serialises")
}

#[test]
fn plan_crash_is_a_listed_tool() {
    assert!(PLAN_TOOL_NAMES.contains(&"plan.crash"));
}

#[test]
fn plan_crash_has_a_tool_definition() {
    assert!(plan_tool_definitions().iter().any(|t| t.name == TOOL_CRASH));
}

#[tokio::test]
async fn crash_inline_graph_equals_the_library_report() {
    let resp = crash_tool(&server(), json!({ "graph": graph(), "target_hours": 4.0 })).await;
    assert_eq!(resp, library(4.0));
}

#[tokio::test]
async fn crash_by_plan_id_equals_the_inline_graph() {
    let server = server();
    let submitted = server
        .dispatch_call(call_args("plan.submit", json!({ "graph": graph() })))
        .await
        .expect("submit");
    let resp = crash_tool(
        &server,
        json!({ "plan_id": submitted["plan_id"], "target_hours": 4.0 }),
    )
    .await;
    assert_eq!(resp, library(4.0));
}

#[tokio::test]
async fn crash_target_finish_counts_hours_from_start() {
    let resp = crash_tool(
        &server(),
        json!({ "graph": graph(), "start": "2026-12-14T00:00:00Z",
                "target_finish": "2026-12-14T04:00:00Z" }),
    )
    .await;
    assert_eq!(resp["target_hours"], json!(4.0));
}

#[tokio::test]
async fn crash_edits_move_the_deliverable_to_the_faster_pool() {
    let resp = crash_tool(&server(), json!({ "graph": graph(), "target_hours": 4.0 })).await;
    assert!(
        resp["edits"].as_array().expect("edits").contains(
            &json!({"op": "set_metadata", "id": "build", "key": "owner", "value": "frontier"})
        ),
        "{resp}"
    );
}

#[tokio::test]
async fn crash_with_capacities_levels_every_step() {
    let resp = crash_tool(
        &server(),
        json!({ "graph": graph(), "target_hours": 4.0,
                "capacities": { "worker": 1, "frontier": 1 } }),
    )
    .await;
    assert_eq!(resp["makespan"], json!(4.0));
}

#[tokio::test]
async fn crash_without_a_target_is_invalid_params() {
    let err = crash_err(&server(), json!({ "graph": graph() })).await;
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn crash_with_both_targets_is_invalid_params() {
    let err = crash_err(
        &server(),
        json!({ "graph": graph(), "target_hours": 4.0, "start": "2026-12-14T00:00:00Z",
                "target_finish": "2026-12-14T04:00:00Z" }),
    )
    .await;
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn crash_target_finish_without_start_is_invalid_params() {
    let err = crash_err(
        &server(),
        json!({ "graph": graph(), "target_finish": "2026-12-14T04:00:00Z" }),
    )
    .await;
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn crash_calendars_without_capacities_is_invalid_params() {
    let err = crash_err(
        &server(),
        json!({ "graph": graph(), "target_hours": 4.0,
                "calendars": { "hours_per_day": 8.0 } }),
    )
    .await;
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn crash_with_two_selectors_is_invalid_params() {
    let err = crash_err(
        &server(),
        json!({ "graph": graph(), "plan_id": "plan_x", "target_hours": 4.0 }),
    )
    .await;
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn crash_cyclic_graph_is_invalid_graph() {
    let cyclic = json!({
        "deliverables": [
            { "id": "a", "owned_files": [], "prerequisites": ["b"], "estimated_effort_hours": 1.0 },
            { "id": "b", "owned_files": [], "prerequisites": ["a"], "estimated_effort_hours": 1.0 }
        ]
    });
    let err = crash_err(&server(), json!({ "graph": cyclic, "target_hours": 1.0 })).await;
    assert!(err.message.starts_with("INVALID_GRAPH:"), "{}", err.message);
}

#[tokio::test]
async fn crash_unknown_argument_is_invalid_params() {
    let err = crash_err(
        &server(),
        json!({ "graph": graph(), "target_hours": 4.0, "apply": true }),
    )
    .await;
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}
