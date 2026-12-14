//! The evidence lifecycle of a Complete deliverable (#143, docs/evidence.md
//! "Refreshing and invalidating evidence"): `plan.refresh_evidence` refresh
//! and invalidate, append-only history, idempotent retries, compare-and-set,
//! stale consumers, the truthful accept-on-Complete outcome and actionable
//! `LOCK_NOT_HELD`.
//!
//! The synthetic plan `candidate-refresh-demo`: `build-candidate` (work)
//! -> `verify-candidate` (a gate whose `metadata.candidate` is
//! `build-candidate`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpm_planner::BasicCpmPlanner;
use cpm_planner::evidence::{
    EvidenceRecord, Identity, IdentityField, Scope, StoredEvidence, Verdict, record_digest,
};
use cpm_planner::plan::{
    AcceptRequest, AcquireRequest, CallerId, Deliverable, DeliverableStatus, HeartbeatRequest,
    MarkStatusRequest, PlanGraph, PlanId, RefreshEvidenceRequest, RefreshOutcome, SyncRequest,
};
use cpm_planner::ports::Planner;
use cpm_planner::time::{SignedDuration, UtcDateTime};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const BUILD: &str = "build-candidate";
const VERIFY: &str = "verify-candidate";

fn deliverable(id: &str, files: &[&str], prereqs: &[&str], metadata: Value) -> Deliverable {
    Deliverable {
        id: id.into(),
        owned_files: files.iter().map(|f| (*f).into()).collect(),
        prerequisites: prereqs.iter().map(|p| (*p).into()).collect(),
        estimated_effort_hours: Some(1.0),
        duration_hours: None,
        estimate: None,
        metadata,
        milestone: false,
        earning_rule: None,
    }
}

fn demo_graph() -> PlanGraph {
    PlanGraph {
        deliverables: vec![
            deliverable(
                BUILD,
                &["src/build.rs"],
                &[],
                json!({"artifact": "candidate"}),
            ),
            deliverable(
                VERIFY,
                &[],
                &[BUILD],
                json!({"artifact": "verified candidate", "kind": "gate",
                       "evidence_scope": "gate", "candidate": BUILD}),
            ),
        ],
        max_chained_dispatch: None,
    }
}

fn identity(tree: &str) -> Identity {
    Identity::new()
        .with(IdentityField::Tree, tree)
        .with(IdentityField::DependencyLock, "sha256:lock")
        .with(IdentityField::Toolchain, "rustc 1.89.0")
        .with(IdentityField::TestContract, "nextest:all@v1")
        .with(IdentityField::Environment, "linux-x86_64")
}

fn record(scope: Scope, tree: &str) -> EvidenceRecord {
    EvidenceRecord::new(scope, format!("{scope} green on {tree}")).with_identity(identity(tree))
}

const A: &str = "git-tree:1111";
const B: &str = "git-tree:2222";
const C: &str = "git-tree:3333";

fn worker() -> CallerId {
    CallerId("w1".into())
}

/// A planner whose clock the test moves.
struct Clock(Arc<Mutex<UtcDateTime>>);

impl Clock {
    fn advance(&self, seconds: i64) {
        let mut now = self.0.lock().unwrap();
        *now += SignedDuration::from_secs(seconds);
    }
}

async fn demo() -> (BasicCpmPlanner, PlanId, Clock) {
    let now = Arc::new(Mutex::new(
        UtcDateTime::from_ymd_hms(2026, 12, 1, 9, 0, 0).unwrap(),
    ));
    let read = Arc::clone(&now);
    let planner = BasicCpmPlanner::new().with_clock(Arc::new(move || *read.lock().unwrap()));
    let outcome = planner
        .sync_plan(SyncRequest::new(
            "demo",
            "candidate-refresh-demo",
            "main",
            demo_graph(),
        ))
        .await
        .unwrap();
    (planner, outcome.plan_id, Clock(now))
}

