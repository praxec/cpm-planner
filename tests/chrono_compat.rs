//! Date-text compatibility with the chrono era (#168).
//!
//! `generate_chrono_fixtures` (ignored) drove a store-backed planner through
//! the MCP server with an injected clock while chrono was still the time
//! crate, and wrote everything that prints a time under
//! `tests/fixtures/chrono/`: the SQLite database, a text dump of its tables,
//! every tool response, the audit events and a corpus of serde cases. The
//! other tests prove the current build reads and writes the same bytes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use cpm_planner::audit::{AuditEvent, MemoryAuditSink};
use cpm_planner::plan_store::SqlitePlanStore;
use cpm_planner::{BasicCpmPlanner, PlanServer};
use rmcp::model::{CallToolRequestParams, JsonObject};
use serde_json::{Value, json};

/// The instant type the planner's clock returns.
type Instant = DateTime<Utc>;

fn instant(text: &str) -> Instant {
    text.parse().expect("rfc3339 instant")
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chrono")
}

/// Instants whose sub-second parts cover none, milliseconds, microseconds
/// and nanoseconds; the planner clock steps through them.
const T_SYNC: &str = "2026-03-02T09:00:00Z";
const T_BASELINE: &str = "2026-03-02T09:00:00.250Z";
const T_ACQUIRE: &str = "2026-03-02T09:00:01.5Z";
const T_HEARTBEAT: &str = "2026-03-02T09:30:00.123456Z";
const T_COMPLETE: &str = "2026-03-02T10:15:42.123456789Z";
const T_ACQUIRE_DOCS: &str = "2026-03-02T10:20:00.000001Z";
const T_LAPSED: &str = "2026-03-02T10:30:00.000000001Z";
const T_ACQUIRE_POLISH: &str = "2026-03-02T10:31:00.999Z";
const T_FORCE: &str = "2026-03-02T10:32:00.000999Z";
const T_ACCEPT: &str = "2026-03-02T11:05:00.010203040Z";
const T_SNAPSHOT: &str = "2026-03-02T11:30:00Z";
const T_REVISE: &str = "2026-03-02T11:45:30.5Z";
const T_REFRESH: &str = "2026-03-02T12:34:56.789Z";
const T_READ: &str = "2026-03-02T13:00:00.000123Z";

/// A non-UTC input for every tool that takes a time.
const OFFSET_INPUT: &str = "2026-03-02T10:00:00+01:00";

/// Planner clock the scenario moves.
#[derive(Clone)]
struct Clock(Arc<Mutex<Instant>>);

impl Clock {
    fn new(at: &str) -> Self {
        Self(Arc::new(Mutex::new(instant(at))))
    }

    fn set(&self, at: &str) {
        *self.0.lock().expect("clock") = instant(at);
    }
}

struct Rig {
    server: PlanServer,
    clock: Clock,
    audit: Arc<MemoryAuditSink>,
}

fn open_rig(db: &Path, at: &str) -> Rig {
    let clock = Clock::new(at);
    let read = clock.0.clone();
    let audit = Arc::new(MemoryAuditSink::new());
    let store = SqlitePlanStore::open(db).expect("open store");
    let planner = BasicCpmPlanner::with_store_parts(
        store,
        audit.clone(),
        std::time::Duration::from_secs(3600),
        Arc::new(move || *read.lock().expect("clock")),
    );
    Rig {
        server: PlanServer::new(Arc::new(planner)),
        clock,
        audit,
    }
}

fn call_args(name: &str, args: Value) -> CallToolRequestParams {
    let Value::Object(map) = args else {
        panic!("call_args expects a JSON object")
    };
    let map: JsonObject = map;
    CallToolRequestParams::new(name.to_string()).with_arguments(map)
}

/// One recorded tool response.
struct Response {
    name: String,
    text: String,
}

struct Transcript {
    prefix: char,
    responses: Vec<Response>,
}

impl Transcript {
    fn new(prefix: char) -> Self {
        Self {
            prefix,
            responses: Vec::new(),
        }
    }

    fn push(&mut self, name: &str, value: &Value) {
        let text = serde_json::to_string_pretty(value).expect("response text") + "\n";
        let name = format!("{}{:02}-{name}", self.prefix, self.responses.len() + 1);
        self.responses.push(Response { name, text });
    }

