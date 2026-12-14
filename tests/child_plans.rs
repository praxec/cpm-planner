//! Plan-of-plans (#154): child plan nodes (`metadata.child_plan`).
//!
//! The expansion and the parent-edge rule are pure and tested on graphs;
//! derived status and read-through analysis are tested through the MCP
//! surface over a file-backed store with an explicit project.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use cpm_planner::audit::MemoryAuditSink;
use cpm_planner::child_plans::{ChildPlan, ExpandIssue, expand, parent_edge_findings};
use cpm_planner::plan::{Estimate, OwnedFile, PlanGraph};
use cpm_planner::resource_schedule::ScheduleRequest;
use cpm_planner::server::{
    TOOL_ACCEPT, TOOL_ACQUIRE_COHORT, TOOL_LINT, TOOL_MARK_STATUS, TOOL_SCHEDULE, TOOL_SIMULATE,
    TOOL_STATUS, TOOL_SUBMIT,
};
use cpm_planner::{BasicCpmPlanner, PlanServer, SqlitePlanStore};
use rmcp::model::{CallToolRequestParams, JsonObject};
use serde_json::{Value, json};

const PROJECT: &str = "proj";

// ── Fixtures ─────────────────────────────────────────────────────────────────

fn graph(v: Value) -> PlanGraph {
    serde_json::from_value(v).expect("fixture graph decodes")
}

/// A child line: `c1 -> c2`, each with a {1, 2, 4} estimate, owner `dev`.
fn child_graph() -> Value {
    json!({"deliverables": [
        {"id": "c1", "owned_files": ["src/child_a.rs"], "prerequisites": [],
         "estimate": {"optimistic": 1.0, "likely": 2.0, "pessimistic": 4.0},
         "metadata": {"owner": "dev"}},
        {"id": "c2", "owned_files": ["src/child_b.rs"],
         "prerequisites": [{"id": "c1", "consumes": "the child API"}],
         "estimate": {"optimistic": 1.0, "likely": 2.0, "pessimistic": 4.0},
         "metadata": {"owner": "dev"}}
    ]})
}

/// A parent with one child node `kid` standing for line `child`, and a
/// gate `ship` fanning in from it.
fn parent_graph() -> Value {
    json!({"deliverables": [
        {"id": "kid", "owned_files": ["docs/kid.md"], "prerequisites": [],
         "estimated_effort_hours": 1.0, "metadata": {"child_plan": "child", "owner": "dev"}},
        {"id": "ship", "owned_files": ["docs/ship.md"],
         "prerequisites": [{"id": "kid", "consumes": "the child line, merged"}],
         "estimated_effort_hours": 1.0, "metadata": {"kind": "gate", "owner": "dev"}}
    ]})
}