/// `build-candidate` leased and completed with focused evidence on `A`.
async fn built() -> (BasicCpmPlanner, PlanId, Clock) {
    let (planner, plan_id, clock) = demo().await;
    planner
        .acquire_cohort(AcquireRequest::new(plan_id.clone(), worker(), 1))
        .await
        .unwrap();
    planner
        .mark_status(
            MarkStatusRequest::new(
                plan_id.clone(),
                BUILD,
                worker(),
                DeliverableStatus::Complete,
            )
            .with_evidence(record(Scope::Focused, A)),
        )
        .await
        .unwrap();
    (planner, plan_id, clock)
}

/// `built`, then `verify-candidate` accepted with gate evidence on `A`.
async fn verified() -> (BasicCpmPlanner, PlanId) {
    let (planner, plan_id, _) = built().await;
    planner
        .accept(AcceptRequest::new(
            plan_id.clone(),
            VERIFY,
            "ci",
            record(Scope::Gate, A),
        ))
        .await
        .unwrap();
    (planner, plan_id)
}

fn refresh(plan_id: &PlanId, id: &str, scope: Scope, tree: &str) -> RefreshEvidenceRequest {
    RefreshEvidenceRequest::refresh(
        plan_id.clone(),
        id,
        worker(),
        record(scope, tree),
        "reverified",
    )
}

fn invalidate(plan_id: &PlanId) -> RefreshEvidenceRequest {
    RefreshEvidenceRequest::invalidate(plan_id.clone(), BUILD, worker(), "flaky build host")
}

/// `verified`, then `build-candidate` refreshed to `B`.
async fn refreshed() -> (BasicCpmPlanner, PlanId, RefreshOutcome) {
    let (planner, plan_id) = verified().await;
    let outcome = planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, B))
        .await
        .unwrap();
    (planner, plan_id, outcome)
}

fn digest(scope: Scope, tree: &str) -> String {
    record_digest(&record(scope, tree))
}

async fn entries(planner: &BasicCpmPlanner, plan_id: &PlanId, id: &str) -> Vec<StoredEvidence> {
    planner
        .evidence(plan_id)
        .await
        .unwrap()
        .remove(id)
        .unwrap_or_default()
}

async fn verdict(planner: &BasicCpmPlanner, plan_id: &PlanId, id: &str) -> Verdict {
    planner
        .evidence_status(plan_id, None)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.deliverable_id == id)
        .unwrap()
        .verdict
}

fn code_of(err: impl std::fmt::Display) -> String {
    err.to_string()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_string()
}

// ---------------------------------------------------------------------------
// Refresh: A is replaced by B under an unchanged contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_refresh_reports_the_new_identity_as_latest() {
    let (_, _, outcome) = refreshed().await;
    assert_eq!(outcome.latest_identity, Some(digest(Scope::Focused, B)));
}

#[tokio::test]
async fn a_refresh_reports_the_replaced_identity_as_previous() {
    let (_, _, outcome) = refreshed().await;
    assert_eq!(outcome.previous_identity, Some(digest(Scope::Focused, A)));
}

#[tokio::test]
async fn a_refresh_says_it_changed_and_recorded_evidence() {
    let (_, _, outcome) = refreshed().await;
    assert_eq!((outcome.changed, outcome.evidence_recorded), (true, true));
}

#[tokio::test]
async fn a_refresh_leaves_the_deliverable_complete() {
    let (planner, plan_id, _) = refreshed().await;
    let status = planner.status(&plan_id).await.unwrap();
    let row = status.deliverables.iter().find(|r| r.0 == BUILD).unwrap();
    assert_eq!(row.1, DeliverableStatus::Complete);
}

#[tokio::test]
async fn a_refresh_keeps_the_earlier_record() {
    let (planner, plan_id, _) = refreshed().await;
    let first = entries(&planner, &plan_id, BUILD).await[0].clone();
    assert_eq!(
        first.as_record().unwrap().identity.as_ref().unwrap().tree,
        Some(A.to_string())
    );
}

#[tokio::test]
async fn a_refreshed_record_links_its_predecessor_and_reason() {
    let (planner, plan_id, _) = refreshed().await;
    let stored = entries(&planner, &plan_id, BUILD).await[1]
        .as_record()
        .unwrap()
        .clone();
    assert_eq!(
        (stored.previous_identity, stored.reason),
        (
            Some(digest(Scope::Focused, A)),
            Some("reverified".to_string())
        )
    );
}