    /// A call that must fail: its code, message and data are recorded.
    async fn call_err(&mut self, rig: &Rig, at: &str, name: &str, tool: &str, args: Value) {
        rig.clock.set(at);
        let e = rig
            .server
            .dispatch_call(call_args(tool, args))
            .await
            .expect_err("call should fail");
        let value = json!({ "code": e.code.0, "message": e.message, "data": e.data });
        self.push(name, &value);
    }

    async fn call(&mut self, rig: &Rig, at: &str, name: &str, tool: &str, args: Value) -> Value {
        rig.clock.set(at);
        let value = rig
            .server
            .dispatch_call(call_args(tool, args))
            .await
            .unwrap_or_else(|e| panic!("{name} ({tool}) failed: {}", e.message));
        self.push(name, &value);
        value
    }
}

fn identity(tree: &str) -> Value {
    json!({
        "schema_version": 1,
        "tree": tree,
        "dependency_lock": "sha256:lock",
        "toolchain": "rustc 1.89.0",
        "test_contract": "nextest:all-targets@sha256:tests",
        "environment": "linux-x86_64"
    })
}

fn record(scope: &str, tree: &str) -> Value {
    json!({
        "schema_version": 1,
        "scope": scope,
        "summary": format!("{scope} checks passed"),
        "identity": identity(tree)
    })
}

/// `impl` -> `regression` (a gate on candidate `impl`); `docs`, `polish`
/// (same thread as `impl`) and `signoff` (manual).
fn graph() -> Value {
    json!({
        "deliverables": [
            { "id": "impl", "owned_files": ["src/lib.rs"], "prerequisites": [],
              "estimated_effort_hours": 2.0, "metadata": { "thread": "core", "owner": "agent" } },
            { "id": "regression", "owned_files": [],
              "prerequisites": [{ "id": "impl", "consumes": "the integrated candidate" }],
              "estimated_effort_hours": 1.0,
              "metadata": { "kind": "gate", "evidence_scope": "gate", "candidate": "impl",
                            "owner": "owner" } },
            { "id": "docs", "owned_files": ["docs/guide.md"], "prerequisites": [],
              "estimated_effort_hours": 3.0, "metadata": { "owner": "agent" } },
            { "id": "polish", "owned_files": ["src/polish.rs"],
              "prerequisites": [{ "id": "impl", "consumes": "the implementation" }],
              "estimated_effort_hours": 1.5, "metadata": { "thread": "core", "owner": "agent" } },
            { "id": "signoff", "owned_files": [], "prerequisites": [],
              "estimated_effort_hours": 0.5,
              "metadata": { "kind": "manual", "evidence_scope": "manual_approval",
                            "owner": "owner" } }
        ],
        "max_chained_dispatch": null
    })
}

/// `graph` plus a `notes` deliverable after `docs`.
fn revised_graph() -> Value {
    let mut g = graph();
    g["deliverables"]
        .as_array_mut()
        .expect("deliverables")
        .push(json!({
            "id": "notes", "owned_files": ["docs/notes.md"],
            "prerequisites": [{ "id": "docs", "consumes": "the guide" }],
            "estimated_effort_hours": 1.0, "metadata": { "owner": "agent" }
        }));
    g
}

fn calendar() -> Value {
    json!({
        "default": { "hours_per_day": 24,
                     "workdays": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] },
        "owner": { "hours_per_day": 8, "day_start": "09:00",
                   "workdays": ["mon", "tue", "wed", "thu", "fri"],
                   "utc_offset_minutes": 60 }
    })
}

fn single_calendar() -> Value {
    json!({ "hours_per_day": 8, "day_start": "09:00",
            "workdays": ["mon", "tue", "wed", "thu", "fri"], "utc_offset_minutes": 60 })
}

fn capacities() -> Value {
    json!({ "agent": 2, "owner": 1 })
}

