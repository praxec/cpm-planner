//! The `risk` argument of `plan.simulate`, `plan.compare` and
//! `plan.optimize` through the MCP server (docs/risk.md): the scorecard's
//! `risk` object, validation, and recommended actions.

use std::sync::Arc;

use cpm_planner::{BasicCpmPlanner, PlanServer};
use rmcp::model::{CallToolRequestParams, JsonObject};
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

async fn call(server: &PlanServer, name: &str, args: Value) -> Value {
    server
        .dispatch_call(call_args(name, args))
        .await
        .unwrap_or_else(|e| panic!("{name} failed: {}", e.message))
}

async fn call_err(server: &PlanServer, name: &str, args: Value) -> rmcp::ErrorData {
    server
        .dispatch_call(call_args(name, args))
        .await
        .expect_err("call should fail")
}

fn d(id: &str, prereqs: &[&str], hours: f32) -> Value {
    let prereqs: Vec<Value> = prereqs
        .iter()
        .map(|p| json!({ "id": p, "consumes": format!("{p} output") }))
        .collect();
    json!({ "id": id, "owned_files": [format!("src/{id}.rs")], "prerequisites": prereqs,
            "estimated_effort_hours": hours, "metadata": { "artifact": format!("{id}.rs") } })
}

/// `a -> b -> c` is critical (12 h); `d` (10 h) has 2 h float; milestone
/// `ship` follows both. Bands C, C, C, G: criticality (12 + 1) / 16.
fn fragile() -> Value {
    json!({ "deliverables": [
        d("a", &[], 4.0),
        d("b", &["a"], 4.0),
        d("c", &["b"], 4.0),
        d("d", &[], 10.0),
        { "id": "ship", "owned_files": [], "milestone": true, "metadata": {},
          "prerequisites": [{ "id": "c", "consumes": "c.rs" }, { "id": "d", "consumes": "d.rs" }] }
    ]})
}

#[tokio::test]
async fn simulate_reports_the_risk_object_without_actions_by_default() {
    let resp = call(&server(), "plan.simulate", json!({ "graph": fragile() })).await;
    let risk = &resp["scorecard"]["risk"];
    assert_eq!(
        risk["counts"]["n"], 4,
        "milestone ship is not counted: {risk}"
    );
    assert_eq!(risk["counts"]["critical"], 3);
    assert_eq!(risk["counts"]["green"], 1);
    assert_eq!(risk["criticality"], json!(13.0 / 16.0));
    assert_eq!(resp["scorecard"]["criticality_risk"], json!(13.0 / 16.0));
    assert_eq!(risk["risk_band"], "high_risk");
    assert_eq!(resp["scorecard"]["risk_band"], "high_risk");
    assert!(risk.get("actions").is_none(), "{risk}");
}

#[tokio::test]
async fn simulate_with_actions_recommends_decompression() {
    let resp = call(
        &server(),
        "plan.simulate",
        json!({ "graph": fragile(), "risk": { "actions": true } }),
    )
    .await;
    let actions = resp["scorecard"]["risk"]["actions"]
        .as_array()
        .expect("actions");
    let decompress = actions
        .iter()
        .find(|a| a["kind"] == "decompress")
        .expect("decompress action");
    let hours = decompress["decompress_hours"].as_f64().expect("hours");
    assert!(hours > 0.0, "{decompress}");
    assert!(
        decompress["projected"]["criticality"]
            .as_f64()
            .expect("projected")
            <= 0.5,
        "{decompress}"
    );
    assert_eq!(decompress["ids"], json!(["a", "b", "c"]));
}

#[tokio::test]
async fn simulate_takes_absolute_bands_and_a_headline() {
    let resp = call(
        &server(),
        "plan.simulate",
        json!({ "graph": fragile(), "risk": {
            "bands": { "mode": "absolute", "red_max_hours": 4, "yellow_max_hours": 8 },
            "headline": "fibonacci"
        } }),
    )
    .await;
    let risk = &resp["scorecard"]["risk"];
    // d's 2 h float is red under a 4 h cut-off.
    assert_eq!(risk["counts"]["red"], 1, "{risk}");
    assert_eq!(risk["headline"], "fibonacci");
    assert_eq!(risk["bands"]["mode"], "absolute");
}

#[tokio::test]
async fn invalid_risk_is_invalid_value() {
    let server = server();
    for (risk, needle) in [
        (
            json!({ "thresholds": { "low": 0.6, "target": 0.5 } }),
            "INVALID_VALUE: risk.thresholds",
        ),
        (
            json!({ "bands": { "mode": "absolute", "red_max_hours": 8, "yellow_max_hours": 4 } }),
            "INVALID_VALUE: risk.bands",
        ),
        (
            json!({ "thresholds": { "outlier_sigma": 0 } }),
            "INVALID_VALUE: risk.thresholds.outlier_sigma",
        ),
    ] {
        for tool in ["plan.simulate", "plan.optimize"] {
            let err = call_err(&server, tool, json!({ "graph": fragile(), "risk": risk })).await;
            assert!(
                err.message.contains(needle),
                "{tool} {risk}: {}",
                err.message
            );
        }
    }
}

#[tokio::test]
async fn unknown_risk_fields_are_rejected() {
    let err = call_err(
        &server(),
        "plan.simulate",
        json!({ "graph": fragile(), "risk": { "action": true } }),
    )
    .await;
    assert!(err.message.contains("action"), "{}", err.message);
}

#[tokio::test]
async fn optimize_carries_risk_only_when_asked() {
    let server = server();
    let plain = call(&server, "plan.optimize", json!({ "graph": fragile() })).await;
    assert!(plain.get("risk").is_none(), "{plain}");
    let with = call(
        &server,
        "plan.optimize",
        json!({ "graph": fragile(), "risk": { "actions": true } }),
    )
    .await;
    assert_eq!(with["risk"]["risk_band"], "high_risk", "{with}");
    assert!(with["risk"]["actions"].is_array());
}

#[tokio::test]
async fn compare_applies_risk_to_every_scorecard() {
    let server = server();
    let mut alt = fragile();
    alt["deliverables"][3]["estimated_effort_hours"] = json!(9.0);
    for (variant, graph) in [("main", fragile()), ("alt", alt)] {
        call(
            &server,
            "plan.sync",
            json!({ "name": "risk", "project": "p", "variant": variant, "graph": graph }),
        )
        .await;
    }
    let resp = call(
        &server,
        "plan.compare",
        json!({ "plan": "risk", "project": "p", "risk": { "headline": "activity" } }),
    )
    .await;
    let variants = resp["variants"].as_array().expect("variants");
    assert_eq!(variants.len(), 2, "{resp}");
    for v in variants {
        assert_eq!(v["scorecard"]["risk"]["headline"], "activity", "{v}");
    }
}