#[tokio::test]
async fn a_refreshed_record_is_marked_as_a_refresh() {
    let (planner, plan_id, _) = refreshed().await;
    let stored = entries(&planner, &plan_id, BUILD).await[1].clone();
    assert_eq!(
        serde_json::to_value(stored).unwrap()["via"],
        json!("refresh")
    );
}

// ---------------------------------------------------------------------------
// Downstream: the gate compares B and is named as a consumer to re-run
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_refresh_names_the_gate_that_must_be_rerun() {
    let (_, _, outcome) = refreshed().await;
    assert_eq!(outcome.stale_consumers, vec![VERIFY.to_string()]);
}

#[tokio::test]
async fn a_refresh_points_the_next_action_at_the_stale_gate() {
    let (_, _, outcome) = refreshed().await;
    let next = outcome.next_action.unwrap();
    assert_eq!(
        (next.tool.as_str(), next.arguments["deliverable_id"].clone()),
        ("plan.refresh_evidence", json!(VERIFY))
    );
}

#[tokio::test]
async fn the_next_action_carries_the_new_candidate_identity() {
    let (_, _, outcome) = refreshed().await;
    let next = outcome.next_action.unwrap();
    assert_eq!(next.arguments["evidence"]["identity"]["tree"], json!(B));
}

#[tokio::test]
async fn the_gate_reads_stale_after_its_candidate_is_refreshed() {
    let (planner, plan_id, _) = refreshed().await;
    assert_eq!(verdict(&planner, &plan_id, VERIFY).await, Verdict::Stale);
}

#[tokio::test]
async fn the_gate_refreshes_against_the_new_candidate() {
    let (planner, plan_id, _) = refreshed().await;
    let outcome = planner
        .refresh_evidence(refresh(&plan_id, VERIFY, Scope::Gate, B))
        .await
        .unwrap();
    assert!(outcome.changed);
}

#[tokio::test]
async fn the_gate_refreshed_against_b_leaves_no_stale_consumer() {
    let (planner, plan_id, _) = refreshed().await;
    planner
        .refresh_evidence(refresh(&plan_id, VERIFY, Scope::Gate, B))
        .await
        .unwrap();
    assert_eq!(verdict(&planner, &plan_id, VERIFY).await, Verdict::Current);
}

#[tokio::test]
async fn a_gate_refresh_on_the_old_candidate_is_stale() {
    let (planner, plan_id, _) = refreshed().await;
    let err = planner
        .refresh_evidence(refresh(&plan_id, VERIFY, Scope::Gate, A))
        .await
        .unwrap_err();
    assert_eq!(code_of(err), "EVIDENCE_STALE");
}

#[tokio::test]
async fn an_open_gate_accepts_only_the_refreshed_candidate() {
    let (planner, plan_id, _) = built().await;
    planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, B))
        .await
        .unwrap();
    let err = planner
        .accept(AcceptRequest::new(
            plan_id.clone(),
            VERIFY,
            "ci",
            record(Scope::Gate, A),
        ))
        .await
        .unwrap_err();
    assert_eq!(code_of(err), "EVIDENCE_STALE");
}

// ---------------------------------------------------------------------------
// Idempotent retry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn retrying_an_identical_refresh_is_a_no_op() {
    let (planner, plan_id, _) = refreshed().await;
    let again = planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, B))
        .await
        .unwrap();
    assert_eq!((again.changed, again.evidence_recorded), (false, false));
}

#[tokio::test]
async fn retrying_an_identical_refresh_stores_nothing() {
    let (planner, plan_id, _) = refreshed().await;
    planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, B))
        .await
        .unwrap();
    assert_eq!(entries(&planner, &plan_id, BUILD).await.len(), 2);
}