/// The write scenario: every operation that stamps a time. Returns the plan
/// id and the transcript.
async fn write_scenario(rig: &Rig) -> (String, Transcript) {
    let mut t = Transcript::new('w');
    let synced = t
        .call(
            rig,
            T_SYNC,
            "sync",
            "plan.sync",
            json!({ "graph": graph(), "project": "fixture", "name": "chrono", "variant": "main" }),
        )
        .await;
    let plan_id = synced["plan_id"].as_str().expect("plan_id").to_string();
    let p = || plan_id.clone();

    t.call(
        rig,
        T_BASELINE,
        "baseline",
        "plan.baseline",
        json!({ "plan_id": p(), "start": OFFSET_INPUT, "calendar": single_calendar(),
                "reason": "fixture baseline" }),
    )
    .await;
    t.call(
        rig,
        T_ACQUIRE,
        "acquire-impl",
        "plan.acquire_cohort",
        json!({ "plan_id": p(), "caller_id": "w1", "ids": ["impl"], "ttl_seconds": 3600 }),
    )
    .await;
    t.call(
        rig,
        T_HEARTBEAT,
        "heartbeat-impl",
        "plan.heartbeat",
        json!({ "plan_id": p(), "deliverable_id": "impl", "caller_id": "w1",
                "ttl_seconds": 3600 }),
    )
    .await;
    t.call(
        rig,
        T_COMPLETE,
        "mark-impl-complete",
        "plan.mark_status",
        json!({ "plan_id": p(), "deliverable_id": "impl", "caller_id": "w1",
                "status": { "status": "complete" }, "earned_pct": 100.0,
                "actual_effort_hours": 1.25, "evidence": record("focused", "git-tree:1111") }),
    )
    .await;
    t.call(
        rig,
        T_ACQUIRE_DOCS,
        "acquire-docs",
        "plan.acquire_cohort",
        json!({ "plan_id": p(), "caller_id": "w2", "ids": ["docs"], "ttl_seconds": 60 }),
    )
    .await;
    // The docs lease has lapsed by now: a heartbeat reports it, status
    // reaps it.
    t.call_err(
        rig,
        T_LAPSED,
        "heartbeat-docs-lapsed",
        "plan.heartbeat",
        json!({ "plan_id": p(), "deliverable_id": "docs", "caller_id": "w2" }),
    )
    .await;
    t.call(
        rig,
        T_LAPSED,
        "status-after-lapse",
        "plan.status",
        json!({ "plan_id": p() }),
    )
    .await;
    t.call(
        rig,
        T_ACQUIRE_POLISH,
        "acquire-polish",
        "plan.acquire_cohort",
        json!({ "plan_id": p(), "caller_id": "w1", "ids": ["polish"], "thread": "core",
                "ttl_seconds": 600 }),
    )
    .await;
    // A live lease: the markdown views and LOCK_NOT_HELD print its expiry.
    t.call(
        rig,
        T_ACQUIRE_POLISH,
        "overview-live-lease-markdown",
        "plan.overview",
        json!({ "plan_id": p(), "detail": "full", "format": "markdown" }),
    )
    .await;
    t.call(
        rig,
        T_ACQUIRE_POLISH,
        "overview-live-lease",
        "plan.overview",
        json!({ "plan_id": p(), "detail": "full" }),
    )
    .await;
    t.call(
        rig,
        T_ACQUIRE_POLISH,
        "explain-live-lease-markdown",
        "plan.explain",
        json!({ "plan_id": p(), "deliverable_id": "polish", "format": "markdown" }),
    )
    .await;
    t.call(
        rig,
        T_ACQUIRE_POLISH,
        "explain-live-lease",
        "plan.explain",
        json!({ "plan_id": p(), "deliverable_id": "polish" }),
    )
    .await;
    t.call_err(
        rig,
        T_ACQUIRE_POLISH,
        "mark-polish-held-by-other",
        "plan.mark_status",
        json!({ "plan_id": p(), "deliverable_id": "polish", "caller_id": "w2",
                "status": { "status": "complete" } }),
    )
    .await;
    t.call(
        rig,
        T_FORCE,
        "force-release-polish",
        "plan.force_release",
        json!({ "plan_id": p(), "deliverable_id": "polish", "reason": "fixture" }),
    )
    .await;
    t.call(
        rig,
        T_ACCEPT,
        "accept-regression",
        "plan.accept",
        json!({ "plan_id": p(), "deliverable_id": "regression", "accepted_by": "owner",
                "evidence": record("gate", "git-tree:1111") }),
    )
    .await;
    t.call(
        rig,
        T_SNAPSHOT,
        "snapshot-json",
        "plan.snapshot",
        json!({ "plan_id": p(), "as_of": OFFSET_INPUT }),
    )
    .await;
    t.call(
        rig,
        T_SNAPSHOT,
        "snapshot-markdown",
        "plan.snapshot",
        json!({ "plan_id": p(), "format": "markdown" }),
    )
    .await;
    t.call(
        rig,
        T_REVISE,
        "revise",
        "plan.revise",
        json!({ "plan_id": p(), "graph": revised_graph() }),
    )
    .await;
    t.call(
        rig,
        T_REFRESH,
        "refresh-evidence",
        "plan.refresh_evidence",
        json!({ "plan_id": p(), "deliverable_id": "impl", "caller_id": "w1",
                "action": "refresh", "evidence": record("focused", "git-tree:2222"),
                "reason": "rebuilt on a new tree" }),
    )
    .await;
    (plan_id, t)
}