fn child_plan(complete: &[&str]) -> ChildPlan {
    ChildPlan {
        graph: graph(child_graph()),
        complete: complete.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn expand_parent(complete: &[&str]) -> cpm_planner::child_plans::Expansion {
    expand(&graph(parent_graph()), Some("parent"), None, |line| {
        (line == "child").then(|| child_plan(complete))
    })
}

fn kid_files(g: &PlanGraph) -> Vec<OwnedFile> {
    g.deliverables
        .iter()
        .find(|d| d.id == "kid")
        .expect("kid present")
        .owned_files
        .clone()
}

// ── Pure expansion ───────────────────────────────────────────────────────────

#[test]
fn child_node_owned_files_read_through_the_child_lines_files() {
    let files = kid_files(&expand_parent(&[]).graph);
    assert!(files.contains(&OwnedFile::from("src/child_b.rs")));
}

#[test]
fn child_node_estimate_is_the_child_lines_three_point_makespan() {
    let expansion = expand_parent(&[]);
    assert_eq!(
        expansion.children[0].estimate,
        Estimate {
            optimistic: 2.0,
            likely: 4.0,
            pessimistic: 8.0
        }
    );
}

#[test]
fn completed_child_deliverables_leave_the_node_estimate() {
    let expansion = expand_parent(&["c1"]);
    assert_eq!(expansion.children[0].estimate.likely, 2.0);
}

#[test]
fn completed_child_deliverables_leave_the_read_through_files() {
    let files = kid_files(&expand_parent(&["c1"]).graph);
    assert!(!files.contains(&OwnedFile::from("src/child_a.rs")));
}

#[test]
fn child_node_likely_length_is_the_levelled_makespan_when_capacities_are_given() {
    let parallel = graph(json!({"deliverables": [
        {"id": "p1", "owned_files": ["a"], "prerequisites": [], "estimated_effort_hours": 3.0,
         "metadata": {"owner": "dev"}},
        {"id": "p2", "owned_files": ["b"], "prerequisites": [], "estimated_effort_hours": 3.0,
         "metadata": {"owner": "dev"}}
    ]}));
    let request = ScheduleRequest {
        capacities: [("dev".to_string(), 1)].into(),
        resource_key: "owner".to_string(),
        project_buffer_pct: 25.0,
    };
    let expansion = expand(&graph(parent_graph()), None, Some(&request), |_| {
        Some(ChildPlan {
            graph: parallel.clone(),
            complete: HashSet::new(),
        })
    });
    assert_eq!(expansion.children[0].estimate.likely, 6.0);
}

#[test]
fn graph_without_child_nodes_never_calls_the_loader() {
    let plain = graph(child_graph());
    let expansion = expand(&plain, None, None, |_| -> Option<ChildPlan> {
        panic!("loader must not be called")
    });
    assert!(expansion.children.is_empty());
}

#[test]
fn unknown_child_line_is_an_unresolved_issue() {
    let expansion = expand(&graph(parent_graph()), None, None, |_| None);
    assert_eq!(
        expansion.issues,
        vec![ExpandIssue::Unresolved {
            id: "kid".to_string(),
            line: "child".to_string()
        }]
    );
}

#[test]
fn child_link_back_to_the_parent_line_is_a_cycle() {
    let looping = graph(json!({"deliverables": [
        {"id": "back", "owned_files": ["x"], "prerequisites": [],
         "metadata": {"child_plan": "parent"}}
    ]}));
    let expansion = expand(&graph(parent_graph()), Some("parent"), None, |_| {
        Some(ChildPlan {
            graph: looping.clone(),
            complete: HashSet::new(),
        })
    });
    assert!(expansion.issues.iter().any(
        |i| matches!(i, ExpandIssue::Cycle { lines } if lines == &["parent", "child", "parent"])
    ));
}

// ── PARENT_EDGE_NOT_CONTRACT ─────────────────────────────────────────────────

fn parent_edge_codes(v: Value) -> Vec<String> {
    parent_edge_findings(&graph(v))
        .into_iter()
        .map(|f| f.code)
        .collect()
}

#[test]
fn plain_edge_out_of_a_child_node_is_parent_edge_not_contract() {
    let codes = parent_edge_codes(json!({"deliverables": [
        {"id": "kid", "owned_files": ["a"], "prerequisites": [], "metadata": {"child_plan": "child"}},
        {"id": "next", "owned_files": ["b"], "prerequisites": [{"id": "kid", "consumes": "x"}]}
    ]}));
    assert_eq!(codes, ["PARENT_EDGE_NOT_CONTRACT"]);
}

#[test]
fn interface_edge_from_a_contract_into_a_child_node_is_allowed() {
    let codes = parent_edge_codes(json!({"deliverables": [
        {"id": "api", "owned_files": ["a"], "prerequisites": [], "metadata": {"contract": true}},
        {"id": "kid", "owned_files": ["b"], "metadata": {"child_plan": "child"},
         "prerequisites": [{"id": "api", "consumes": "the API", "kind": "interface"}]}
    ]}));
    assert!(codes.is_empty());
}

#[test]
fn fan_in_from_a_child_node_into_a_gate_is_allowed() {
    assert!(parent_edge_codes(parent_graph()).is_empty());
}

#[test]
fn fan_in_from_a_child_node_into_an_integration_deliverable_is_allowed() {
    let codes = parent_edge_codes(json!({"deliverables": [
        {"id": "kid", "owned_files": ["a"], "prerequisites": [], "metadata": {"child_plan": "child"}},
        {"id": "int", "owned_files": ["b"], "metadata": {"kind": "integration"},
         "prerequisites": [{"id": "kid", "consumes": "x"}]}
    ]}));
    assert!(codes.is_empty());
}

// ── MCP surface ──────────────────────────────────────────────────────────────

struct TempDb {
    path: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        Self {
            path: std::env::temp_dir().join(format!(
                "cpm-planner-child-plans-test-{}.db",
                uuid::Uuid::new_v4().simple()
            )),
        }
    }

    fn server(&self) -> PlanServer {
        let store = SqlitePlanStore::open(&self.path).expect("open store");
        PlanServer::new(Arc::new(BasicCpmPlanner::with_store(
            store,
            Arc::new(MemoryAuditSink::new()),
        )))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut p = self.path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(p));
        }
    }
}