#[tokio::test]
async fn a_retry_with_the_cas_value_it_won_with_is_still_a_no_op() {
    let (planner, plan_id, _) = refreshed().await;
    let again = planner
        .refresh_evidence(
            refresh(&plan_id, BUILD, Scope::Focused, B).expected_latest(digest(Scope::Focused, A)),
        )
        .await
        .unwrap();
    assert!(!again.changed);
}

// ---------------------------------------------------------------------------
// Compare-and-set: one of two competing refreshes wins
// ---------------------------------------------------------------------------

async fn competing() -> (
    Result<RefreshOutcome, cpm_planner::plan::PlannerError>,
    Result<RefreshOutcome, cpm_planner::plan::PlannerError>,
) {
    let (planner, plan_id) = verified().await;
    let seen = digest(Scope::Focused, A);
    let first = planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, B).expected_latest(seen.clone()))
        .await;
    let second = planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, C).expected_latest(seen))
        .await;
    (first, second)
}

#[tokio::test]
async fn the_first_of_two_competing_refreshes_wins() {
    let (first, _) = competing().await;
    assert!(first.unwrap().changed);
}

#[tokio::test]
async fn the_loser_of_two_competing_refreshes_gets_evidence_conflict() {
    let (_, second) = competing().await;
    assert_eq!(code_of(second.unwrap_err()), "EVIDENCE_CONFLICT");
}

#[tokio::test]
async fn evidence_conflict_names_the_winning_identity() {
    let (_, second) = competing().await;
    assert!(second.unwrap_err().to_string().contains(&format!(
        "expected_latest: \"{}\"",
        digest(Scope::Focused, B)
    )));
}

// ---------------------------------------------------------------------------
// Invalidation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_invalidation_keeps_the_invalidated_record() {
    let (planner, plan_id) = verified().await;
    planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    let stored = entries(&planner, &plan_id, BUILD).await;
    assert_eq!(
        (
            stored.len(),
            stored[0].as_record().unwrap().identity.clone()
        ),
        (2, Some(identity(A)))
    );
}

#[tokio::test]
async fn an_invalidation_leaves_no_latest_identity() {
    let (planner, plan_id) = verified().await;
    let outcome = planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    assert_eq!(outcome.latest_identity, None);
}

#[tokio::test]
async fn an_invalidation_names_the_gate_built_on_it() {
    let (planner, plan_id) = verified().await;
    let outcome = planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    assert_eq!(outcome.stale_consumers, vec![VERIFY.to_string()]);
}

#[tokio::test]
async fn an_invalidation_points_at_a_refresh() {
    let (planner, plan_id) = verified().await;
    let outcome = planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    let next = outcome.next_action.unwrap();
    assert_eq!(
        (next.tool.as_str(), next.arguments["action"].clone()),
        ("plan.refresh_evidence", json!("refresh"))
    );
}

#[tokio::test]
async fn an_invalidated_candidate_reads_stale() {
    let (planner, plan_id) = verified().await;
    planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    assert_eq!(verdict(&planner, &plan_id, BUILD).await, Verdict::Stale);
}

#[tokio::test]
async fn an_invalidated_candidate_blocks_its_gate_from_closing() {
    let (planner, plan_id, _) = built().await;
    planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    let err = planner
        .accept(AcceptRequest::new(
            plan_id.clone(),
            VERIFY,
            "ci",
            record(Scope::Gate, A),
        ))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("on: invalidated"));
}

#[tokio::test]
async fn a_refresh_after_an_invalidation_unblocks_the_gate() {
    let (planner, plan_id, _) = built().await;
    planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, B))
        .await
        .unwrap();
    let accepted = planner
        .accept(AcceptRequest::new(
            plan_id.clone(),
            VERIFY,
            "ci",
            record(Scope::Gate, B),
        ))
        .await;
    assert!(accepted.is_ok());
}

#[tokio::test]
async fn a_refresh_to_the_same_identity_after_an_invalidation_is_recorded() {
    let (planner, plan_id) = verified().await;
    planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    let outcome = planner
        .refresh_evidence(refresh(&plan_id, BUILD, Scope::Focused, A).expected_latest("none"))
        .await
        .unwrap();
    assert!(outcome.changed);
}

