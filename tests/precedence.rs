//! Precedence relationships (#160): `fs`, `ss`, `ff` and `sf` edges with
//! lags and leads across CPM, levelling, Monte Carlo and execution
//! readiness (`docs/precedence.md`).

use cpm_planner::BasicCpmPlanner;
use cpm_planner::calendar::{CalendarSpec, ScheduleCalendar};
use cpm_planner::monte_carlo::{MonteCarloRequest, monte_carlo};
use cpm_planner::plan::{
    AcceptRequest, AcquireRequest, CallerId, DeliverableStatus, MarkStatusRequest, PlanGraph,
    PlanId, ScheduleRow,
};
use cpm_planner::ports::Planner;
use cpm_planner::resource_schedule::{
    ResourceSchedule, ScheduleRequest, ScheduledRow, resource_schedule,
    resource_schedule_on_calendar,
};
use cpm_planner::schedule::{compute_cpm, schedule_rows};
use cpm_planner::time::UtcDateTime;
use serde_json::{Value, json};
use std::collections::BTreeMap;

// ── Fixtures ────────────────────────────────────────────────────────────────

fn graph(deliverables: Value) -> PlanGraph {
    serde_json::from_value(json!({ "deliverables": deliverables })).expect("graph")
}

fn work(id: &str, hours: f32, prereqs: Value) -> Value {
    json!({"id": id, "owned_files": [format!("{id}.md")], "prerequisites": prereqs,
           "estimated_effort_hours": hours, "metadata": {"owner": "agent"}})
}

/// `a` (4 h) then `b` (2 h) joined by one edge of `relation` and `lag`.
fn pair(relation: &str, lag: f32) -> PlanGraph {
    graph(json!([
        work("a", 4.0, json!([])),
        work(
            "b",
            2.0,
            json!([{"id": "a", "type": relation, "lag_hours": lag}])
        ),
    ]))
}

fn rows(g: &PlanGraph) -> Vec<ScheduleRow> {
    schedule_rows(g, &compute_cpm(g).expect("cpm"))
}

/// (es, ef, ls, lf, float) of `id`.
fn times(g: &PlanGraph, id: &str) -> (f32, f32, f32, f32, f32) {
    let r = rows(g).into_iter().find(|r| r.id == id).expect("row");
    (r.es, r.ef, r.ls, r.lf, r.float)
}

fn makespan(g: &PlanGraph) -> f32 {
    compute_cpm(g).expect("cpm").critical_path_duration
}

fn agents(units: u32) -> ScheduleRequest {
    ScheduleRequest {
        capacities: BTreeMap::from([("agent".to_string(), units), ("owner".to_string(), 1)]),
        resource_key: "owner".to_string(),
        project_buffer_pct: 25.0,
    }
}

fn levelled_row<'a>(s: &'a ResourceSchedule, id: &str) -> &'a ScheduledRow {
    s.rows.iter().find(|r| r.id == id).expect("row")
}

// ── CPM: each relationship on two nodes ─────────────────────────────────────

#[test]
fn fs_dependent_starts_when_the_prerequisite_finishes() {
    assert_eq!(times(&pair("fs", 0.0), "b"), (4.0, 6.0, 4.0, 6.0, 0.0));
}

#[test]
fn ss_dependent_starts_lag_after_the_prerequisite_starts() {
    assert_eq!(times(&pair("ss", 1.0), "b"), (1.0, 3.0, 2.0, 4.0, 1.0));
}

#[test]
fn ss_prerequisite_is_bounded_by_the_dependents_latest_start() {
    assert_eq!(times(&pair("ss", 1.0), "a"), (0.0, 4.0, 0.0, 4.0, 0.0));
}

#[test]
fn ff_dependent_finishes_lag_after_the_prerequisite_finishes() {
    assert_eq!(times(&pair("ff", 1.0), "b"), (3.0, 5.0, 3.0, 5.0, 0.0));
}