/// Read-only tools over the stored plan; also run against the fixture
/// database by the compatibility tests.
async fn read_scenario(rig: &Rig, plan_id: &str) -> Transcript {
    let mut t = Transcript::new('r');
    let p = || plan_id.to_string();
    let reads = [
        ("status", "plan.status", json!({ "plan_id": p() })),
        ("get", "plan.get", json!({ "plan_id": p() })),
        ("ev", "plan.ev", json!({ "plan_id": p() })),
        (
            "ev-as-of-offset",
            "plan.ev",
            json!({ "plan_id": p(), "as_of": OFFSET_INPUT }),
        ),
        ("overview", "plan.overview", json!({ "plan_id": p() })),
        (
            "overview-full-markdown",
            "plan.overview",
            json!({ "plan_id": p(), "detail": "full", "format": "markdown",
                    "as_of": OFFSET_INPUT }),
        ),
        (
            "overview-evidence-target",
            "plan.overview",
            json!({ "plan_id": p(), "detail": "full",
                    "evidence_target": identity("git-tree:2222") }),
        ),
        ("explain", "plan.explain", json!({ "plan_id": p() })),
        (
            "explain-docs-markdown",
            "plan.explain",
            json!({ "plan_id": p(), "deliverable_id": "docs", "format": "markdown",
                    "as_of": OFFSET_INPUT }),
        ),
        (
            "explain-impl",
            "plan.explain",
            json!({ "plan_id": p(), "deliverable_id": "impl" }),
        ),
        (
            "schedule-calendar",
            "plan.schedule",
            json!({ "plan_id": p(), "capacities": capacities(), "resource_key": "owner",
                    "calendar": calendar(), "start": OFFSET_INPUT }),
        ),
        (
            "simulate-calendar",
            "plan.simulate",
            json!({ "plan_id": p(),
                    "schedule": { "capacities": capacities(), "resource_key": "owner" },
                    "calendar": calendar(), "start": OFFSET_INPUT }),
        ),
        (
            "crash-target-finish",
            "plan.crash",
            json!({ "plan_id": p(), "capacities": capacities(), "resource_key": "owner",
                    "calendars": calendar(), "start": OFFSET_INPUT,
                    "target_finish": "2026-03-04T18:30:00.5-05:00" }),
        ),
        ("list", "plan.list", json!({ "project": "fixture" })),
    ];
    for (name, tool, args) in reads {
        t.call(rig, T_READ, name, tool, args).await;
    }
    t
}

/// Audit events with their wall-clock fields pinned: ids and
/// `timestamp` (which comes from the real clock) are replaced so the
/// serialized form is reproducible; payload times come from the planner
/// clock.
fn pinned_audit(events: Vec<AuditEvent>) -> String {
    const STAMPS: [&str; 4] = [
        "2026-03-02T09:00:00Z",
        "2026-03-02T09:00:00.5Z",
        "2026-03-02T09:00:00.000250Z",
        "2026-03-02T09:00:00.000000250Z",
    ];
    let mut out = String::new();
    for (i, mut e) in events.into_iter().enumerate() {
        e.id = format!("evt_{i:04}");
        e.correlation_id = format!("cor_{i:04}");
        e.timestamp = instant(STAMPS[i % STAMPS.len()]);
        out.push_str(&serde_json::to_string(&e).expect("audit event"));
        out.push('\n');
    }
    out
}