fn call(name: &str, args: Value) -> CallToolRequestParams {
    let Value::Object(map) = args else {
        panic!("arguments must be an object")
    };
    let map: JsonObject = map;
    CallToolRequestParams::new(name.to_string()).with_arguments(map)
}

async fn ok(server: &PlanServer, name: &str, args: Value) -> Value {
    server
        .dispatch_call(call(name, args))
        .await
        .unwrap_or_else(|e| panic!("{name} failed: {}", e.message))
}

async fn err(server: &PlanServer, name: &str, args: Value) -> String {
    server
        .dispatch_call(call(name, args))
        .await
        .expect_err("call must fail")
        .message
        .to_string()
}

async fn submit_line(server: &PlanServer, name: &str, graph: Value) -> String {
    let resp = ok(
        server,
        TOOL_SUBMIT,
        json!({"graph": graph, "project": PROJECT, "name": name, "variant": "main"}),
    )
    .await;
    resp["plan_id"].as_str().expect("plan_id").to_string()
}

/// A stored `parent` line and `child` line; returns (parent, child) ids.
async fn parent_and_child(server: &PlanServer) -> (String, String) {
    let child = submit_line(server, "child", child_graph()).await;
    let parent = submit_line(server, "parent", parent_graph()).await;
    (parent, child)
}

async fn complete_child(server: &PlanServer, child: &str) {
    for id in ["c1", "c2"] {
        ok(
            server,
            TOOL_MARK_STATUS,
            json!({"plan_id": child, "deliverable_id": id, "caller_id": "w",
                   "status": {"status": "complete"}}),
        )
        .await;
    }
}

fn status_of(status: &Value, id: &str) -> Value {
    status["deliverables"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row[0] == id)
        .map(|row| row[1]["status"].clone())
        .expect("row present")
}

#[tokio::test]
async fn mark_status_on_a_child_node_is_child_plan_derived() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let message = err(
        &server,
        TOOL_MARK_STATUS,
        json!({"plan_id": parent, "deliverable_id": "kid", "caller_id": "w",
               "status": {"status": "complete"}}),
    )
    .await;
    assert!(message.starts_with("CHILD_PLAN_DERIVED"), "{message}");
}

#[tokio::test]
async fn accept_on_a_child_node_is_child_plan_derived() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let message = err(
        &server,
        TOOL_ACCEPT,
        json!({"plan_id": parent, "deliverable_id": "kid", "accepted_by": "owner",
               "evidence": "done"}),
    )
    .await;
    assert!(message.starts_with("CHILD_PLAN_DERIVED"), "{message}");
}