#[test]
fn ff_prerequisite_latest_finish_is_the_dependents_latest_finish_minus_lag() {
    assert_eq!(times(&pair("ff", 1.0), "a"), (0.0, 4.0, 0.0, 4.0, 0.0));
}

#[test]
fn sf_dependent_finishes_lag_after_the_prerequisite_starts() {
    assert_eq!(times(&pair("sf", 3.0), "b"), (1.0, 3.0, 2.0, 4.0, 1.0));
}

#[test]
fn sf_prerequisite_start_is_bounded_by_the_dependents_latest_finish() {
    assert_eq!(times(&pair("sf", 3.0), "a"), (0.0, 4.0, 0.0, 4.0, 0.0));
}

#[test]
fn lead_lets_the_dependent_start_before_the_prerequisite_finishes() {
    assert_eq!(times(&pair("fs", -1.0), "b"), (3.0, 5.0, 3.0, 5.0, 0.0));
}

#[test]
fn earliest_start_is_clamped_at_the_plan_start() {
    // `b` (5 h) need only finish after `a` (2 h): it cannot start at -3.
    let g = graph(json!([
        work("a", 2.0, json!([])),
        work("b", 5.0, json!([{"id": "a", "type": "ff"}])),
    ]));
    assert_eq!(times(&g, "b").0, 0.0);
}

#[test]
fn project_finish_covers_a_prerequisite_that_outlasts_its_ss_dependent() {
    // `a` (4 h) finishes after its only dependent `b` (ss, ends at 3).
    let finish = rows(&pair("ss", 1.0))
        .into_iter()
        .find(|r| r.id == "__finish__")
        .expect("finish row");
    assert_eq!(finish.es, 4.0);
}

#[test]
fn ss_chain_shortens_the_critical_path_against_fs() {
    let chain = |relation: &str| {
        graph(json!([
            work("a", 4.0, json!([])),
            work(
                "b",
                4.0,
                json!([{"id": "a", "type": relation, "lag_hours": 1.0}])
            ),
            work(
                "c",
                4.0,
                json!([{"id": "b", "type": relation, "lag_hours": 1.0}])
            ),
        ]))
    };
    assert_eq!(
        (makespan(&chain("ss")), makespan(&chain("fs"))),
        (6.0, 14.0)
    );
}

#[test]
fn ss_and_ff_on_one_pair_both_bind() {
    // Documentation tracking an implementation: starts 1 h after it starts
    // and finishes no earlier than 1 h after it finishes.
    let g = graph(json!([
        work("impl", 8.0, json!([])),
        work(
            "docs",
            2.0,
            json!([
                {"id": "impl", "type": "ss", "lag_hours": 1.0},
                {"id": "impl", "type": "ff", "lag_hours": 1.0}
            ])
        ),
    ]));
    assert_eq!(times(&g, "docs").0, 7.0);
}

#[test]
fn critical_path_follows_a_tight_ss_link() {
    let cpm = compute_cpm(&graph(json!([
        work("a", 2.0, json!([])),
        work(
            "b",
            6.0,
            json!([{"id": "a", "type": "ss", "lag_hours": 1.0}])
        ),
    ])))
    .expect("cpm");
    assert_eq!(cpm.critical_path, ["__start__", "a", "b", "__finish__"]);
}

// ── FS-only plans: unchanged ────────────────────────────────────────────────