/// Every row of every table, in a fixed order, as text.
fn dump_db(db: &Path) -> String {
    let conn = rusqlite::Connection::open(db).expect("open dump");
    let mut tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .expect("tables")
        .query_map([], |r| r.get(0))
        .expect("tables")
        .collect::<Result<_, _>>()
        .expect("tables");
    tables.sort();
    let mut out = String::new();
    for table in tables {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM \"{table}\""))
            .expect("select");
        let columns: Vec<String> = stmt.column_names().map(str::to_string).collect();
        let mut rows: Vec<String> = stmt
            .query_map([], |r| {
                let mut line = Vec::new();
                for (i, c) in columns.iter().enumerate() {
                    let v: rusqlite::types::Value = r.get(i)?;
                    let text = match v {
                        rusqlite::types::Value::Null => "NULL".to_string(),
                        rusqlite::types::Value::Integer(n) => n.to_string(),
                        rusqlite::types::Value::Real(f) => format!("{f:?}"),
                        rusqlite::types::Value::Text(s) => format!("{s:?}"),
                        rusqlite::types::Value::Blob(b) => format!("blob:{b:?}"),
                    };
                    line.push(format!("{c}={text}"));
                }
                Ok(line.join(" | "))
            })
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("rows");
        rows.sort();
        out.push_str(&format!("== {table}\n"));
        for row in rows {
            out.push_str(&row);
            out.push('\n');
        }
    }
    out
}

/// Replace the run's random plan id so two runs compare equal.
fn normalize(text: &str, plan_id: &str) -> String {
    text.replace(plan_id, "plan_FIXTURE")
}

/// Inputs to the timestamp deserializer: fractions, offsets and the
/// relaxed forms chrono accepted or refused.
const SERDE_INPUTS: &[&str] = &[
    "2026-03-02T09:00:00Z",
    "2026-03-02T09:00:00.0Z",
    "2026-03-02T09:00:00.000Z",
    "2026-03-02T09:00:00.000000000Z",
    "2026-03-02T09:00:00.5Z",
    "2026-03-02T09:00:00.25Z",
    "2026-03-02T09:00:00.123Z",
    "2026-03-02T09:00:00.1234Z",
    "2026-03-02T09:00:00.123456Z",
    "2026-03-02T09:00:00.1234567Z",
    "2026-03-02T09:00:00.123456789Z",
    "2026-03-02T09:00:00.1234567891Z",
    "2026-03-02T09:00:00.000000001Z",
    "2026-03-02T09:00:00.000001Z",
    "2026-03-02T09:00:00.001Z",
    "2026-03-02T09:00:00.100Z",
    "2026-03-02T09:00:00.120000Z",
    "2026-03-02T09:00:00.000100Z",
    "2026-03-02T09:00:00.Z",
    "2026-03-02T10:00:00+01:00",
    "2026-03-02T10:00:00.5+01:00",
    "2026-03-02T03:30:00-05:30",
    "2026-03-02T10:00:00+0100",
    "2026-03-02T10:00:00+01",
    "2026-03-02T10:00:00-00:00",
    "2026-03-02T10:00:00+00:00",
    "2026-03-02T10:00:00+23:59",
    "2026-03-02T10:00:00+24:00",
    "2026-03-02T10:00:00+01:60",
    "2026-03-02T10:00:00\u{2212}05:00",
    "2026-03-02T10:00:00+01 00",
    "2026-03-02T10:00:00+01::00",
    "2026-03-02t10:00:00z",
    "2026-03-02 10:00:00Z",
    "2026-03-02T10:00:00 Z",
    "2026-03-02T10:00:00UTC",
    "2026-03-02T10:00:00 utc",
    "2026-03-02T10:00:00GMT",
    " 2026-03-02T10:00:00Z",
    "2026-03-02T10:00:00Z ",
    "2026-03-02T10:00:00Z x",
    "2026-3-2T9:0:0Z",
    "2026 - 03 - 02T10 : 00 : 00 Z",
    "2026-03-02 T10:00:00Z",
    "2026-03-02T 10:00:00Z",
    "2026-03-02T10:00:00 .5Z",
    "2026-03-02T10:00:00.5 Z",
    "2026-06-30T23:59:60Z",
    "2026-03-02T10:00:60Z",
    "2026-03-02T10:00:60.5Z",
    "2026-03-02T10:00:61Z",
    "2026-03-02T24:00:00Z",
    "2026-03-02T10:60:00Z",
    "2026-02-29T00:00:00Z",
    "2024-02-29T00:00:00Z",
    "2026-02-30T00:00:00Z",
    "2026-13-01T00:00:00Z",
    "2026-00-01T00:00:00Z",
    "2026-03-00T00:00:00Z",
    "0000-01-01T00:00:00Z",
    "0001-01-01T00:00:00Z",
    "9999-12-31T23:59:59.999999999Z",
    "9999-12-31T23:59:59-01:00",
    "0000-01-01T00:00:00+01:00",
    "+2026-03-02T10:00:00Z",
    "+10000-01-01T00:00:00Z",
    "-0001-01-01T00:00:00Z",
    "20260-03-02T10:00:00Z",
    "2026-03-02T09:00Z",
    "2026-03-02",
    "2026-03-02T09:00:00",
    "2026-03-02T09:00:00+01:00[Europe/Paris]",
    "2026-03-02T09:00:00,5Z",
    "",
    "now",
    "2026-03-02x",
    "2026-03-02T",
    "2026-03-02T10:00:00.",
    "2026-03-02T10:00:00+0",
    "2026-03-02T10:00:00+ab:00",
    "2026-03-02T10:00:00+01:ab",
    "2026-03-02T10:00:00+01:6",
    "2026-03-02T10:00:00+01:7x",
    "2026-03-02T10:00:00 UTCx",
    "2026-03-02T10:00:00-",
    "99999999999999999999-01-01T00:00:00Z",
    "+99999999999999999999-01-01T00:00:00Z",
    "+3000000000-01-01T00:00:00Z",
    "+262144-01-01T00:00:00Z",
    "-262144-01-01T00:00:00Z",
    "2026-03-02T10:00:00\u{3000}Z",
    "2026-03-02T10:00:00+99:00",
    "2026-03-02T10:00:00-23:59",
];

