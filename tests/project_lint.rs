//! Project-mode lint (#154): `plan.lint {project: true}` / `{lines: [...]}`
//! over every plan line's selected variant. The rules are tested on loaded
//! lines ([`lint_project`]); the tool surface over a file-backed store.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use cpm_planner::audit::MemoryAuditSink;
use cpm_planner::plan::{DeliverableStatus, PlanGraph};
use cpm_planner::project_lint::{ProjectLine, ProjectLintReport, lint_project};
use cpm_planner::server::{TOOL_LINT, TOOL_SUBMIT};
use cpm_planner::{BasicCpmPlanner, PlanServer, SqlitePlanStore};
use rmcp::model::{CallToolRequestParams, JsonObject};
use serde_json::{Value, json};

const PROJECT: &str = "proj";

// ── Fixtures ─────────────────────────────────────────────────────────────────

fn line(name: &str, deliverables: Value) -> ProjectLine {
    let graph: PlanGraph = serde_json::from_value(json!({ "deliverables": deliverables }))
        .expect("fixture graph decodes");
    ProjectLine {
        line: name.to_string(),
        variant: "main".to_string(),
        plan_id: None,
        graph,
        statuses: Some(HashMap::new()),
    }
}

fn with_status(mut l: ProjectLine, id: &str, status: DeliverableStatus) -> ProjectLine {
    l.statuses
        .get_or_insert_with(HashMap::new)
        .insert(id.to_string(), status);
    l
}

fn claim(id: &str, files: Value) -> Value {
    json!({"id": id, "owned_files": files, "prerequisites": []})
}

fn codes(report: &ProjectLintReport) -> Vec<&str> {
    report.findings.iter().map(|f| f.code.as_str()).collect()
}

fn finding<'a>(report: &'a ProjectLintReport, code: &str) -> &'a cpm_planner::lint::LintFinding {
    report
        .findings
        .iter()
        .find(|f| f.code == code)
        .unwrap_or_else(|| panic!("no {code} in {:?}", codes(report)))
}

// ── CROSS_LINE_FILE_OVERLAP ──────────────────────────────────────────────────

#[test]
fn exclusive_claim_on_a_file_another_line_claims_is_a_cross_line_overlap_error() {
    let report = lint_project(
        &[
            line(
                "admin",
                json!([claim("lane-4778", json!(["src/Audited.cs"]))]),
            ),
            line(
                "catalog",
                json!([claim(
                    "s2-b1",
                    json!([{"path": "src/Audited.cs", "mode": "append"}])
                )]),
            ),
        ],
        None,
    );
    assert_eq!(
        finding(&report, "CROSS_LINE_FILE_OVERLAP").severity,
        cpm_planner::lint::Severity::Error
    );
}

#[test]
fn cross_line_overlap_names_both_claimants() {
    let report = lint_project(
        &[
            line("a", json!([claim("x", json!(["f.rs"]))])),
            line("b", json!([claim("y", json!(["f.rs"]))])),
        ],
        None,
    );
    assert_eq!(
        finding(&report, "CROSS_LINE_FILE_OVERLAP").ids,
        ["a/x", "b/y"]
    );
}

#[test]
fn append_only_claims_across_lines_are_not_reported() {
    let report = lint_project(
        &[
            line(
                "a",
                json!([claim("x", json!([{"path": "f.rs", "mode": "append"}]))]),
            ),
            line(
                "b",
                json!([claim("y", json!([{"path": "f.rs", "mode": "append"}]))]),
            ),
        ],
        None,
    );
    assert!(report.findings.is_empty(), "{:?}", codes(&report));
}

#[test]
fn a_complete_deliverables_claim_is_not_a_cross_line_overlap() {
    let report = lint_project(
        &[
            with_status(
                line("a", json!([claim("x", json!(["f.rs"]))])),
                "x",
                DeliverableStatus::Complete,
            ),
            line("b", json!([claim("y", json!(["f.rs"]))])),
        ],
        None,
    );
    assert!(!codes(&report).contains(&"CROSS_LINE_FILE_OVERLAP"));
}

#[test]
fn a_parent_and_its_child_line_claiming_one_file_are_not_a_cross_line_overlap() {
    let report = lint_project(
        &[
            line(
                "parent",
                json!([
                    {"id": "kid", "owned_files": ["docs/kid.md"], "prerequisites": [],
                     "metadata": {"child_plan": "child"}},
                    {"id": "after", "owned_files": ["f.rs"],
                     "prerequisites": [{"id": "kid", "consumes": "child merged"}]}
                ]),
            ),
            line("child", json!([claim("c", json!(["f.rs"]))])),
        ],
        None,
    );
    assert!(!codes(&report).contains(&"CROSS_LINE_FILE_OVERLAP"));
}

// ── Other cross-line rules ───────────────────────────────────────────────────

#[test]
fn same_id_and_artifact_in_two_lines_is_a_cross_line_duplicate() {
    let dup = json!([{"id": "merge", "owned_files": ["m"], "prerequisites": [],
                      "metadata": {"artifact": "merged catalog"}}]);
    let report = lint_project(&[line("a", dup.clone()), line("b", dup)], None);
    assert_eq!(
        finding(&report, "CROSS_LINE_DUPLICATE").ids,
        ["a/merge", "b/merge"]
    );
}

#[test]
fn manual_deliverable_naming_another_line_is_a_cross_line_placeholder() {
    let report = lint_project(
        &[
            line(
                "workflow-catalog",
                json!([{"id": "ext-b3-sp-a", "owned_files": ["p"], "prerequisites": [],
                        "metadata": {"kind": "manual",
                                     "artifact": "all-remaining/wave-b3-sp-a landed"}}]),
            ),
            line(
                "all-remaining",
                json!([claim("wave-b3-sp-a", json!(["w"]))]),
            ),
        ],
        None,
    );
    assert_eq!(
        finding(&report, "CROSS_LINE_PLACEHOLDER").ids,
        ["workflow-catalog/ext-b3-sp-a"]
    );
}