#[tokio::test]
async fn invalidating_twice_is_a_no_op() {
    let (planner, plan_id) = verified().await;
    planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    let again = planner
        .refresh_evidence(invalidate(&plan_id))
        .await
        .unwrap();
    assert!(!again.changed);
}

// ---------------------------------------------------------------------------
// Refused calls
// ---------------------------------------------------------------------------

#[tokio::test]
async fn refreshing_a_deliverable_that_is_not_complete_is_invalid_value() {
    let (planner, plan_id, _) = built().await;
    let err = planner
        .refresh_evidence(refresh(&plan_id, VERIFY, Scope::Gate, A))
        .await
        .unwrap_err();
    assert_eq!(code_of(err), "INVALID_VALUE");
}

#[tokio::test]
async fn a_refresh_with_a_note_is_invalid_evidence() {
    let (planner, plan_id) = verified().await;
    let err = planner
        .refresh_evidence(RefreshEvidenceRequest::refresh(
            plan_id.clone(),
            BUILD,
            worker(),
            "rebuilt",
            "reverified",
        ))
        .await
        .unwrap_err();
    assert_eq!(code_of(err), "INVALID_EVIDENCE");
}

#[tokio::test]
async fn a_refresh_with_a_blank_reason_is_invalid_value() {
    let (planner, plan_id) = verified().await;
    let mut request = refresh(&plan_id, BUILD, Scope::Focused, B);
    request.reason = "  ".to_string();
    let err = planner.refresh_evidence(request).await.unwrap_err();
    assert_eq!(code_of(err), "INVALID_VALUE");
}

#[tokio::test]
async fn an_invalidation_carrying_evidence_is_invalid_evidence() {
    let (planner, plan_id) = verified().await;
    let mut request = invalidate(&plan_id);
    request.evidence = Some(record(Scope::Focused, B).into());
    let err = planner.refresh_evidence(request).await.unwrap_err();
    assert_eq!(code_of(err), "INVALID_EVIDENCE");
}

// ---------------------------------------------------------------------------
// plan.accept on a Complete deliverable: truthful no-op
// ---------------------------------------------------------------------------

async fn accept_b_on_complete_build() -> cpm_planner::plan::AcceptOutcome {
    let (planner, plan_id) = verified().await;
    planner
        .accept_with_outcome(AcceptRequest::new(
            plan_id.clone(),
            BUILD,
            "owner",
            record(Scope::Focused, B),
        ))
        .await
        .unwrap()
}

#[tokio::test]
async fn accepting_a_complete_deliverable_records_no_evidence() {
    let outcome = accept_b_on_complete_build().await;
    assert_eq!((outcome.changed, outcome.evidence_recorded), (false, false));
}

#[tokio::test]
async fn accepting_a_complete_deliverable_keeps_the_stored_identity() {
    let outcome = accept_b_on_complete_build().await;
    assert_eq!(outcome.latest_identity, Some(digest(Scope::Focused, A)));
}

#[tokio::test]
async fn accepting_a_complete_deliverable_with_new_evidence_names_a_refresh() {
    let outcome = accept_b_on_complete_build().await;
    assert_eq!(
        outcome.next_action.map(|n| n.tool),
        Some("plan.refresh_evidence".to_string())
    );
}

#[tokio::test]
async fn accepting_a_complete_deliverable_with_its_own_evidence_names_nothing() {
    let (planner, plan_id) = verified().await;
    let outcome = planner
        .accept_with_outcome(AcceptRequest::new(
            plan_id.clone(),
            BUILD,
            "owner",
            record(Scope::Focused, A),
        ))
        .await
        .unwrap();
    assert_eq!(outcome.next_action, None);
}