/// Lags, a multi-pool claim, `wall_clock_only`, sampled estimates, an
/// unassigned deliverable and a milestone (as `tests/calendars.rs`).
fn legacy_fixture() -> PlanGraph {
    graph(json!([
        {"id": "design", "owned_files": ["a"], "prerequisites": [],
         "estimate": {"optimistic": 2.0, "likely": 3.5, "pessimistic": 9.0}, "metadata": {"owner": "agent"}},
        {"id": "build", "owned_files": ["b"], "prerequisites": [{"id": "design", "lag_hours": 1.5}],
         "estimated_effort_hours": 7.25, "metadata": {"owner": "agent"}},
        {"id": "docs", "owned_files": ["c"], "prerequisites": ["design"],
         "estimate": {"optimistic": 1.0, "likely": 2.0, "pessimistic": 6.0}, "metadata": {"owner": "agent"}},
        {"id": "pair", "owned_files": ["d"], "prerequisites": ["design"], "duration_hours": 2.5,
         "metadata": {"resources": {"agent": 1, "owner": 1}}},
        {"id": "soak", "owned_files": ["e"], "prerequisites": ["build"], "duration_hours": 4.0,
         "metadata": {"wall_clock_only": true}},
        {"id": "review", "owned_files": ["f"], "prerequisites": ["soak", "docs", "pair"],
         "estimated_effort_hours": 1.0, "metadata": {"owner": "owner"}},
        {"id": "loose", "owned_files": ["g"], "prerequisites": [], "estimated_effort_hours": 3.0},
        {"id": "ship", "owned_files": [], "prerequisites": ["review", "loose"], "milestone": true}
    ]))
}