/// For each input: chrono's serde result, or `null` when it refused it,
/// with `to_rfc3339`, `Display` and the microsecond timestamp.
fn chrono_serde_cases() -> String {
    let inputs = SERDE_INPUTS.iter().map(|s| json!(s)).chain([
        json!(5),
        json!(null),
        json!(true),
        json!({}),
        json!(["x"]),
    ]);
    let cases: Vec<Value> = inputs
        .map(|input| {
            let parsed: Result<Instant, _> = serde_json::from_value(input.clone());
            match parsed {
                Ok(t) => json!({
                    "input": input,
                    "serde": serde_json::to_value(t).expect("serialize"),
                    "rfc3339": t.to_rfc3339(),
                    "display": t.to_string(),
                    "debug": format!("{t:?}"),
                    "micros": t.timestamp_micros(),
                }),
                Err(e) => json!({ "input": input, "serde": null, "error": e.to_string() }),
            }
        })
        .collect();
    serde_json::to_string_pretty(&cases).expect("cases") + "\n"
}

fn write(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("fixture dir");
    }
    std::fs::write(path, text).expect("write fixture");
}

/// Run once on the chrono build to (re)write `tests/fixtures/chrono/`.
#[tokio::test]
#[ignore = "writes the chrono-era fixtures; run once on the chrono build"]
async fn generate_chrono_fixtures() {
    let dir = fixture_dir();
    let tmp = tempfile::tempdir().expect("tempdir");
    let db = tmp.path().join("planner.sqlite3");

    let rig = open_rig(&db, T_SYNC);
    let (plan_id, writes) = write_scenario(&rig).await;
    let reads = read_scenario(&rig, &plan_id).await;
    let audit = pinned_audit(rig.audit.snapshot());
    drop(rig);

    let _ = std::fs::remove_dir_all(&dir);
    for r in writes.responses.iter().chain(reads.responses.iter()) {
        write(
            &dir.join("responses").join(format!("{}.json", r.name)),
            &normalize(&r.text, &plan_id),
        );
    }
    write(&dir.join("audit.jsonl"), &normalize(&audit, &plan_id));
    write(
        &dir.join("db_dump.txt"),
        &normalize(&dump_db(&db), &plan_id),
    );
    write(&dir.join("serde_cases.json"), &chrono_serde_cases());

    // A clean single-file copy of the store (no WAL) and the reads it
    // answers when reopened, keyed by its real plan id.
    let conn = rusqlite::Connection::open(&db).expect("open store copy");
    let fixture_db = dir.join("planner.sqlite");
    conn.execute("VACUUM INTO ?1", [fixture_db.to_str().expect("utf-8 path")])
        .expect("vacuum into fixture");
    drop(conn);
    write(&dir.join("plan_id.txt"), &format!("{plan_id}\n"));

    let reopened = tmp.path().join("reopened.sqlite3");
    std::fs::copy(&fixture_db, &reopened).expect("copy fixture db");
    let rig = open_rig(&reopened, T_READ);
    let reads = read_scenario(&rig, &plan_id).await;
    for r in reads.responses {
        write(
            &dir.join("db_reads").join(format!("{}.json", r.name)),
            &r.text,
        );
    }
}