#[tokio::test]
async fn the_refresh_an_accept_names_records_the_evidence() {
    let (planner, plan_id) = verified().await;
    let outcome = planner
        .accept_with_outcome(AcceptRequest::new(
            plan_id.clone(),
            BUILD,
            "owner",
            record(Scope::Focused, B),
        ))
        .await
        .unwrap();
    let args = outcome.next_action.unwrap().arguments;
    let refreshed = planner
        .refresh_evidence(
            RefreshEvidenceRequest::refresh(
                plan_id.clone(),
                args["deliverable_id"].as_str().unwrap(),
                CallerId(args["caller_id"].as_str().unwrap().to_string()),
                cpm_planner::evidence::Evidence::from_json(args["evidence"].clone()).unwrap(),
                "reverified",
            )
            .expected_latest(args["expected_latest"].as_str().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(refreshed.latest_identity, Some(digest(Scope::Focused, B)));
}

#[tokio::test]
async fn accepting_an_open_deliverable_reports_the_change() {
    let (planner, plan_id, _) = built().await;
    let outcome = planner
        .accept_with_outcome(AcceptRequest::new(
            plan_id.clone(),
            VERIFY,
            "ci",
            record(Scope::Gate, A),
        ))
        .await
        .unwrap();
    assert_eq!((outcome.changed, outcome.evidence_recorded), (true, true));
}

// ---------------------------------------------------------------------------
// LOCK_NOT_HELD: no lease, another caller's lease, an expired lease
// ---------------------------------------------------------------------------

async fn reopen_complete_build() -> String {
    let (planner, plan_id) = verified().await;
    planner
        .mark_status(MarkStatusRequest::new(
            plan_id.clone(),
            BUILD,
            worker(),
            DeliverableStatus::InProgress,
        ))
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test]
async fn reopening_a_complete_deliverable_reports_no_lease() {
    let message = reopen_complete_build().await;
    assert!(message.contains("(no_lease"), "{message}");
}

#[tokio::test]
async fn reopening_a_complete_deliverable_names_plan_refresh_evidence() {
    let message = reopen_complete_build().await;
    assert!(message.contains("plan.refresh_evidence"), "{message}");
}

/// `w1` leases `build-candidate` for 60 s; `w2` marks it after `seconds`.
async fn mark_by_another(seconds: i64) -> (BasicCpmPlanner, PlanId, String) {
    let (planner, plan_id, clock) = demo().await;
    planner
        .acquire_cohort(
            AcquireRequest::new(plan_id.clone(), worker(), 1).with_ttl(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    clock.advance(seconds);
    let message = planner
        .mark_status(MarkStatusRequest::new(
            plan_id.clone(),
            BUILD,
            CallerId("w2".into()),
            DeliverableStatus::Complete,
        ))
        .await
        .unwrap_err()
        .to_string();
    (planner, plan_id, message)
}

#[tokio::test]
async fn a_live_lease_of_another_caller_is_held_by_other() {
    let (_, _, message) = mark_by_another(10).await;
    assert!(message.contains("(held_by_other: w1 holds it"), "{message}");
}

#[tokio::test]
async fn a_live_lease_of_another_caller_names_force_release() {
    let (_, _, message) = mark_by_another(10).await;
    assert!(message.contains("plan.force_release"), "{message}");
}

#[tokio::test]
async fn a_lapsed_lease_of_another_caller_is_expired() {
    let (_, _, message) = mark_by_another(120).await;
    assert!(message.contains("(expired: w1's lease lapsed"), "{message}");
}

#[tokio::test]
async fn a_lapsed_lease_of_another_caller_names_acquire_cohort() {
    let (_, _, message) = mark_by_another(120).await;
    assert!(message.contains("plan.acquire_cohort"), "{message}");
}

#[tokio::test]
async fn the_next_action_for_a_lapsed_lease_leases_the_deliverable() {
    let (planner, plan_id, _) = mark_by_another(120).await;
    let cohort = planner
        .acquire_cohort(
            AcquireRequest::new(plan_id.clone(), CallerId("w2".into()), 1)
                .with_ids(vec![BUILD.to_string()]),
        )
        .await
        .unwrap();
    assert_eq!(cohort.rows.len(), 1);
}

#[tokio::test]
async fn a_heartbeat_without_a_lease_reports_no_lease() {
    let (planner, plan_id, _) = demo().await;
    let message = planner
        .heartbeat(HeartbeatRequest::new(plan_id.clone(), BUILD, worker()))
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("(no_lease"), "{message}");
}