#[test]
fn fs_only_schedule_rows_equal_the_output_before_relationships() {
    // (id, es, ef, ls, lf, float, critical), captured before #160.
    let pinned: Vec<(&str, f32, f32, f32, f32, f32, bool)> = vec![
        ("__start__", 0.0, 0.0, 0.0, 0.0, 0.0, true),
        ("design", 0.0, 3.5, 0.0, 3.5, 0.0, true),
        ("build", 5.0, 12.25, 5.0, 12.25, 0.0, true),
        ("docs", 3.5, 5.5, 14.25, 16.25, 10.75, false),
        ("pair", 3.5, 6.0, 13.75, 16.25, 10.25, false),
        ("soak", 12.25, 16.25, 12.25, 16.25, 0.0, true),
        ("review", 16.25, 17.25, 16.25, 17.25, 0.0, true),
        ("loose", 0.0, 3.0, 14.25, 17.25, 14.25, false),
        ("ship", 17.25, 17.25, 17.25, 17.25, 0.0, true),
        ("__finish__", 17.25, 17.25, 17.25, 17.25, 0.0, true),
    ];
    let actual: Vec<(String, f32, f32, f32, f32, f32, bool)> = rows(&legacy_fixture())
        .into_iter()
        .map(|r| (r.id, r.es, r.ef, r.ls, r.lf, r.float, r.critical))
        .collect();
    let expected: Vec<(String, f32, f32, f32, f32, f32, bool)> = pinned
        .into_iter()
        .map(|(id, es, ef, ls, lf, fl, c)| (id.to_string(), es, ef, ls, lf, fl, c))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn fs_only_critical_path_equals_the_output_before_relationships() {
    assert_eq!(
        compute_cpm(&legacy_fixture()).expect("cpm").critical_path,
        [
            "__start__",
            "design",
            "build",
            "soak",
            "review",
            "ship",
            "__finish__"
        ]
    );
}

#[test]
fn fs_only_monte_carlo_equals_the_output_before_relationships() {
    let mc = monte_carlo(
        &legacy_fixture(),
        &MonteCarloRequest {
            iterations: 300,
            seed: 9,
        },
    )
    .expect("monte carlo");
    let close = |a: f32, b: f32| (a - b).abs() <= 1e-6 * b.abs().max(1.0);
    assert!(close(mc.p50, 17.823_689) && close(mc.p80, 18.855_799) && close(mc.p95, 19.948_006));
}

// ── Levelling ───────────────────────────────────────────────────────────────

#[test]
fn levelling_starts_an_ss_dependent_lag_after_its_prerequisite_starts() {
    let s = resource_schedule(&pair("ss", 1.0), &agents(2)).expect("schedule");
    assert_eq!(levelled_row(&s, "b").start, 1.0);
}

#[test]
fn levelling_holds_an_ff_dependents_finish_after_its_prerequisite() {
    let s = resource_schedule(&pair("ff", 1.0), &agents(2)).expect("schedule");
    assert_eq!(
        (levelled_row(&s, "b").start, levelled_row(&s, "b").finish),
        (3.0, 5.0)
    );
}

#[test]
fn levelling_makespan_covers_an_ss_prerequisite_that_finishes_last() {
    let s = resource_schedule(&pair("ss", 1.0), &agents(2)).expect("schedule");
    assert_eq!(s.makespan, 4.0);
}

#[test]
fn levelled_driving_chain_walks_an_ss_link_to_its_prerequisite() {
    let g = graph(json!([
        work("a", 2.0, json!([])),
        work(
            "b",
            6.0,
            json!([{"id": "a", "type": "ss", "lag_hours": 1.0}])
        ),
    ]));
    let s = resource_schedule(&g, &agents(2)).expect("schedule");
    let ids: Vec<&str> = s.driving_chain.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
}

fn at(s: &str) -> UtcDateTime {
    s.parse().expect("rfc3339")
}

#[test]
fn calendar_ff_dependent_never_finishes_before_its_prerequisite() {
    // `impl` (24/7 agent) ends Saturday 00:00 local; the owner works
    // Monday to Friday, so `docs` cannot finish on Friday evening.
    let map = json!({
        "default": {"hours_per_day": 24, "workdays": ["mon","tue","wed","thu","fri","sat","sun"]},
        "owner": {"hours_per_day": 8, "day_start": "09:00",
                  "workdays": ["mon", "tue", "wed", "thu", "fri"], "utc_offset_minutes": -300}
    });
    let g = graph(json!([
        work("impl", 10.0, json!([])),
        {"id": "docs", "owned_files": ["docs.md"], "estimated_effort_hours": 2.0,
         "prerequisites": [{"id": "impl", "type": "ff"}], "metadata": {"owner": "owner"}},
    ]));
    let when = ScheduleCalendar::new(
        CalendarSpec::parse(&map).expect("calendar"),
        at("2026-11-13T19:00:00Z"),
    );
    let s = resource_schedule_on_calendar(&g, &agents(2), Some(&when)).expect("schedule");
    assert!(levelled_row(&s, "docs").finish >= levelled_row(&s, "impl").finish);
}

// ── Monte Carlo ─────────────────────────────────────────────────────────────

fn sampled(id: &str, prereqs: Value) -> Value {
    json!({"id": id, "owned_files": [format!("{id}.md")], "prerequisites": prereqs,
           "estimate": {"optimistic": 3.0, "likely": 4.0, "pessimistic": 8.0}})
}

fn sampled_chain(relation: &str) -> PlanGraph {
    graph(json!([
        sampled("a", json!([])),
        sampled(
            "b",
            json!([{"id": "a", "type": relation, "lag_hours": 1.0}])
        ),
        sampled(
            "c",
            json!([{"id": "b", "type": relation, "lag_hours": 1.0}])
        ),
    ]))
}

fn mc(g: &PlanGraph) -> cpm_planner::monte_carlo::MonteCarloSummary {
    monte_carlo(
        g,
        &MonteCarloRequest {
            iterations: 500,
            seed: 7,
        },
    )
    .expect("monte carlo")
}

#[test]
fn monte_carlo_deterministic_makespan_honours_ss_links() {
    assert_eq!(mc(&sampled_chain("ss")).deterministic_makespan, 6.0);
}

#[test]
fn monte_carlo_ss_chain_p95_beats_the_fs_chain_p50() {
    assert!(mc(&sampled_chain("ss")).p95 < mc(&sampled_chain("fs")).p50);
}

// ── Execution readiness ─────────────────────────────────────────────────────

fn caller(id: &str) -> CallerId {
    CallerId(id.to_string())
}

async fn submit(relation: &str) -> (BasicCpmPlanner, PlanId) {
    let planner = BasicCpmPlanner::new();
    let plan_id = planner
        .submit_plan(pair(relation, 1.0))
        .await
        .expect("submit");
    (planner, plan_id)
}

async fn status_of(planner: &BasicCpmPlanner, plan_id: &PlanId, id: &str) -> DeliverableStatus {
    planner
        .status(plan_id)
        .await
        .expect("status")
        .deliverables
        .iter()
        .find(|(d, _, _, _, _)| d == id)
        .map(|(_, s, _, _, _)| s.clone())
        .expect("row")
}

async fn acquire(planner: &BasicCpmPlanner, plan_id: &PlanId, max: usize) {
    planner
        .acquire_cohort(AcquireRequest::new(plan_id.clone(), caller("w"), max))
        .await
        .expect("acquire");
}

#[tokio::test]
async fn ss_dependent_is_pending_before_its_prerequisite_starts() {
    let (planner, plan_id) = submit("ss").await;
    assert_eq!(
        status_of(&planner, &plan_id, "b").await,
        DeliverableStatus::Pending
    );
}

#[tokio::test]
async fn ss_dependent_is_ready_once_its_prerequisite_is_in_progress() {
    let (planner, plan_id) = submit("ss").await;
    acquire(&planner, &plan_id, 1).await;
    assert_eq!(
        status_of(&planner, &plan_id, "b").await,
        DeliverableStatus::Ready
    );
}

#[tokio::test]
async fn ss_dependent_is_ready_after_a_lockless_in_progress_mark() {
    let (planner, plan_id) = submit("ss").await;
    planner
        .mark_status(MarkStatusRequest::new(
            plan_id.clone(),
            "a",
            caller("owner"),
            DeliverableStatus::InProgress,
        ))
        .await
        .expect("mark");
    assert_eq!(
        status_of(&planner, &plan_id, "b").await,
        DeliverableStatus::Ready
    );
}

#[tokio::test]
async fn ff_dependent_is_ready_at_submit() {
    let (planner, plan_id) = submit("ff").await;
    assert_eq!(
        status_of(&planner, &plan_id, "b").await,
        DeliverableStatus::Ready
    );
}

#[tokio::test]
async fn ff_dependent_completion_under_a_lease_is_refused_while_the_prerequisite_is_incomplete() {
    let (planner, plan_id) = submit("ff").await;
    acquire(&planner, &plan_id, 2).await;
    let err = planner
        .mark_status(MarkStatusRequest::new(
            plan_id.clone(),
            "b",
            caller("w"),
            DeliverableStatus::Complete,
        ))
        .await
        .expect_err("refused");
    assert!(
        err.to_string().starts_with("PREREQUISITES_INCOMPLETE"),
        "got: {err}"
    );
}

#[tokio::test]
async fn ff_dependent_accept_is_refused_while_the_prerequisite_is_incomplete() {
    let (planner, plan_id) = submit("ff").await;
    let err = planner
        .accept(AcceptRequest::new(plan_id.clone(), "b", "owner", "checked"))
        .await
        .expect_err("refused");
    assert!(
        err.to_string().starts_with("PREREQUISITES_INCOMPLETE"),
        "got: {err}"
    );
}

#[tokio::test]
async fn ff_dependent_completes_once_its_prerequisite_is_complete() {
    let (planner, plan_id) = submit("ff").await;
    acquire(&planner, &plan_id, 2).await;
    for id in ["a", "b"] {
        planner
            .mark_status(MarkStatusRequest::new(
                plan_id.clone(),
                id,
                caller("w"),
                DeliverableStatus::Complete,
            ))
            .await
            .expect("complete");
    }
    assert_eq!(
        status_of(&planner, &plan_id, "b").await,
        DeliverableStatus::Complete
    );
}