#[tokio::test]
async fn acquire_cohort_never_leases_a_child_node() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let cohort = ok(
        &server,
        TOOL_ACQUIRE_COHORT,
        json!({"plan_id": parent, "caller_id": "w", "max_count": 4, "ids": ["kid"]}),
    )
    .await;
    assert_eq!(cohort["blocked"][0]["id"], "kid");
}

#[tokio::test]
async fn status_reports_a_child_node_complete_once_its_line_is() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, child) = parent_and_child(&server).await;
    complete_child(&server, &child).await;
    let status = ok(&server, TOOL_STATUS, json!({"plan_id": parent})).await;
    assert_eq!(status_of(&status, "kid"), "complete");
}

#[tokio::test]
async fn status_keeps_a_child_node_open_while_its_line_has_work() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let status = ok(&server, TOOL_STATUS, json!({"plan_id": parent})).await;
    assert_ne!(status_of(&status, "kid"), "complete");
}

#[tokio::test]
async fn dependent_of_a_child_node_becomes_acceptable_after_the_child_line_completes() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, child) = parent_and_child(&server).await;
    complete_child(&server, &child).await;
    ok(
        &server,
        TOOL_ACCEPT,
        json!({"plan_id": parent, "deliverable_id": "ship", "accepted_by": "owner",
               "evidence": "child merged"}),
    )
    .await;
    let status = ok(&server, TOOL_STATUS, json!({"plan_id": parent})).await;
    assert_eq!(status["plan_complete"], true);
}

#[tokio::test]
async fn simulate_on_a_parent_uses_the_child_lines_makespan() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let result = ok(&server, TOOL_SIMULATE, json!({"plan_id": parent})).await;
    // kid = child makespan 4 h (2 + 2), then the 1 h gate.
    assert_eq!(result["critical_path_hours"], 5.0);
}

#[tokio::test]
async fn simulate_monte_carlo_samples_the_child_nodes_spread() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let result = ok(
        &server,
        TOOL_SIMULATE,
        json!({"plan_id": parent, "monte_carlo": {"iterations": 200}}),
    )
    .await;
    let sampled: Vec<&str> = result["scorecard"]["monte_carlo"]["sensitivity"]
        .as_array()
        .expect("sensitivity")
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(sampled.contains(&"kid"), "{sampled:?}");
}

#[tokio::test]
async fn schedule_on_a_parent_uses_the_child_lines_makespan() {
    let db = TempDb::new();
    let server = db.server();
    let (parent, _) = parent_and_child(&server).await;
    let schedule = ok(
        &server,
        TOOL_SCHEDULE,
        json!({"plan_id": parent, "capacities": {"dev": 1}}),
    )
    .await;
    assert_eq!(schedule["makespan"], 5.0);
}

#[tokio::test]
async fn schedule_on_a_parent_with_an_unknown_child_line_is_invalid_graph() {
    let db = TempDb::new();
    let server = db.server();
    let parent = submit_line(&server, "parent", parent_graph()).await;
    let message = err(
        &server,
        TOOL_SCHEDULE,
        json!({"plan_id": parent, "capacities": {"dev": 1}}),
    )
    .await;
    assert!(message.starts_with("INVALID_GRAPH"), "{message}");
}

#[tokio::test]
async fn lint_on_a_parent_sees_the_child_lines_files() {
    let db = TempDb::new();
    let server = db.server();
    submit_line(&server, "child", child_graph()).await;
    let parent = submit_line(
        &server,
        "parent",
        json!({"deliverables": [
            {"id": "kid", "owned_files": ["docs/kid.md"], "prerequisites": [],
             "metadata": {"child_plan": "child"}},
            {"id": "other", "owned_files": ["src/child_b.rs"], "prerequisites": []}
        ]}),
    )
    .await;
    let report = ok(&server, TOOL_LINT, json!({"plan_id": parent})).await;
    let codes: Vec<&str> = report["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(codes.contains(&"UNORDERED_FILE_OVERLAP"), "{codes:?}");
}