#[test]
fn complete_merged_claim_while_the_named_line_has_a_pending_gate_is_a_status_contradiction() {
    let report = lint_project(
        &[
            with_status(
                line(
                    "all-remaining",
                    json!([claim("workflow-catalog-merged", json!(["m"]))]),
                ),
                "workflow-catalog-merged",
                DeliverableStatus::Complete,
            ),
            line(
                "workflow-catalog",
                json!([{"id": "gate-1", "owned_files": ["g"], "prerequisites": [],
                        "metadata": {"kind": "gate"}}]),
            ),
        ],
        None,
    );
    assert_eq!(
        finding(&report, "CROSS_LINE_STATUS_CONTRADICTION").ids,
        [
            "all-remaining/workflow-catalog-merged",
            "workflow-catalog/gate-1"
        ]
    );
}

#[test]
fn merged_claim_is_no_contradiction_once_the_named_lines_gate_is_complete() {
    let report = lint_project(
        &[
            with_status(
                line("a", json!([claim("b-merged", json!(["m"]))])),
                "b-merged",
                DeliverableStatus::Complete,
            ),
            with_status(
                line(
                    "b",
                    json!([{"id": "gate", "owned_files": ["g"], "prerequisites": [],
                            "metadata": {"kind": "gate"}}]),
                ),
                "gate",
                DeliverableStatus::Complete,
            ),
        ],
        None,
    );
    assert!(!codes(&report).contains(&"CROSS_LINE_STATUS_CONTRADICTION"));
}

#[test]
fn child_links_that_loop_across_lines_are_a_cycle_error() {
    let report = lint_project(
        &[
            line(
                "a",
                json!([{"id": "to-b", "owned_files": ["x"], "prerequisites": [],
                        "metadata": {"child_plan": "b"}}]),
            ),
            line(
                "b",
                json!([{"id": "to-a", "owned_files": ["y"], "prerequisites": [],
                        "metadata": {"child_plan": "a"}}]),
            ),
        ],
        None,
    );
    assert_eq!(finding(&report, "CYCLE").ids, ["a", "b", "a"]);
}

#[test]
fn focus_lines_limit_the_per_line_reports() {
    let report = lint_project(
        &[
            line("a", json!([claim("x", json!(["f"]))])),
            line("b", json!([claim("y", json!(["g"]))])),
        ],
        Some(&["b".to_string()]),
    );
    let names: Vec<&str> = report.lines.iter().map(|l| l.line.as_str()).collect();
    assert_eq!(names, ["b"]);
}

#[test]
fn a_cross_line_error_makes_the_project_unclean() {
    let report = lint_project(
        &[
            line("a", json!([claim("x", json!(["f.rs"]))])),
            line("b", json!([claim("y", json!(["f.rs"]))])),
        ],
        None,
    );
    assert!(!report.clean);
}

// ── MCP surface ──────────────────────────────────────────────────────────────

struct TempDb {
    path: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        Self {
            path: std::env::temp_dir().join(format!(
                "cpm-planner-project-lint-test-{}.db",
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

async fn submit_line(server: &PlanServer, name: &str, file: &str) {
    server
        .dispatch_call(call(
            TOOL_SUBMIT,
            json!({"project": PROJECT, "name": name, "variant": "main",
                   "graph": {"deliverables": [claim("work", json!([file]))]}}),
        ))
        .await
        .expect("plan.submit");
}

#[tokio::test]
async fn project_lint_reports_a_cross_line_overlap_between_stored_lines() {
    let db = TempDb::new();
    let server = db.server();
    submit_line(&server, "one", "shared.rs").await;
    submit_line(&server, "two", "shared.rs").await;
    let report = server
        .dispatch_call(call(
            TOOL_LINT,
            json!({"project": true, "project_key": PROJECT}),
        ))
        .await
        .expect("project lint");
    assert_eq!(report["findings"][0]["code"], "CROSS_LINE_FILE_OVERLAP");
}

#[tokio::test]
async fn project_lint_over_named_lines_reports_one_entry_per_line() {
    let db = TempDb::new();
    let server = db.server();
    submit_line(&server, "one", "a.rs").await;
    submit_line(&server, "two", "b.rs").await;
    let report = server
        .dispatch_call(call(
            TOOL_LINT,
            json!({"lines": ["two"], "project_key": PROJECT}),
        ))
        .await
        .expect("project lint");
    assert_eq!(report["lines"][0]["line"], "two");
}

#[tokio::test]
async fn project_lint_naming_an_unknown_line_is_invalid_params() {
    let db = TempDb::new();
    let server = db.server();
    submit_line(&server, "one", "a.rs").await;
    let err = server
        .dispatch_call(call(
            TOOL_LINT,
            json!({"lines": ["nope"], "project_key": PROJECT}),
        ))
        .await
        .expect_err("unknown line");
    assert!(err.message.contains("unknown plan line"), "{}", err.message);
}

#[tokio::test]
async fn project_lint_refuses_a_graph_selector() {
    let db = TempDb::new();
    let server = db.server();
    let err = server
        .dispatch_call(call(
            TOOL_LINT,
            json!({"project": true, "project_key": PROJECT, "plan_id": "p"}),
        ))
        .await
        .expect_err("project mode with plan_id");
    assert!(err.message.contains("invalid arguments"), "{}", err.message);
}
