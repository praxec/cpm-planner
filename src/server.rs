// SPEC §33 PA4 — MCP server façade for `BasicCpmPlanner`.
//
// Production-code lint surface (consistent with the rest of the workspace —
// `#![cfg_attr(not(test), warn(clippy::unwrap_used))]` is declared at the
// crate root in `lib.rs`).

//! MCP tool surface for the open-source CPM planner.
//!
//! [`PlanServer`] wraps an `Arc<BasicCpmPlanner>` and exposes the
//! [`Planner`] trait methods plus the read-only analysis and portfolio tools
//! as MCP tools so any MCP-speaking agent
//! (Claude Code, Cursor, custom orchestrator, or the §33 LLM executor)
//! can drive the planner over the standard MCP protocol.
//!
//! # Tool surface
//!
//! | Tool name                | Trait method                  |
//! |--------------------------|-------------------------------|
//! | `plan.submit`            | [`Planner::submit_plan`] / [`Planner::sync_plan`] |
//! | `plan.acquire_cohort`    | [`Planner::acquire_cohort`]   |
//! | `plan.heartbeat`         | [`Planner::heartbeat`]        |
//! | `plan.mark_status`       | [`Planner::mark_status`]      |
//! | `plan.status`            | [`Planner::status`]           |
//! | `plan.get`               | [`Planner::get_plan`]         |
//! | `plan.force_release`     | [`Planner::force_release`]    |
//! | `plan.accept`            | [`Planner::accept`]           |
//! | `plan.lint`              | [`crate::lint::lint`]         |
//! | `plan.schedule`          | [`crate::resource_schedule::resource_schedule`] |
//! | `plan.simulate`          | [`crate::simulate::simulate`] |
//! | `plan.release.compile`   | [`crate::release_dag::compile`] |
//! | `plan.release.diff`      | [`crate::release_dag::diff`] |
//! | `plan.sync`              | [`Planner::sync_plan`]        |
//! | `plan.list`              | [`Planner::list_plans`]       |
//! | `plan.export`            | [`Planner::export_plan`]      |
//! | `plan.revise`            | [`Planner::revise_plan`]      |
//! | `plan.fork`              | [`Planner::fork_plan`]        |
//! | `plan.select`            | [`Planner::select_variant`]   |
//! | `plan.archive`           | [`Planner::archive`]          |
//! | `plan.compare`           | [`Planner::compare_plans`]    |
//! | `plan.baseline`          | [`Planner::baseline`]         |
//! | `plan.ev`                | [`Planner::ev`]               |
//! | `plan.snapshot`          | [`Planner::snapshot`]         |
//! | `plan.review`            | [`crate::review::review`]     |
//! | `plan.overview`          | [`crate::overview::overview`] |
//! | `plan.explain`           | [`crate::explain::explain`]   |
//! | `plan.optimize`          | [`crate::optimize::optimize`] |
//! | `plan.refresh_evidence`  | [`Planner::refresh_evidence`] |
//! | `plan.crash`             | [`crate::crash::crash`]       |
//!
//! # Plan review
//!
//! `plan.review`'s judge is fixed when the server is built:
//! [`PlanServer::with_llm_config`] takes the result of
//! [`LlmConfig::from_env`] (read once, at startup) and
//! [`PlanServer::with_judge`] injects any [`JudgmentModel`] (tests). With no
//! key, or an unusable configuration, the server still starts and the tool
//! reports `review_unavailable` with a reason naming the setting. Each
//! review runs on the blocking pool (it simulates the plan once per
//! proposal) and records a `plan.review` audit event carrying the
//! `prompt_hash`, model, endpoint host, status and question count — never
//! the key or the prompt.
//!
//! # Error mapping
//!
//! [`PlannerError`] variants are surfaced as MCP `internal_error`
//! responses whose `message` is the variant's `Display` output. The
//! variant prefixes (`LOCK_HELD:`, `LOCK_NOT_HELD:`, `LOCK_EXPIRED:`,
//! `OVERLAP_DETECTED:`, `MISSING_PREREQUISITE:`, `PLAN_NOT_FOUND:`,
//! `DELIVERABLE_NOT_FOUND:`, `LAPSE_LIMIT:`, `PREREQUISITES_INCOMPLETE:`, `INVALID_GRAPH:`,
//! `INVALID_CAPACITIES:`, `VARIANT_NOT_SELECTED:`, `ARCHIVE_REFUSED:`,
//! `INVALID_PATH:`, `INVALID_ACTUALS:`, `INVALID_VALUE:`, `INVALID_EVIDENCE:`,
//! `EVIDENCE_SCOPE_MISMATCH:`, `EVIDENCE_REQUIRED:`, `EVIDENCE_STALE:`,
//! `EVIDENCE_CONFLICT:`, `NOT_BASELINED:`, `BACKEND_ERROR:`) are
//! stable machine-parseable signals — see `core::plan` for the contract.
//! Malformed arguments yield `invalid_params` with the serde error.
//!
//! # Testing pattern
//!
//! [`PlanServer::dispatch_call`] is the transport-free entry point used
//! by integration tests, mirroring the pattern in
//! `praxec-mcp-server`. The `ServerHandler::call_tool` impl is a
//! thin wrapper that wraps the result in `CallToolResult::structured`.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use crate::audit::AuditEvent;
use crate::calendar::{CalendarArgError, CalendarSpec, ScheduleCalendar};
use crate::compare::{CompareRequest, CompareWeights};
use crate::earned_value::{
    BaselineCalendar, BaselineRequest, BaselineTaken, ScheduleKind, SnapshotFormat, SnapshotRequest,
};
use crate::edits::GraphEdit;
use crate::evidence::{Evidence, Identity};
use crate::explain::ExplainRequest;
use crate::lint::{LintFinding, Severity};
use crate::llm::command::{CommandJudge, ReviewProvider};
use crate::llm::jev::JevJudge;
use crate::llm::{ConfigError, JudgmentModel, LlmConfig};
use crate::monte_carlo::MonteCarloRequest;
use crate::optimize::OptimizeRequest;
use crate::overview::{Detail, OverviewFilter, OverviewOptions, OverviewRequest};
use crate::plan::{
    AcceptRequest, AcquireRequest, CallerId, Cohort, ComparePlansRequest, DeliverableStatus,
    ForceReleaseRequest, ForkRequest, HeartbeatRequest, MarkStatusRequest, PlanDefinition,
    PlanGraph, PlanId, PlanRef, PlanStatus, PlannerError, ReviseRequest, SyncRequest,
};
use crate::ports::Planner;
use crate::project::ProjectRoot;
use crate::resource_schedule::{ScheduleRequest, resource_schedule_on_calendar};
use crate::review::{Judge, ReviewReport, ReviewRequest, ReviewScope};
use crate::risk_report::RiskRequest;
use crate::simulate::SimulateRequest;
use crate::time::UtcDateTime;
use rmcp::ErrorData as McpError;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation,
    InitializeRequestParams, InitializeResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext, RoleServer};
use rmcp::transport::stdio;
use rmcp::{ServerHandler, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::BasicCpmPlanner;

/// SPEC §33 PA4 — tool names. Dot notation `plan.<verb>` matches the
/// convention used elsewhere in the workspace (`praxec.query`,
/// `praxec.command`).
pub const TOOL_SUBMIT: &str = "plan.submit";
pub const TOOL_ACQUIRE_COHORT: &str = "plan.acquire_cohort";
pub const TOOL_HEARTBEAT: &str = "plan.heartbeat";
pub const TOOL_MARK_STATUS: &str = "plan.mark_status";
pub const TOOL_STATUS: &str = "plan.status";
pub const TOOL_GET: &str = "plan.get";
pub const TOOL_FORCE_RELEASE: &str = "plan.force_release";
pub const TOOL_ACCEPT: &str = "plan.accept";
pub const TOOL_LINT: &str = "plan.lint";
pub const TOOL_SCHEDULE: &str = "plan.schedule";
pub const TOOL_SIMULATE: &str = "plan.simulate";
pub const TOOL_RELEASE_COMPILE: &str = "plan.release.compile";
pub const TOOL_RELEASE_DIFF: &str = "plan.release.diff";
pub const TOOL_SYNC: &str = "plan.sync";
pub const TOOL_LIST: &str = "plan.list";
pub const TOOL_EXPORT: &str = "plan.export";
pub const TOOL_REVISE: &str = "plan.revise";
pub const TOOL_FORK: &str = "plan.fork";
pub const TOOL_SELECT: &str = "plan.select";
pub const TOOL_ARCHIVE: &str = "plan.archive";
pub const TOOL_COMPARE: &str = "plan.compare";
pub const TOOL_BASELINE: &str = "plan.baseline";
pub const TOOL_EV: &str = "plan.ev";
pub const TOOL_SNAPSHOT: &str = "plan.snapshot";
pub const TOOL_REVIEW: &str = "plan.review";
pub const TOOL_OVERVIEW: &str = "plan.overview";
pub const TOOL_EXPLAIN: &str = "plan.explain";
pub const TOOL_OPTIMIZE: &str = "plan.optimize";
pub const TOOL_REFRESH_EVIDENCE: &str = "plan.refresh_evidence";
pub const TOOL_CRASH: &str = "plan.crash";

/// Most `plan.review` calls running at once; further calls wait for a slot.
/// Each review is one billed OpenRouter request plus up to 65 simulates.
pub const MAX_CONCURRENT_REVIEWS: usize = 2;

/// All MCP tool names exposed by [`PlanServer`], in declaration order.
pub const PLAN_TOOL_NAMES: &[&str] = &[
    TOOL_RELEASE_COMPILE,
    TOOL_RELEASE_DIFF,
    TOOL_SUBMIT,
    TOOL_ACQUIRE_COHORT,
    TOOL_HEARTBEAT,
    TOOL_MARK_STATUS,
    TOOL_STATUS,
    TOOL_GET,
    TOOL_FORCE_RELEASE,
    TOOL_ACCEPT,
    TOOL_LINT,
    TOOL_SCHEDULE,
    TOOL_SIMULATE,
    TOOL_SYNC,
    TOOL_LIST,
    TOOL_EXPORT,
    TOOL_REVISE,
    TOOL_FORK,
    TOOL_SELECT,
    TOOL_ARCHIVE,
    TOOL_COMPARE,
    TOOL_BASELINE,
    TOOL_EV,
    TOOL_SNAPSHOT,
    TOOL_REVIEW,
    TOOL_OVERVIEW,
    TOOL_EXPLAIN,
    TOOL_OPTIMIZE,
    TOOL_REFRESH_EVIDENCE,
    TOOL_CRASH,
];

// ---------------------------------------------------------------------------
// Per-tool argument structs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseCompileArgs {
    workflow: crate::release_dag::ReleaseWorkflow,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseDiffArgs {
    workflow: crate::release_dag::ReleaseWorkflow,
    graph: PlanGraph,
}

// `deny_unknown_fields` on every wire-arg struct: unknown keys are a caller
// bug, not something to ignore. Fail-fast surfaces typos/drift at the
// `parse_args` boundary instead of silently dropping them.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitArgs {
    graph: PlanGraph,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    variant: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcquireCohortArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    caller_id: String,
    /// Defaults to the number of `ids`, else 1.
    #[serde(default)]
    max_count: Option<usize>,
    #[serde(default)]
    ids: Option<Vec<String>>,
    #[serde(default)]
    filter: Option<AcquireFilter>,
    #[serde(default)]
    ttl_seconds: Option<u64>,
    #[serde(default)]
    thread: Option<String>,
    #[serde(default)]
    affinity_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcquireFilter {
    #[serde(default)]
    metadata: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    deliverable_id: String,
    accepted_by: String,
    evidence: EvidenceArg,
    #[serde(default)]
    override_lock: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeartbeatArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    deliverable_id: String,
    caller_id: String,
    #[serde(default)]
    ttl_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkStatusArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    deliverable_id: String,
    caller_id: String,
    status: DeliverableStatus,
    /// Any JSON number, so negative, fractional or out-of-range values get
    /// `INVALID_ACTUALS`, not a parse error.
    #[serde(default)]
    earned_pct: Option<f64>,
    #[serde(default)]
    actual_effort_hours: Option<f64>,
    #[serde(default)]
    evidence: Option<EvidenceArg>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshEvidenceArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    #[serde(alias = "id")]
    deliverable_id: String,
    caller_id: String,
    action: crate::plan::RefreshAction,
    #[serde(default)]
    evidence: Option<EvidenceArg>,
    reason: String,
    #[serde(default)]
    expected_latest: Option<String>,
}

/// The `evidence` argument of `plan.mark_status` and `plan.accept`: a note
/// or an evidence record object. Any other JSON type stays an argument
/// parsing error (`invalid_params`), as it was when the field was a string;
/// the record itself is checked by [`Evidence::from_json`]
/// (`INVALID_EVIDENCE`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum EvidenceArg {
    Note(String),
    Record(serde_json::Map<String, Value>),
}

impl EvidenceArg {
    fn into_evidence(self) -> Result<Evidence, McpError> {
        let value = match self {
            Self::Note(note) => Value::String(note),
            Self::Record(record) => Value::Object(record),
        };
        Evidence::from_json(value).map_err(planner_error_to_mcp)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForceReleaseArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    deliverable_id: String,
    reason: String,
    #[serde(default)]
    reset_counters: bool,
}

/// Shared by `plan.lint`: exactly one of an inline `graph`, a stored
/// `plan_id`, or a plan-file `path` must be supplied.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphOrPlanIdArgs {
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    /// Raise the strict lint rules (`docs/lint.md`); `CPM_STRICT_LINT=1`
    /// does the same.
    #[serde(default)]
    strict: bool,
}

/// `plan.schedule`: the graph/plan selector plus the leveling inputs
/// (`capacities` required; `resource_key` and `project_buffer_pct` defaulted
/// exactly as [`ScheduleRequest`] is).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleToolArgs {
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    plan_id: Option<String>,
    capacities: std::collections::BTreeMap<String, u32>,
    #[serde(default = "crate::resource_schedule::default_resource_key")]
    resource_key: String,
    #[serde(default = "crate::resource_schedule::default_buffer_pct")]
    project_buffer_pct: f32,
    /// One calendar or a per-resource map ([`CalendarSpec::parse`]); places
    /// the schedule on the resource clock.
    #[serde(default)]
    calendar: Option<Value>,
    /// Plan start for a calendar placement; defaults to the planner clock.
    #[serde(default)]
    start: Option<UtcDateTime>,
    /// Threshold of the `near_critical` list (#161); default 10% of the
    /// CPM makespan.
    #[serde(default)]
    near_critical_hours: Option<f32>,
}

/// `plan.simulate`: the graph/plan selector plus optional leveling and
/// Monte Carlo requests.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SimulateToolArgs {
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    schedule: Option<ScheduleRequest>,
    #[serde(default)]
    monte_carlo: Option<MonteCarloRequest>,
    /// As on `plan.schedule`; applies to the levelled schedule and Monte
    /// Carlo.
    #[serde(default)]
    calendar: Option<Value>,
    #[serde(default)]
    start: Option<UtcDateTime>,
    #[serde(default)]
    risk: Option<RiskRequest>,
}

// ── Portfolio tool args ─────────────────────────────────────────────────────

/// `plan.sync`: register or update one variant from a plan file (`path`) or
/// an inline `graph`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    force: bool,
}

/// `plan.list`: every plan line of `project` (default: discovered root).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    active: bool,
}

/// `plan.export`: write a plan's head graph to its variant file (or `path`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportArgs {
    plan_id: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    force: bool,
}

/// `plan.revise`: replace a plan's graph in place, carrying progress over.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviseArgs {
    plan_id: String,
    graph: PlanGraph,
    #[serde(default)]
    force: bool,
}

/// `plan.fork`: copy a named variant's head graph, apply `edits`, register
/// the result as a new draft variant.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkArgs {
    plan_id: String,
    variant: String,
    #[serde(default)]
    edits: Vec<GraphEdit>,
}

/// `plan.select`: make a variant's line select it as the only executable one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectArgs {
    plan_id: String,
    #[serde(default)]
    force: bool,
}

/// `plan.archive`: archive or unarchive a whole line or one variant.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveArgs {
    name: String,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default = "default_archived")]
    archived: bool,
    #[serde(default)]
    force: bool,
}

fn default_archived() -> bool {
    true
}

/// `plan.compare`: compare stored plans by id or every live variant of a line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareArgs {
    #[serde(default)]
    plan_ids: Option<Vec<String>>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    schedule: Option<ScheduleRequest>,
    #[serde(default)]
    monte_carlo: Option<MonteCarloRequest>,
    #[serde(default)]
    weights: CompareWeights,
    #[serde(default)]
    risk: Option<RiskRequest>,
}

// ── Earned-value tool args ──────────────────────────────────────────────────

/// `plan.baseline`: freeze the plan's schedule and budgets as a baseline.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaselineArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    start: Option<UtcDateTime>,
    /// Absent inherits the previous baseline's calendar, `null` counts
    /// wall-clock hours, an object is one calendar or a per-resource map.
    #[serde(default)]
    calendar: BaselineCalendar,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    backfill_from: Option<UtcDateTime>,
    #[serde(default)]
    capacities: Option<std::collections::BTreeMap<String, u32>>,
    #[serde(default)]
    resource_key: Option<String>,
    #[serde(default)]
    project_buffer_pct: Option<f32>,
    #[serde(default)]
    schedule: Option<ScheduleKind>,
}

/// `plan.ev`: the earned-value report against the latest baseline.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    as_of: Option<UtcDateTime>,
}

/// `plan.snapshot`: append an EV snapshot and render the history.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    as_of: Option<UtcDateTime>,
    #[serde(default)]
    format: SnapshotFormat,
}

/// `plan.review`: the graph/plan selector, optional leveling inputs (flat,
/// as in `plan.schedule`, but `capacities` optional) and the question cap.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewToolArgs {
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    capacities: Option<std::collections::BTreeMap<String, u32>>,
    #[serde(default)]
    resource_key: Option<String>,
    #[serde(default)]
    project_buffer_pct: Option<f32>,
    #[serde(default)]
    max_questions: Option<u16>,
    #[serde(default)]
    scope: ReviewScope,
}

/// Output format of the read tools `plan.overview` and `plan.explain`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadFormat {
    /// The schema-versioned JSON value (the MCP default).
    #[default]
    Json,
    /// `{"format": "markdown", "markdown": "<text>"}`, the rendering of the
    /// same value.
    Markdown,
}

/// `plan.overview`: one snapshot joining status, graph, EV and evidence.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OverviewArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    as_of: Option<UtcDateTime>,
    #[serde(default)]
    detail: Detail,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    filter: OverviewFilter,
    /// An evidence identity, parsed with [`Identity::from_json`].
    #[serde(default)]
    evidence_target: Option<Value>,
    #[serde(default)]
    format: ReadFormat,
}

/// `plan.explain`: why one deliverable is not moving, and the next work.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExplainArgs {
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    deliverable_id: Option<String>,
    #[serde(default)]
    as_of: Option<UtcDateTime>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    format: ReadFormat,
}

/// `plan.optimize`: the graph selector, optional flat leveling inputs (as
/// `plan.review`) and the proposal cap.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OptimizeToolArgs {
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    capacities: Option<std::collections::BTreeMap<String, u32>>,
    #[serde(default)]
    resource_key: Option<String>,
    #[serde(default)]
    project_buffer_pct: Option<f32>,
    #[serde(default)]
    max_proposals: Option<usize>,
    #[serde(default)]
    risk: Option<RiskRequest>,
}

/// `plan.crash`: the graph selector, the target, optional levelling and
/// calendar inputs, and the near-critical threshold (#162).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CrashToolArgs {
    #[serde(default)]
    graph: Option<PlanGraph>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    target_hours: Option<f32>,
    #[serde(default)]
    target_finish: Option<UtcDateTime>,
    #[serde(default)]
    capacities: Option<std::collections::BTreeMap<String, u32>>,
    #[serde(default)]
    resource_key: Option<String>,
    #[serde(default)]
    project_buffer_pct: Option<f32>,
    #[serde(default, alias = "calendar")]
    calendars: Option<Value>,
    #[serde(default)]
    start: Option<UtcDateTime>,
    #[serde(default)]
    near_critical_hours: Option<f32>,
}

// ---------------------------------------------------------------------------
// Per-tool response shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct SubmitResponse {
    plan_id: String,
}

#[derive(Debug, Serialize)]
struct OkResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_taken: Option<BaselineTaken>,
}

impl OkResponse {
    fn new() -> Self {
        Self {
            ok: true,
            baseline_taken: None,
        }
    }

    fn with_baseline_taken(baseline_taken: Option<BaselineTaken>) -> Self {
        Self {
            ok: true,
            baseline_taken,
        }
    }
}

/// `plan.accept`'s response: `ok` plus what the accept did.
#[derive(Debug, Serialize)]
struct AcceptResponse {
    ok: bool,
    #[serde(flatten)]
    outcome: crate::plan::AcceptOutcome,
}

#[derive(Debug, Serialize)]
struct ExportResponse {
    path: String,
}

#[derive(Debug, Serialize)]
struct ReviseResponse {
    revision: u32,
    diff: crate::revise::RevisionDiff,
}

// `Cohort` and `PlanStatus` already derive `Serialize` (PA1) — return them
// directly.

// ---------------------------------------------------------------------------
// Tool-list construction
// ---------------------------------------------------------------------------

/// The inline `PlanGraph` JSON Schema shared by `plan.submit` and the
/// read-only analysis tools (`plan.lint`, `plan.schedule`, `plan.simulate`).
fn graph_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "deliverables": {
                "type": "array",
                "maxItems": 5000,
                "items": {
                    "type": "object",
                    "properties": {
                        "id":                    { "type": "string" },
                        "owned_files":           { "type": "array", "description": "Each item is a path string (exclusive) or an object {path, mode?: exclusive|append}. Append claims on the same path may be leased together.", "items": { "oneOf": [
                            { "type": "string" },
                            { "type": "object", "properties": {
                                "path": { "type": "string" },
                                "mode": { "type": "string", "enum": ["exclusive", "append"] }
                            }, "required": ["path"], "additionalProperties": false }
                        ] } },
                        "prerequisites":         { "type": "array", "description": "Each item is a deliverable id string, or an object {id, consumes?, kind?: artifact|interface, lag_hours?}.", "items": { "oneOf": [
                            { "type": "string" },
                            { "type": "object", "properties": {
                                "id": { "type": "string" },
                                "consumes": { "type": "string" },
                                "kind": { "type": "string", "enum": ["artifact", "interface"] },
                                "lag_hours": { "type": "number", "minimum": 0, "maximum": 1000000 }
                            }, "required": ["id"], "additionalProperties": false }
                        ] } },
                        "estimated_effort_hours": { "type": "number", "minimum": 0, "maximum": 1000000, "description": "Effort in hours: the cost basis, and the scheduled length when duration_hours is absent." },
                        "duration_hours":         { "type": "number", "minimum": 0, "maximum": 1000000, "description": "Calendar time on the schedule; replaces effort as the scheduled length. Effort stays the cost basis." },
                        "estimate":               { "type": "object", "description": "Optional three-point effort estimate (0 <= optimistic <= likely <= pessimistic <= 1000000). Scheduled-length precedence: duration_hours > estimated_effort_hours > estimate.likely > 0 for a milestone > estimator default. Monte Carlo samples the estimate only when neither duration_hours nor estimated_effort_hours is set.", "properties": {
                            "optimistic":  { "type": "number", "minimum": 0, "maximum": 1000000 },
                            "likely":      { "type": "number", "minimum": 0, "maximum": 1000000 },
                            "pessimistic": { "type": "number", "minimum": 0, "maximum": 1000000 }
                        }, "required": ["optimistic", "likely", "pessimistic"], "additionalProperties": false },
                        "milestone":              { "type": "boolean", "description": "Acceptance point; reported in plan.status milestones with its own critical path." },
                        "earning_rule":           { "type": "string", "enum": ["zero_hundred", "fifty_fifty", "weighted"], "description": "How earned value credits partial progress: zero_hundred (default; 100% only when complete), fifty_fifty (50% once in progress or any earned_pct is reported), weighted (the reported earned_pct). Part of the plan's identity." },
                        "metadata":              {}
                    },
                    "required": ["id", "owned_files", "prerequisites"]
                }
            },
            "max_chained_dispatch": { "type": ["integer", "null"] }
        },
        "required": ["deliverables"]
    })
}

/// Selector for the read-only analysis tools: exactly one of `graph` or
/// `plan_id` is required by the server-side check, but the JSON Schema stays a
/// plain object so clients that only understand `type`/`properties` can still
/// parse it.
fn graph_selector_schema() -> Value {
    let mut schema = graph_schema();
    if let Some(obj) = schema.as_object_mut() {
        obj.insert(
            "description".to_string(),
            json!(
                "An inline plan graph to analyse. Provide exactly one of graph, plan_id, or path."
            ),
        );
    }
    schema
}

fn plan_id_schema() -> Value {
    json!({
        "type": "string",
        "description": "A stored plan (from plan.submit/plan.sync) to analyse instead of an inline graph. Provide exactly one of graph, plan_id, or path."
    })
}

fn path_schema() -> Value {
    json!({
        "type": "string",
        "description": "A plan file path of the form .cpm-planner/plans/<name>/<variant>.json, relative to the project root. Provide exactly one of graph, plan_id, or path."
    })
}

/// The plan-selector properties shared by the execution and portfolio tools:
/// `plan_id` (no longer required), `plan` (a line name), `active` and
/// `project`. Spliced into a tool's base `properties` object so the
/// hand-written schema tracks `deny_unknown_fields`.
fn with_plan_selector(mut properties: Value) -> Value {
    if let Some(props) = properties.as_object_mut() {
        props.insert(
            "plan_id".to_string(),
            json!({
                "type": "string",
                "description": "A stored plan id (from plan.submit/plan.sync). Provide exactly one of plan_id, plan, or active."
            }),
        );
        props.insert(
            "plan".to_string(),
            json!({
                "type": "string",
                "description": "Plan line name; resolves to its selected variant. Use instead of plan_id."
            }),
        );
        props.insert(
            "active".to_string(),
            json!({
                "type": "boolean",
                "description": "Resolve to the project's one unarchived, incomplete line (NO_ACTIVE_PLAN / AMBIGUOUS_ACTIVE_PLAN otherwise). Use instead of plan_id."
            }),
        );
        props.insert(
            "project".to_string(),
            json!({
                "type": "string",
                "description": "Project for plan or active; default the discovered root."
            }),
        );
    }
    properties
}

fn edits_schema() -> Value {
    json!({
        "type": "array",
        "description": "Structured graph edits applied in order. Each edit is an object tagged by `op`: remove_edge {from,to}, add_edge {from,to,consumes?}, set_effort {id,hours}, set_duration {id,hours?}, set_estimate {id,estimate?}, set_metadata {id,key,value}, remove_deliverable {id}, add_deliverable {deliverable}.",
        "items": { "type": "object" }
    })
}

fn weights_schema() -> Value {
    let criterion = || json!({ "type": "number", "minimum": 0 });
    json!({
        "type": "object",
        "description": "Per-criterion weights for the combined score (lower is better). Each must be finite and >= 0.",
        "properties": {
            "makespan": criterion(),
            "p80": criterion(),
            "criticality_risk": criterion(),
            "total_effort": criterion(),
            "peak_load": criterion()
        },
        "additionalProperties": false
    })
}

/// The properties of one working calendar (`docs/calendars.md`, 2.1).
fn calendar_properties() -> Value {
    json!({
        "hours_per_day": { "type": "number", "exclusiveMinimum": 0, "maximum": 24, "description": "Default 8." },
        "day_start": { "type": "string", "description": "Local HH:MM the workday window opens (00:00..23:59, default \"00:00\"); anything else is INVALID_VALUE." },
        "workdays": { "type": "array", "minItems": 1, "items": { "type": "string", "enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] }, "description": "Default mon..fri." },
        "utc_offset_minutes": { "type": "integer", "minimum": -1440, "maximum": 1440, "description": "Local offset from UTC; default 0." }
    })
}

/// `plan.baseline`'s `calendar`: absent, `null`, one calendar, or a
/// per-resource map (an object with a `default` key).
fn baseline_calendar_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "description": "Working-time calendar. Omitted: the previous baseline's calendar (wall-clock hours on the first baseline). null: wall-clock hours, clearing a previous calendar. One calendar {hours_per_day, day_start, workdays, utc_offset_minutes} keeps the plan clock: only working hours advance PV. An object with a `default` key is a per-resource map {default: calendar, <resource>: calendar, ...} keyed by resource_key values; it freezes the resource clock, where each deliverable advances only inside its own resource's windows. A single calendar with an unknown field is invalid params; a map entry error is INVALID_VALUE.",
        "properties": calendar_properties()
    })
}

/// `plan.schedule`'s and `plan.simulate`'s `calendar`: one calendar (meaning
/// `{"default": C}`) or a per-resource map.
fn schedule_calendar_schema() -> Value {
    json!({
        "type": "object",
        "description": "Place the schedule on working calendars (the resource clock): hours become wall-clock hours from `start`, each deliverable advances only inside its resource's windows, and rows add start_at, finish_at, calendars and calendar_wait_hours. One calendar {hours_per_day, day_start, workdays, utc_offset_minutes} applies to every resource; an object with a `default` key is a per-resource map {default: calendar, <resource>: calendar, ...} keyed by resource_key values. Omitted: today's output exactly.",
        "properties": calendar_properties()
    })
}

fn schedule_start_schema() -> Value {
    json!({
        "type": "string",
        "format": "date-time",
        "description": "RFC 3339 plan start hour 0 refers to, with a calendar; defaults to now. Ignored without a calendar."
    })
}

/// The `evidence` argument: a note or an evidence record object
/// (`docs/evidence.md`). The top-level `maxLength` caps the note form.
fn evidence_schema(description: &str) -> Value {
    json!({
        "oneOf": [
            { "type": "string", "maxLength": 2048 },
            {
                "type": "object",
                "description": "Evidence record, schema_version 1: {schema_version: 1, scope: focused|gate|manual_approval|external_signoff|merge|publish|activation, summary (1..2048 chars), ref?, party? (external_signoff only), identity? {schema_version: 1, tree, dependency_lock, toolchain, test_contract, environment}}. Required identity fields: focused and gate all five; merge and publish tree; activation tree and environment; manual_approval and external_signoff none. A gate (metadata.kind gate, default scope gate) closes only with this record, never a string, e.g. {\"schema_version\":1,\"scope\":\"gate\",\"summary\":\"nextest all-targets: 812 passed\",\"ref\":\"https://ci.example/runs/4411\",\"identity\":{\"schema_version\":1,\"tree\":\"git-tree:4b825dc6\",\"dependency_lock\":\"sha256:9f2c0e1a\",\"toolchain\":\"rustc 1.89.0\",\"test_contract\":\"nextest:all-targets@v1\",\"environment\":\"linux-x86_64\"}}; with metadata.candidate the identity must equal the candidate's newest recorded identity. Malformed: INVALID_EVIDENCE.",
                "properties": {
                    "schema_version": { "type": "integer", "enum": [1] },
                    "scope": { "type": "string", "enum": ["focused", "gate", "manual_approval", "external_signoff", "merge", "publish", "activation"] },
                    "summary": { "type": "string", "minLength": 1, "maxLength": 2048 },
                    "ref": { "type": "string", "maxLength": 2048 },
                    "party": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "identity": identity_schema()
                },
                "required": ["schema_version", "scope", "summary"],
                "additionalProperties": false
            }
        ],
        "maxLength": 2048,
        "description": description
    })
}

/// An evidence identity, schema version 1 (`docs/evidence.md`).
fn identity_schema() -> Value {
    let field = || json!({ "type": "string", "minLength": 1, "maxLength": 256 });
    json!({
        "type": "object",
        "description": "Evidence identity: the inputs a verification result depends on, compared byte for byte.",
        "properties": {
            "schema_version": { "type": "integer", "enum": [1] },
            "tree": field(),
            "dependency_lock": field(),
            "toolchain": field(),
            "test_contract": field(),
            "environment": field()
        },
        "required": ["schema_version"],
        "additionalProperties": false
    })
}

fn read_format_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["json", "markdown"],
        "description": "json (default): the schema-versioned value. markdown: {format: \"markdown\", markdown: <text>} rendering the same value."
    })
}

fn read_limit_schema(default: &str) -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": 1000,
        "description": format!("Most entries per list ({default}); out of range is INVALID_VALUE.")
    })
}

fn capacities_schema() -> Value {
    json!({
        "type": "object",
        "description": "Units available per resource name. Every resource claimed by a nonzero-duration deliverable needs enough units; metadata.resources may claim multiple pools concurrently. A missing, zero, or undersized entry is INVALID_CAPACITIES. wall_clock_only observations consume no capacity.",
        "additionalProperties": { "type": "integer", "minimum": 0 }
    })
}

/// Build the `Tool` definitions advertised in `list_tools` (one per
/// [`PLAN_TOOL_NAMES`] entry).
///
/// Each tool carries an inline JSON Schema describing its arguments. The
/// schemas are hand-written rather than derived because the workspace's
/// `schemars` version is pinned at 0.8 (matching `praxec-mcp-server`)
/// and the wire types here (`PlanGraph`, `DeliverableStatus`) live in
/// `praxec-core`, which currently does not derive `JsonSchema`. Adding
/// the derive workspace-wide is out of scope for PA4; the hand-written
/// schemas are explicit and reviewable.
pub fn plan_tool_definitions() -> Vec<Tool> {
    vec![
        Tool::new(
            Cow::Borrowed(TOOL_RELEASE_COMPILE),
            Cow::Borrowed(
                "Compile version-1 bounded release metadata into an ordinary lint-clean PlanGraph. Expands protected PR/check/approval/merge hops, producer retries, retained receipts and central acceptance. Every collection declares cardinality or a bounded retained source. Pure offline operation: never executes, accepts, submits or baselines work.",
            ),
            schema_object(
                json!({"type":"object", "properties":{"workflow": crate::release_dag::workflow_schema()}, "required":["workflow"], "additionalProperties":false}),
            ),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_RELEASE_DIFF),
            Cow::Borrowed(
                "Compare a retained compiled graph with current version-1 workflow/promotion policy. Reports policy_changed, added/removed/changed ids and stale; includes retained-history estimate drift. Read-only: apply accepted changes through normal plan.sync or plan.revise.",
            ),
            schema_object(
                json!({"type":"object", "properties":{"workflow": crate::release_dag::workflow_schema(), "graph":graph_selector_schema()}, "required":["workflow","graph"], "additionalProperties":false}),
            ),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_SUBMIT),
            Cow::Borrowed(
                "Submit a plan graph and receive a plan_id. \
                 Idempotent: identical graphs return the same plan_id. \
                 With `name` (and optional `project`/`variant`, variant \
                 defaults to \"main\"), registers a named variant instead: \
                 project defaults to the discovered project root.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_schema(),
                    "project": { "type": "string", "description": "Project key; required with `name` when no project root is discovered." },
                    "name": { "type": "string", "description": "Plan line name; when present the graph is synced as a named variant." },
                    "variant": { "type": "string", "description": "Variant name of a named plan (default \"main\")." }
                },
                "required": ["graph"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_ACQUIRE_COHORT),
            Cow::Borrowed(
                "Acquire up to max_count ready deliverables with no conflicting file claims \
                 atomically. Returns the cohort plus per-deliverable locks. \
                 A deliverable explicitly marked failed 3 times is \
                 circuit-broken to failed instead of re-leased; leases lost \
                 environmentally (TTL lapse, no terminal mark) never trip \
                 that breaker but are bounded separately (LAPSE_LIMIT at 10). \
                 Optional ttl_seconds sets the lease TTL (clamped to the \
                 server maximum). Optional ids targets specific deliverables \
                 and filter.metadata narrows by metadata equality; \
                 deliverables with metadata.kind = \"manual\" or \"gate\" are never \
                 leased. ids that do not match filter.metadata are ignored \
                 (not reported in blocked). The response carries blocked \
                 [{id, code, reason}], blocked_count, and needs_operator \
                 (true when any blocked code is LAPSE_LIMIT: clear with \
                 plan.force_release {reset_counters: true}). Thread affinity: \
                 the caller that last completed a metadata.thread deliverable is \
                 offered that thread's next one first; optional thread prefers one \
                 thread and affinity_seconds holds other callers' threads back \
                 (blocked code AFFINITY_HOLD). \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "caller_id": { "type": "string" },
                    "max_count": { "type": "integer", "minimum": 1, "description": "Most deliverables to lease. Default: the number of ids, else 1." },
                    "ids":       { "type": "array", "minItems": 1, "items": { "type": "string" } },
                    "ttl_seconds": { "type": "integer", "minimum": 1 },
                    "thread":    { "type": "string", "description": "Offer this metadata.thread's ready deliverables first (a token of 1..64 ASCII letters, digits, '.', '_' and '-', starting with a letter or digit; INVALID_VALUE otherwise). Without it, the threads this caller last advanced come first." },
                    "affinity_seconds": { "type": "integer", "minimum": 0, "description": "Defer to another caller's thread: a ready deliverable whose thread another caller advanced less than this many seconds ago is held back and reported in blocked with code AFFINITY_HOLD. Default 0 (no hold); clamped to the server maximum TTL." },
                    "filter":    {
                        "type": "object",
                        "properties": { "metadata": { "type": "object" } },
                        "additionalProperties": false
                    }
                })),
                "required": ["caller_id"]
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_HEARTBEAT),
            Cow::Borrowed(
                "Refresh the TTL on a held lock; LOCK_NOT_HELD or LOCK_EXPIRED on failure. \
                 Optional ttl_seconds sets the new TTL (clamped to the server \
                 maximum); without it the lease is never shortened. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "deliverable_id": { "type": "string" },
                    "caller_id":      { "type": "string" },
                    "ttl_seconds":    { "type": "integer", "minimum": 1 }
                })),
                "required": ["deliverable_id", "caller_id"]
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_MARK_STATUS),
            Cow::Borrowed(
                "Set a deliverable's status. Complete/Failed releases the lock; \
                 caller_id mismatch yields LOCK_NOT_HELD. Without a lock, \
                 Complete, Ready or InProgress requires all prerequisites \
                 complete (PREREQUISITES_INCOMPLETE) and is audited; other \
                 lockless marks are audited too, and an already-complete deliverable \
                 cannot be changed (LOCK_NOT_HELD; use plan.refresh_evidence for its \
                 evidence). LOCK_NOT_HELD names the lease state (no_lease, \
                 held_by_other with holder and expiry, expired) and the next call. \
                 A lockless in_progress persists \
                 across restarts and is not leasable; hand it back with a lockless \
                 ready (or other status) mark. plan.force_release does not affect it. \
                 Optional earned-value progress: \
                 earned_pct (0..100, only with in_progress; ignored with complete), \
                 actual_effort_hours (total so far, 0..1000000; replaces leased hours \
                 as actual cost) and evidence (a note of <= 2048 chars or an evidence \
                 record object, appended to a list of at most 100; records are checked \
                 as INVALID_EVIDENCE, EVIDENCE_SCOPE_MISMATCH, EVIDENCE_REQUIRED or \
                 EVIDENCE_STALE); \
                 violations are INVALID_ACTUALS. Every lease that ends adds its hours \
                 to the deliverable's leased hours. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "deliverable_id": { "type": "string" },
                    "caller_id":      { "type": "string" },
                    "status": {
                        "type": "object",
                        "description": "Internally-tagged: {\"status\":\"pending|ready|in_progress|complete\"} or {\"status\":\"failed\",\"reason\":\"...\"}"
                    },
                    "earned_pct": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 100,
                        "description": "Percent complete (used by the weighted earning rule). Only with status in_progress; accepted and ignored with complete."
                    },
                    "actual_effort_hours": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1000000,
                        "description": "Total effort spent so far, in hours; replaces the stored value and takes precedence over leased hours for actual cost."
                    },
                    "evidence": evidence_schema("One evidence entry, appended to the deliverable's evidence list (at most 100 entries): a note (<= 2048 chars) or an evidence record object. A record whose scope may not close the deliverable is EVIDENCE_SCOPE_MISMATCH; closing a deliverable with a declared metadata.evidence_scope, or a gate whose candidate holds an identity, needs a matching record (EVIDENCE_REQUIRED, which names the scope, the identity fields and an example); a gate's record must match its candidate (EVIDENCE_STALE). A Complete deliverable's evidence is replaced or withdrawn with plan.refresh_evidence.")
                })),
                "required": ["deliverable_id", "caller_id", "status"]
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_STATUS),
            Cow::Borrowed(
                "Read-only snapshot: per-deliverable [id, status, attempt_count, \
                 failure_count, lapse_count] rows, critical_path (one real chain, always from __start__ to __finish__), \
                 critical_ids, per-deliverable schedule (es/ef/ls/lf/float, hours; \
                 synthetic __start__/__finish__ rows have synthetic=true), \
                 the ready set in float-ascending order (smallest float first, then smallest latest start, then id), plan_complete, milestones (per milestone: id, critical_path from __start__, hours, complete), and held locks. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({})),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_GET),
            Cow::Borrowed(
                "Return the stored PlanGraph (deliverables, estimates, files, \
                 metadata) for a plan selected by plan_id, plan line name, or \
                 active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({})),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_FORCE_RELEASE),
            Cow::Borrowed(
                "Operator escape hatch — release a lock regardless of caller. \
                 Emits an audit event carrying `reason`. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "deliverable_id": { "type": "string" },
                    "reason":         { "type": "string" },
                    "reset_counters": {
                        "type": "boolean",
                        "description": "Also clear lapse and failure counters (revives a circuit-broken deliverable)."
                    }
                })),
                "required": ["deliverable_id", "reason"]
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_ACCEPT),
            Cow::Borrowed(
                "Manager/owner acceptance: mark a deliverable Complete without \
                 holding its lease. Requires all prerequisites Complete and \
                 evidence (a note or an evidence record object; records are checked \
                 as on plan.mark_status); audited. A live lease held by someone else is refused \
                 (LOCK_HELD) unless override_lock is true. Returns ok with changed, \
                 evidence_recorded, status, previous_identity, latest_identity, \
                 supplied_identity and next_action (an accept of an already Complete \
                 deliverable is a no-op that names plan.refresh_evidence when its \
                 evidence differs). \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "deliverable_id": { "type": "string" },
                    "accepted_by":    { "type": "string" },
                    "evidence":       evidence_schema("Acceptance evidence: a note or an evidence record object (scope manual_approval for an approval; scope gate with all five identity fields for a gate deliverable, which a note never closes), appended to the deliverable's evidence list and the audit event. Accepting a deliverable already Complete stores nothing: the response says changed: false, evidence_recorded: false and, when the evidence differs, next_action names plan.refresh_evidence."),
                    "override_lock": {
                        "type": "boolean",
                        "description": "Take over a live lease held by another caller."
                    }
                })),
                "required": ["deliverable_id", "accepted_by", "evidence"]
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_LINT),
            Cow::Borrowed(
                "Lint a graph, stored plan, or plan file without creating one: cycles (with the \
                 loop), redundant edges, edges without rationale, interface edges \
                 not targeting a contract, deliverables feeding no milestone, and \
                 unordered file overlaps. Linting by plan_id also adds NO_BASELINE \
                 (warning) when the plan is executable and has recorded progress but no \
                 earned-value baseline. Provide exactly one of graph, plan_id, or path. \
                 Child plan nodes (metadata.child_plan: \"<line>\") are read through: their \
                 owned_files include the child line's, PARENT_EDGE_NOT_CONTRACT flags edges \
                 across the boundary that are not interface edges to a contract or fan-ins \
                 into a gate/integration, and child links that loop across lines are CYCLE. \
                 Project mode (project: true, or lines: [...] to name lines; project_key \
                 defaults to the discovered root) lints every line's selected variant \
                 together instead: per-line reports plus CROSS_LINE_FILE_OVERLAP (error when \
                 a claim is exclusive), CROSS_LINE_DUPLICATE, CROSS_LINE_PLACEHOLDER, \
                 CROSS_LINE_STATUS_CONTRADICTION and cross-line CYCLE.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_selector_schema(),
                    "plan_id": plan_id_schema(),
                    "path": path_schema(),
                    "project": {
                        "type": "boolean",
                        "description": "Project mode: lint the selected variant of every plan line of the project together (not with graph, plan_id or path)."
                    },
                    "lines": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "Project mode over these plan lines only (child lines still resolve)."
                    },
                    "project_key": {
                        "type": "string",
                        "description": "Project of project mode (default: the discovered project root)."
                    },
                    "strict": {
                        "type": "boolean",
                        "description": "Raise the strict rules (docs/lint.md): EDGE_NO_ARTIFACT_REF per edge and CONTRACT_SEAM_UNCHECKED to warning, WORK_WITHOUT_FILES on executor-owned work to error, untagged contract seams reported. CPM_STRICT_LINT=1 does the same; CPM_STRICT_EDGES=1 raises EDGE_NO_ARTIFACT_REF alone. Default false."
                    }
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_SCHEDULE),
            Cow::Borrowed(
                "Level a graph or stored plan against resource capacities \
                 (`metadata.owner` by default; metadata.resources can claim several \
                 pools concurrently): makespan, per-deliverable \
                 start/finish, per-resource load, the driving chain (dependency vs \
                 named resource waits), and project/feeding buffers. A deliverable with \
                 duration_hours plus metadata.wall_clock_only:true advances elapsed time \
                 but consumes no capacity. Provide exactly one \
                 of graph or plan_id. capacities is required: every resource that \
                 carries work needs at least 1 unit (otherwise INVALID_CAPACITIES: \
                 lists the missing resources). plan.schedule rejects what \
                 plan.submit rejects (INVALID_GRAPH:). Optional calendar (one \
                 calendar or a per-resource map with a default entry) and start \
                 place the schedule on working windows: wall-clock hours from start, \
                 start_at/finish_at per row, calendar_wait_hours, cpm_makespan and \
                 driving-chain links waited_on \"calendar\". Rows report free_float \
                 (levelled slack before a successor's bound); near_critical lists \
                 [{id, total_float}] with 0 < CPM total float <= near_critical_hours \
                 (default 10% of the CPM makespan). Edges may be fs (default), ss, ff \
                 or sf with lag_hours (negative = lead).",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_selector_schema(),
                    "plan_id": plan_id_schema(),
                    "capacities": capacities_schema(),
                    "resource_key": {
                        "type": "string",
                        "description": "Metadata key naming a deliverable's resource (default \"owner\")."
                    },
                    "project_buffer_pct": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 100,
                        "description": "Project buffer as a percentage of the driving chain (default 25)."
                    },
                    "calendar": schedule_calendar_schema(),
                    "start": schedule_start_schema(),
                    "near_critical_hours": near_critical_hours_schema()
                },
                "required": ["capacities"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_SIMULATE),
            Cow::Borrowed(
                "Read-only what-if for a graph, stored plan, or plan file (nothing is \
                 persisted): lint, critical path, schedule, milestones, optional \
                 resource schedule and Monte Carlo, and the scorecard. Provide exactly \
                 one of graph, plan_id, or path. schedule takes the plan.schedule inputs \
                 (capacities required; INVALID_CAPACITIES: when a working resource \
                 has none). monte_carlo takes iterations (1..50000, default 2000) \
                 and seed (default 0xC0FFEE); iterations × (deliverables + \
                 prerequisite edges) must not exceed 200000000. plan.simulate \
                 rejects what plan.submit rejects; lint errors or an invalid graph \
                 are INVALID_GRAPH:. Optional calendar and start (as on \
                 plan.schedule) apply to the resource schedule and Monte Carlo; \
                 calendars are looked up by schedule.resource_key, else owner. \
                 Optional risk configures scorecard.risk (IDesign criticality, \
                 Fibonacci, activity and geometric activity risk; bands, thresholds, \
                 recommended actions); out of range is INVALID_VALUE:.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_selector_schema(),
                    "plan_id": plan_id_schema(),
                    "path": path_schema(),
                    "schedule": {
                        "type": "object",
                        "description": "Level the plan (same inputs as plan.schedule).",
                        "properties": {
                            "capacities": capacities_schema(),
                            "resource_key": { "type": "string", "description": "Metadata key naming a deliverable's resource (default \"owner\")." },
                            "project_buffer_pct": { "type": "number", "minimum": 0, "maximum": 100, "description": "Project buffer as a percentage of the driving chain (default 25)." }
                        },
                        "required": ["capacities"],
                        "additionalProperties": false
                    },
                    "monte_carlo": {
                        "type": "object",
                        "description": "Seeded Monte Carlo over three-point estimates. iterations × (deliverables + prerequisite edges) must not exceed 200000000.",
                        "properties": {
                            "iterations": { "type": "integer", "minimum": 1, "maximum": 50000, "description": "Simulated schedules (default 2000)." },
                            "seed": { "type": "integer", "minimum": 0, "description": "RNG seed (default 12648430 = 0xC0FFEE); the same seed reproduces the output on the same platform and build." }
                        },
                        "additionalProperties": false
                    },
                    "calendar": schedule_calendar_schema(),
                    "start": schedule_start_schema(),
                    "risk": risk_schema()
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_SYNC),
            Cow::Borrowed(
                "Register or update one variant of a named plan line from a plan \
                 file (`path`) or an inline `graph`. A path is read from \
                 .cpm-planner/plans/<name>/<variant>.json and tracked by content hash \
                 for drift detection. An inline graph requires `name`; `variant` \
                 defaults to \"main\". `project` defaults to the discovered project \
                 root. `force` releases live locks of removed deliverables.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "path": path_schema(),
                    "graph": graph_schema(),
                    "project": { "type": "string", "description": "Project key; defaults to the discovered project root." },
                    "name": { "type": "string", "description": "Plan line name (required with an inline graph)." },
                    "variant": { "type": "string", "description": "Variant name (default \"main\" for an inline graph)." },
                    "force": { "type": "boolean", "description": "Release live locks of removed deliverables instead of refusing." }
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_LIST),
            Cow::Borrowed(
                "List every plan line of `project` (default: the discovered project \
                 root), sorted by name with each line's variants sorted by variant. \
                 Archived lines and variants are omitted unless include_archived. \
                 With active: true, return only the project's active lines.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project key; defaults to the discovered project root." },
                    "include_archived": { "type": "boolean", "description": "Include archived lines and variants (default false)." },
                    "active": { "type": "boolean", "description": "Return only the project's active lines (unarchived, incomplete); mutually exclusive with include_archived." }
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_EXPORT),
            Cow::Borrowed(
                "Write the head graph of `plan_id` under the project root and return its \
                 root-relative path: to `path` when given (confined to \
                 .cpm-planner/plans/<name>/<variant>.json), else to its own variant \
                 file. Refuses (INVALID_PATH) another variant's tracked plan file, or \
                 the variant's own file while it holds local edits never synced, \
                 unless force. The written file is not synced; exporting to the \
                 variant's own tracked file records its hash, so drift is false.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "plan_id": { "type": "string" },
                    "path": path_schema(),
                    "force": { "type": "boolean", "description": "Overwrite another variant's tracked file or unsynced local edits." }
                },
                "required": ["plan_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_REVISE),
            Cow::Borrowed(
                "Replace a plan's graph in place, carrying progress over: unchanged \
                 deliverables keep status and counters; changed or reopened ones are \
                 re-derived. Removed deliverables holding live locks are refused \
                 (LOCK_HELD) unless force. Returns the new revision and the diff.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "plan_id": { "type": "string" },
                    "graph": graph_schema(),
                    "force": { "type": "boolean", "description": "Release live locks of removed deliverables instead of refusing." }
                },
                "required": ["plan_id", "graph"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_FORK),
            Cow::Borrowed(
                "Copy the head graph of a named variant, apply `edits` in order, and \
                 register the result as a new draft (not selected) variant of the same \
                 line. Fails if the variant already exists.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "plan_id": { "type": "string", "description": "The named variant to copy." },
                    "variant": { "type": "string", "description": "Name of the new draft variant." },
                    "edits": edits_schema()
                },
                "required": ["plan_id", "variant"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_SELECT),
            Cow::Borrowed(
                "Make the named variant owning `plan_id` its line's selected (the only \
                 executable) variant. Progress carries over from the previously \
                 selected variant. Live locks on the previous variant refuse selection \
                 with LOCK_HELD unless force releases them (audited).",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "plan_id": { "type": "string" },
                    "force": { "type": "boolean", "description": "Release live locks on the previously selected variant." }
                },
                "required": ["plan_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_ARCHIVE),
            Cow::Borrowed(
                "Archive (archived defaults to true) or unarchive a whole plan line \
                 (`variant` omitted) or one variant. Archived variants stay readable \
                 but are hidden from plan.list unless include_archived, and refuse sync, \
                 selection and execution (ARCHIVE_REFUSED).",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Plan line name." },
                    "variant": { "type": "string", "description": "One variant; omitted archives the whole line." },
                    "project": { "type": "string", "description": "Project key; defaults to the discovered project root." },
                    "archived": { "type": "boolean", "description": "False unarchives (default true)." },
                    "force": { "type": "boolean", "description": "Release live locks on the selected variant when archiving a line." }
                },
                "required": ["name"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_COMPARE),
            Cow::Borrowed(
                "Compare stored plans on the scorecard, returning the Pareto front, \
                 weighted rank and a recommended plan. Give exactly one of `plan_ids` \
                 (2 to 16 distinct plans) or `plan` (a line name in `project`: every \
                 non-archived variant, at most 16). Read-only. Weights must be finite \
                 and >= 0. With monte_carlo, iterations × (deliverables + prerequisite \
                 edges) summed over all variants must not exceed 200000000. Optional \
                 risk configures every scorecard's risk object (INVALID_VALUE: when out \
                 of range).",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "plan_ids": { "type": "array", "minItems": 2, "maxItems": 16, "uniqueItems": true, "items": { "type": "string" } },
                    "plan": { "type": "string", "description": "Plan line name; compares every live variant." },
                    "project": { "type": "string", "description": "Project key of `plan`; defaults to the discovered project root." },
                    "schedule": {
                        "type": "object",
                        "description": "Level every variant (same inputs as plan.schedule).",
                        "properties": {
                            "capacities": capacities_schema(),
                            "resource_key": { "type": "string" },
                            "project_buffer_pct": { "type": "number", "minimum": 0, "maximum": 100 }
                        },
                        "required": ["capacities"],
                        "additionalProperties": false
                    },
                    "monte_carlo": {
                        "type": "object",
                        "description": "Run Monte Carlo on every variant (P80 then comes from it).",
                        "properties": {
                            "iterations": { "type": "integer", "minimum": 1, "maximum": 50000 },
                            "seed": { "type": "integer", "minimum": 0 }
                        },
                        "additionalProperties": false
                    },
                    "weights": weights_schema(),
                    "risk": risk_schema()
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_BASELINE),
            Cow::Borrowed(
                "Freeze the plan's current CPM schedule (earliest start/finish), or with \
                 capacities its levelled schedule, and budgets \
                 (effort basis x metadata.cost_rate) as its next numbered baseline for earned \
                 value. The first baseline is number 1; re-baselining needs a non-blank \
                 `reason` (INVALID_GRAPH otherwise) and keeps actuals and snapshots. \
                 Without `calendar`, a re-baseline keeps the previous baseline's calendar \
                 (the first baseline counts wall-clock hours); `calendar: null` clears it, \
                 and a map with a `default` entry gives each resource its own calendar. \
                 capacities, resource_key and project_buffer_pct are reused the same way; \
                 schedule: \"cpm\" returns to a CPM baseline. `backfill_from` (RFC 3339) \
                 sets the baseline's `start` retroactively and marks it `backfilled: true` \
                 (reported by plan.ev); it must not be in the future or before the plan's \
                 creation time (INVALID_VALUE). Execution-side: the plan must be its line's \
                 selected, unarchived variant (VARIANT_NOT_SELECTED / ARCHIVE_REFUSED). \
                 Audited as plan.ev.baselined. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "start": { "type": "string", "format": "date-time", "description": "RFC 3339 instant the PV clock starts from; defaults to now." },
                    "calendar": baseline_calendar_schema(),
                    "reason": { "type": "string", "maxLength": 2048, "description": "Why the plan is re-baselined; required when a baseline exists." },
                    "backfill_from": { "type": "string", "format": "date-time", "description": "RFC 3339 instant to use as the baseline's start, marking it backfilled; must not be in the future or before the plan's creation time." },
                    "capacities": {
                        "type": "object",
                        "description": "Freeze the capacity-levelled schedule plan.schedule computes for these units per resource (INVALID_CAPACITIES as there). Omitted on a re-baseline: the previous levelled baseline's capacities.",
                        "additionalProperties": { "type": "integer", "minimum": 0 }
                    },
                    "resource_key": { "type": "string", "description": "Metadata key naming a deliverable's resource (default \"owner\"); also selects per-resource calendar entries. INVALID_VALUE when it has no effect." },
                    "project_buffer_pct": { "type": "number", "description": "Project buffer percentage 0..100 (default 25), recorded and reported, never added to PV. INVALID_VALUE outside 0..100 or when it has no effect." },
                    "schedule": { "type": "string", "enum": ["cpm", "levelled"], "description": "Force the frozen schedule: levelled needs capacities (given or inherited); cpm drops levelling and refuses capacities. Omitted: levelled when capacities resolve, else cpm." }
                })),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_EV),
            Cow::Borrowed(
                "Earned-value report against the plan's latest baseline as of `as_of` \
                 (default now). `as_of` is the PV status date; EV and AC reflect progress \
                 and actuals recorded up to the moment the call runs. Returns BAC, PV, EV, \
                 AC, SV, CV, SPI, CPI, EAC, ETC, VAC, TCPI, per-deliverable rows (a \
                 baselined deliverable later removed by plan.revise has status `removed` \
                 and keeps the percent it had earned: 100 if complete), critical float \
                 consumed, SPI_BELOW_0_9 / CPI_BELOW_0_9 alerts from the two latest \
                 stored non-backfilled snapshots (by as_of) of the current baseline, and \
                 deliverables added since the baseline. AC counts every recorded hour of \
                 the plan, including removed and unbaselined deliverables (rate 1 when the \
                 baseline has no row). A \
                 ratio whose denominator is 0 is null and explained in `undefined`. \
                 `backfilled` is true when the baseline was taken with `backfill_from`. \
                 Read-only; works on any variant. \
                 NOT_BASELINED before plan.baseline. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "as_of": { "type": "string", "format": "date-time", "description": "RFC 3339 PV status date; defaults to now. EV and AC are always as recorded when the call runs." }
                })),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_SNAPSHOT),
            Cow::Borrowed(
                "Compute the earned-value report (as plan.ev) and append it as a \
                 snapshot. `as_of` is the PV status date; EV and AC are the progress \
                 recorded when the call runs, so a snapshot whose as_of is more than an \
                 hour before its taken_at is marked `backfilled: true` and ignored by \
                 alerts. Returns the snapshot summary (alerts consider this snapshot and \
                 the latest earlier non-backfilled one by as_of of the current baseline) \
                 and an export \
                 of the newest 100 snapshots by as_of, oldest first (an older backfill \
                 is counted but not listed): a list of \
                 summaries (format json, default) or a Markdown table with columns \
                 date, PV, EV, AC, SPI, CPI, EAC (format markdown). \
                 Execution-side like plan.baseline. NOT_BASELINED before plan.baseline. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "as_of": { "type": "string", "format": "date-time", "description": "RFC 3339 PV status date; defaults to now. EV and AC are always as recorded when the call runs." },
                    "format": { "type": "string", "enum": ["json", "markdown"], "description": "Export format (default json)." }
                })),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_REVIEW),
            Cow::Borrowed(
                "Optional AI review of a graph, stored plan, or plan file (read-only; \
                 provide exactly one of graph, plan_id, or path). Lint always runs; \
                 lint errors return status invalid_graph without calling the judge. \
                 Otherwise one batched call to Jev (calibrated judgments, via \
                 OpenRouter) asks up to max_questions (1..64, default 64) questions \
                 about likely false or missing dependencies, split and interface-split \
                 candidates and crash options; findings carry advisory probabilities. \
                 Proposals are plan.fork edit lists, each verified by simulate (lint \
                 clean, makespan shorter) and ranked by hours_saved / max(cost, 1). \
                 Without an OpenRouter key (or with an unusable LLM configuration) \
                 status is review_unavailable with a reason, plus lint. The plan graph \
                 (ids, descriptions, metadata) is sent to OpenRouter.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_selector_schema(),
                    "plan_id": plan_id_schema(),
                    "path": path_schema(),
                    "capacities": {
                        "type": "object",
                        "description": "Optional: level the plan so makespans account for resources (same rules as plan.schedule capacities).",
                        "additionalProperties": { "type": "integer", "minimum": 0 }
                    },
                    "resource_key": { "type": "string", "description": "Metadata key naming a deliverable's resource (default \"owner\"); requires capacities." },
                    "project_buffer_pct": { "type": "number", "minimum": 0, "maximum": 100, "description": "Project buffer percentage (default 25); requires capacities." },
                    "max_questions": { "type": "integer", "minimum": 1, "maximum": 64, "description": "Question cap for the single Jev call (default 64); extra candidates are dropped and truncated is true." },
                    "scope": { "type": "string", "enum": ["full", "critical_path"], "description": "full (default) asks every kind. critical_path asks only false_dependency, only on edges between zero-float deliverables; re-run after applying a fix until the reported critical_path stops changing." }
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_OVERVIEW),
            Cow::Borrowed(
                "Read-only, deterministic snapshot of one plan at as_of (default now): \
                 what plan.status, plan.get and plan.ev say, joined (schema \
                 cpm-planner/overview/v1): plan identity, counts, the EV headline, \
                 critical_path_hours, and bounded sections {total, omitted, items} for \
                 critical_path (remaining hours, milestones fed), milestones, ready \
                 (action acquire/accept/operator, float, file_conflicts), blocked \
                 (class dependency/manual/external/gate, waiting_on, root_blockers), \
                 leases, attention, and stale_evidence; every entry carries its evidence \
                 status (current/stale/unknown/unbound/none). detail brief (default, 10 \
                 per list) or full (100, adds chains, es/ef and owned files); limit \
                 1..1000; filter {owner, milestone} narrows the lists only (an unknown \
                 milestone is DELIVERABLE_NOT_FOUND, a non-milestone INVALID_VALUE). \
                 evidence_target judges every evidence record against one identity \
                 (malformed: INVALID_EVIDENCE). format json (default) or markdown. \
                 No AI or network call; never writes. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "as_of": { "type": "string", "format": "date-time", "description": "RFC 3339 instant of the whole snapshot (EV status date; leases judged against it); defaults to now." },
                    "detail": { "type": "string", "enum": ["brief", "full"], "description": "brief (default) or full." },
                    "limit": read_limit_schema("default 10 brief, 100 full"),
                    "filter": {
                        "type": "object",
                        "description": "Narrow the lists; counts, EV and critical_path_hours still describe the whole plan.",
                        "properties": {
                            "owner": { "type": "string", "description": "Keep entries whose metadata.owner equals this." },
                            "milestone": { "type": "string", "description": "Keep that milestone and the deliverables it waits on." }
                        },
                        "additionalProperties": false
                    },
                    "evidence_target": identity_schema(),
                    "format": read_format_schema()
                })),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_EXPLAIN),
            Cow::Borrowed(
                "Read-only, deterministic: why one deliverable is not moving and what \
                 completing it changes (schema cpm-planner/explain/v1). With \
                 deliverable_id: its state (complete/leased/in_progress/ready/blocked/\
                 failed), the blocker class, waiting_on, root_blockers and the driving \
                 chain, unlocks (what becomes ready when it completes), the milestones \
                 it feeds with slack_hours, and a one-sentence critical_path_impact. \
                 Always: next_work, every ready or blocked deliverable in exactly one \
                 class (ready_critical, ready_slack, blocked_dependency, blocked_manual, \
                 blocked_external, blocked_gate, file_conflicting). An unknown id is \
                 DELIVERABLE_NOT_FOUND; limit 1..1000 (default 10). format json \
                 (default) or markdown. Agrees with plan.overview at the same as_of. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "deliverable_id": { "type": "string", "description": "The deliverable to explain; omitted, the response has only next_work." },
                    "as_of": { "type": "string", "format": "date-time", "description": "RFC 3339 snapshot instant; defaults to now." },
                    "limit": read_limit_schema("default 10"),
                    "format": read_format_schema()
                })),
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_OPTIMIZE),
            Cow::Borrowed(
                "Offline, deterministic plan optimization (read-only; no model, \
                 provider or network call; provide exactly one of graph, plan_id, or \
                 path). Proposes plan.fork edit lists that make the plan shorter, \
                 cheaper or simpler: merge (same-owner deliverables sharing a file), \
                 false_dependency, parallel_cohort, gate_consolidation, gate_bypass, \
                 relationship_type (fs to ss + lag from metadata.available_at), \
                 fan_in_union (FAN_IN_CARAVAN) and pool_route (a cheaper \
                 metadata.modes pool within free float); no candidate ever makes \
                 the graph cyclic. \
                 Each proposal is checked by lint, the schedule and simulate, keeps \
                 every acceptance criterion, gate, milestone, approval, interface \
                 contract and owned file, never lengthens the makespan (the leveled one \
                 with capacities) or adds effort, and is ranked by score; rejected \
                 candidates are reported with their reasons. Optional capacities, \
                 resource_key and project_buffer_pct level every candidate (as \
                 plan.schedule); max_proposals caps proposals (default 32). A graph \
                 that does not simulate is INVALID_GRAPH:. Optional risk adds the \
                 baseline's IDesign risk summary and actions as `risk`. Run it before \
                 the optional AI plan.review.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_selector_schema(),
                    "plan_id": plan_id_schema(),
                    "path": path_schema(),
                    "capacities": capacities_schema(),
                    "resource_key": { "type": "string", "description": "Metadata key naming a deliverable's resource (default \"owner\"); requires capacities." },
                    "project_buffer_pct": { "type": "number", "minimum": 0, "maximum": 100, "description": "Project buffer percentage (default 25); requires capacities." },
                    "max_proposals": { "type": "integer", "minimum": 1, "description": "Most proposals returned (default 32); truncated is true when more were found." },
                    "risk": risk_schema()
                },
                "additionalProperties": false
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_REFRESH_EVIDENCE),
            Cow::Borrowed(
                "Append-only evidence lifecycle of a Complete deliverable, without a \
                 lease and without reopening it or changing its definition. \
                 action refresh records re-verified evidence (a record, checked as a \
                 closing record: scope, declared scope, a gate's candidate); action \
                 invalidate withdraws the newest evidence, so gates naming the \
                 deliverable as metadata.candidate refuse to close (EVIDENCE_STALE \
                 on invalidated) until a refresh. Each stored entry carries via \
                 refresh|invalidate, previous_identity and reason; history is never \
                 rewritten. Retrying the same refresh (same identity as the newest) \
                 or invalidation is a no-op with changed: false. expected_latest is a \
                 compare-and-set on the newest identity digest (\"none\" for none); a \
                 mismatch is EVIDENCE_CONFLICT naming the current one. A deliverable \
                 that is not Complete is INVALID_VALUE. Returns changed, \
                 evidence_recorded, previous_identity, latest_identity, status, \
                 stale_consumers (gates verifying it whose evidence is not current \
                 against the latest identity) and next_action. Audited. \
                 Select the plan by plan_id, plan line name, or active: true.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": with_plan_selector(json!({
                    "deliverable_id": { "type": "string", "description": "The Complete deliverable (alias: id)." },
                    "caller_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["refresh", "invalidate"] },
                    "evidence": evidence_schema("The re-verified evidence record; required for refresh (a note is INVALID_EVIDENCE), refused for invalidate."),
                    "reason": { "type": "string", "minLength": 1, "maxLength": 2048, "description": "Why the evidence changed or was withdrawn; stored with the entry." },
                    "expected_latest": { "type": "string", "description": "Compare-and-set: the newest evidence identity digest you last saw (previous_identity/latest_identity of an earlier response), or \"none\"." }
                })),
                "required": ["deliverable_id", "caller_id", "action", "reason"]
            })),
        ),
        Tool::new(
            Cow::Borrowed(TOOL_CRASH),
            Cow::Borrowed(
                "Offline, deterministic least-cost crashing across executor pools \
                 (read-only; no model or network call). Deliverables declare \
                 alternative modes in metadata.modes [{pool, duration_hours?, \
                 estimate?, cost}] (cost unit: metadata.cost_unit, default \"units\"). \
                 Every crashable deliverable starts in its cheapest mode; then, while the \
                 makespan (levelled with capacities) misses the target, the critical or \
                 near-critical deliverable with the least cost slope (Δcost / \
                 Δduration) moves to a faster mode, kept only when the re-levelled \
                 makespan shrinks (a crash that saturates a pool is rejected and \
                 reported). Manual, gate, contract, milestone and child-plan \
                 deliverables never change. Provide exactly one of graph, plan_id, \
                 plan (line name) or path, and exactly one of target_hours or \
                 target_finish (RFC 3339, needs start). Returns {target_hours, met, \
                 makespan, cost, cost_unit, assignment, curve (time-cost points), \
                 rejected, edits}; edits feed plan.fork unchanged. A graph that does \
                 not simulate is INVALID_GRAPH:; malformed modes are INVALID_VALUE:.",
            ),
            schema_object(json!({
                "type": "object",
                "properties": {
                    "graph": graph_selector_schema(),
                    "plan_id": plan_id_schema(),
                    "plan": { "type": "string", "description": "Plan line name; its selected variant is crashed." },
                    "project": { "type": "string", "description": "Project of plan; defaults to the discovered root." },
                    "path": path_schema(),
                    "target_hours": { "type": "number", "minimum": 0, "description": "Makespan to reach, hours (wall-clock hours from start with calendars)." },
                    "target_finish": { "type": "string", "format": "date-time", "description": "RFC 3339 finish to reach; requires start." },
                    "capacities": capacities_schema(),
                    "resource_key": { "type": "string", "description": "Metadata key naming a deliverable's pool (default \"owner\"); requires capacities." },
                    "project_buffer_pct": { "type": "number", "minimum": 0, "maximum": 100, "description": "Project buffer percentage (default 25); requires capacities." },
                    "calendars": schedule_calendar_schema(),
                    "start": schedule_start_schema(),
                    "near_critical_hours": { "type": "number", "minimum": 0, "description": "Total float up to which a deliverable may be crashed (default 10% of the CPM makespan)." }
                },
                "additionalProperties": false
            })),
        ),
    ]
}

/// Convert a `serde_json::Value` (always built from an object literal in
/// this file) into the `Arc<JsonObject>` rmcp expects for `input_schema`.
fn schema_object(value: Value) -> Arc<rmcp::model::JsonObject> {
    // Invariant: every caller passes a `json!({ ... })` object literal.
    // `debug_assert!` so dev/test builds crash loudly if a future edit drops
    // a non-object literal here; production retains the no-panic fallback
    // to satisfy `clippy::unwrap_used`.
    debug_assert!(
        value.is_object(),
        "schema_object expects an object literal; got non-object"
    );
    let obj = match value.as_object() {
        Some(o) => o.clone(),
        None => serde_json::Map::new(),
    };
    Arc::new(obj)
}

// ---------------------------------------------------------------------------
// PlanServer
// ---------------------------------------------------------------------------

/// The `provider` a review reports when the direct OpenRouter path is the
/// selected provider (the default, with or without a key).
const PROVIDER_DIRECT: &str = "direct";
/// The `provider` a review reports when `CPM_REVIEW_PROVIDER` turned review
/// off, or named no known provider.
const PROVIDER_DISABLED: &str = "disabled";

/// What `plan.review` judges with, fixed when the server is built.
#[derive(Clone)]
enum ReviewJudge {
    Model(Arc<dyn JudgmentModel>),
    /// The direct provider with no key.
    NotConfigured,
    /// Unusable configuration: the provider it was meant for and the
    /// key-free reason to report.
    Unusable {
        provider: &'static str,
        reason: String,
    },
}

impl ReviewJudge {
    fn as_judge(&self) -> Judge<'_> {
        match self {
            Self::Model(model) => Judge::Model(model.as_ref()),
            Self::NotConfigured => Judge::NotConfigured,
            Self::Unusable { reason, .. } => Judge::ConfigError(reason),
        }
    }

    /// The review provider: `direct`, `command` or `disabled`, reported by
    /// every review whatever its outcome.
    fn provider(&self) -> &'static str {
        match self {
            Self::Model(model) => model.provider(),
            Self::NotConfigured => PROVIDER_DIRECT,
            Self::Unusable { provider, .. } => provider,
        }
    }

    fn configured_model(&self) -> Option<String> {
        match self {
            Self::Model(model) => model.model_id(),
            Self::NotConfigured | Self::Unusable { .. } => None,
        }
    }
}

/// MCP server façade exposing a [`BasicCpmPlanner`] over thirty tools.
#[derive(Clone)]
pub struct PlanServer {
    planner: Arc<BasicCpmPlanner>,
    durable_state: Option<Value>,
    server_name: String,
    server_version: String,
    judge: ReviewJudge,
    /// [`MAX_CONCURRENT_REVIEWS`] permits, shared by every clone.
    review_slots: Arc<tokio::sync::Semaphore>,
}

impl PlanServer {
    /// Build a server backed by the supplied planner.
    pub fn new(planner: Arc<BasicCpmPlanner>) -> Self {
        Self {
            planner,
            durable_state: None,
            server_name: "cpm-planner".to_string(),
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            judge: ReviewJudge::NotConfigured,
            review_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REVIEWS)),
        }
    }

    /// Attach startup durable-state provenance to every tool response. The
    /// production binary supplies it; direct library users retain the stable
    /// response shape unless they explicitly opt in.
    pub fn with_durable_state_report(mut self, report: crate::StateOpenReport) -> Self {
        self.durable_state = Some(json!(report));
        self
    }

    /// Set `plan.review`'s judge: `None` means no key is configured (the
    /// default). Tests inject a fake here.
    pub fn with_judge(mut self, judge: Option<Arc<dyn JudgmentModel>>) -> Self {
        self.judge = judge.map_or(ReviewJudge::NotConfigured, ReviewJudge::Model);
        self
    }

    /// Set `plan.review`'s judge from [`LlmConfig::from_env`]'s result, read
    /// once at startup: a key builds a [`JevJudge`]; no key leaves review
    /// unavailable; a [`ConfigError`] is logged (it never carries the key)
    /// and review reports [`ConfigError::review_reason`]. Never fails, so an
    /// LLM misconfiguration cannot stop the server.
    pub fn with_llm_config(mut self, config: Result<Option<LlmConfig>, ConfigError>) -> Self {
        self.judge = match config {
            Ok(Some(config)) => {
                tracing::info!(
                    model = config.jev_model(),
                    endpoint = ?config.jev_endpoint_host(),
                    "plan.review enabled"
                );
                ReviewJudge::Model(Arc::new(JevJudge::new(&config)))
            }
            Ok(None) => {
                tracing::info!("no OpenRouter key configured; plan.review is unavailable");
                ReviewJudge::NotConfigured
            }
            Err(err) => {
                // Only the key-free reason: it names the variable, never
                // its value or the key-file path.
                let reason = err.review_reason();
                tracing::warn!(%reason, "LLM configuration unusable; plan.review is unavailable");
                ReviewJudge::Unusable {
                    provider: PROVIDER_DIRECT,
                    reason,
                }
            }
        };
        self
    }

    /// Configure `plan.review` from the selected provider. A configured
    /// provider never falls back to another: the direct route reads the
    /// scoped TypeSafe settings through `direct_config`, and an unusable or
    /// disabled provider leaves review unavailable with a stable reason.
    pub fn with_review_provider(
        mut self,
        provider: Result<ReviewProvider, ConfigError>,
        direct_config: impl FnOnce() -> Result<Option<LlmConfig>, ConfigError>,
    ) -> Self {
        match provider {
            Ok(ReviewProvider::Direct) => return self.with_typesafe_config(direct_config()),
            Ok(ReviewProvider::Command(config)) => {
                tracing::info!("plan.review delegated to the configured command adapter");
                self.judge = ReviewJudge::Model(Arc::new(CommandJudge::new(config)));
            }
            Ok(ReviewProvider::Disabled) => {
                self.judge = ReviewJudge::Unusable {
                    provider: PROVIDER_DISABLED,
                    reason: "plan.review disabled by CPM_REVIEW_PROVIDER".into(),
                };
            }
            Err(err) => {
                let reason = err.review_reason();
                tracing::warn!(%reason, "review provider unusable; plan.review is unavailable");
                self.judge = ReviewJudge::Unusable {
                    provider: unusable_provider(&err),
                    reason,
                };
            }
        }
        self
    }

    /// Set `plan.review`'s judge for `CPM_REVIEW_PROVIDER=typesafe` from
    /// [`LlmConfig::typesafe_from_env`]'s result: a TypeSafe key builds a
    /// [`JevJudge`] on TypeSafe's API; no key leaves review unavailable with
    /// [`crate::llm::TYPESAFE_NO_KEY_REASON`]; a [`ConfigError`] reports its
    /// key-free reason. Every outcome reports provider `typesafe`, and none
    /// falls back to OpenRouter.
    pub fn with_typesafe_config(mut self, config: Result<Option<LlmConfig>, ConfigError>) -> Self {
        let provider = crate::llm::PROVIDER_TYPESAFE;
        self.judge = match config {
            Ok(Some(config)) => {
                tracing::info!(
                    model = config.jev_model(),
                    endpoint = ?config.jev_endpoint_host(),
                    "plan.review enabled on TypeSafe's API"
                );
                ReviewJudge::Model(Arc::new(JevJudge::new(&config)))
            }
            Ok(None) => {
                tracing::info!("no TypeSafe key configured; plan.review is unavailable");
                ReviewJudge::Unusable {
                    provider,
                    reason: crate::llm::TYPESAFE_NO_KEY_REASON.to_string(),
                }
            }
            Err(err) => {
                let reason = err.review_reason();
                tracing::warn!(%reason, "TypeSafe configuration unusable; plan.review is unavailable");
                ReviewJudge::Unusable { provider, reason }
            }
        };
        self
    }

    /// Override the advertised server identity. Defaults to
    /// `("cpm-planner", CARGO_PKG_VERSION)`.
    pub fn with_identity(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.server_name = name.into();
        self.server_version = version.into();
        self
    }

    /// Borrow the inner planner. Tests use this to set up state directly
    /// (e.g. submit a plan, then drive `acquire_cohort` via MCP).
    pub fn planner(&self) -> &Arc<BasicCpmPlanner> {
        &self.planner
    }

    /// The planner's project root ([`BasicCpmPlanner::project_root`], the
    /// single source of truth), or `INVALID_PATH` when there is none and the
    /// tool needs one. Path-based tools read and write under
    /// `<root>/.cpm-planner/plans/`; the default project key is
    /// `root.project_key()`.
    fn project_root(&self) -> Result<&ProjectRoot, McpError> {
        self.planner.project_root().ok_or_else(|| {
            McpError::internal_error(
                "INVALID_PATH: no project root (set CPM_PROJECT_ROOT or run inside a repo)",
                None,
            )
        })
    }

    /// The default project key: the discovered root's canonical path.
    fn default_project(&self) -> Result<String, McpError> {
        Ok(self.project_root()?.project_key())
    }

    /// Resolve the plan selector shared by the execution and portfolio
    /// tools: exactly one of `plan_id`, `plan` (a line name) or
    /// `active: true`, with an optional `project` for `plan`/`active` (which
    /// defaults to [`Self::default_project`]). Mismatches are
    /// `invalid_params`; [`Planner::resolve_plan`] otherwise maps
    /// `NO_ACTIVE_PLAN` / `AMBIGUOUS_ACTIVE_PLAN` / `PLAN_NOT_FOUND`
    /// through unchanged.
    async fn resolve_plan_selector(
        &self,
        plan_id: Option<String>,
        plan: Option<String>,
        active: bool,
        project: Option<String>,
    ) -> Result<PlanId, McpError> {
        let supplied = [plan_id.is_some(), plan.is_some(), active]
            .iter()
            .filter(|present| **present)
            .count();
        if supplied != 1 {
            return Err(McpError::invalid_params(
                "provide exactly one of plan_id, plan, or active: true",
                None,
            ));
        }
        if plan_id.is_some() && project.is_some() {
            return Err(McpError::invalid_params(
                "project applies only to plan or active",
                None,
            ));
        }
        let reference = match (plan_id, plan, active) {
            (Some(plan_id), None, false) => PlanRef::Id(PlanId(plan_id)),
            (None, Some(name), false) => PlanRef::Line {
                project: self.selector_project(project)?,
                name,
            },
            (None, None, true) => PlanRef::Active {
                project: self.selector_project(project)?,
            },
            // `supplied == 1` guarantees exactly one arm above.
            _ => {
                return Err(McpError::invalid_params(
                    "provide exactly one of plan_id, plan, or active: true",
                    None,
                ));
            }
        };
        self.planner
            .resolve_plan(reference)
            .await
            .map_err(planner_error_to_mcp)
    }

    /// The project for a `plan`/`active` selector: the explicit key or the
    /// discovered root's key.
    fn selector_project(&self, project: Option<String>) -> Result<String, McpError> {
        match project {
            Some(project) => Ok(project),
            None => self.default_project(),
        }
    }

    /// Resolve the read-only analysis tools' graph selector: exactly one of
    /// an inline `graph`, a stored `plan_id`, or a plan-file `path`; any
    /// other combination is an invalid-params error.
    async fn resolve_graph(
        &self,
        graph: Option<PlanGraph>,
        plan_id: Option<String>,
        path: Option<String>,
    ) -> Result<PlanGraph, McpError> {
        let supplied = [graph.is_some(), plan_id.is_some(), path.is_some()]
            .iter()
            .filter(|present| **present)
            .count();
        if supplied != 1 {
            return Err(McpError::invalid_params(
                "provide exactly one of graph, plan_id, or path",
                None,
            ));
        }
        match (graph, plan_id, path) {
            (Some(graph), None, None) => Ok(graph),
            (None, Some(plan_id), None) => {
                let definition = self
                    .planner
                    .get_plan(&PlanId(plan_id))
                    .await
                    .map_err(planner_error_to_mcp)?;
                Ok(definition.graph)
            }
            (None, None, Some(path)) => {
                let root = self.project_root()?;
                let file = root
                    .resolve_plan_file(&path)
                    .map_err(planner_error_to_mcp)?;
                let (graph, _) = root.read_graph(&file).map_err(planner_error_to_mcp)?;
                Ok(graph)
            }
            // `supplied == 1` guarantees one of the arms above.
            _ => Err(McpError::invalid_params(
                "provide exactly one of graph, plan_id, or path",
                None,
            )),
        }
    }

    /// The `calendar` and `start` arguments of `plan.schedule` and
    /// `plan.simulate` (`docs/calendars.md`, section 3.1): `None` without a
    /// calendar (then `start` is ignored and the output is exactly the
    /// calendar-free one). `start` defaults to the planner clock. A single
    /// calendar that does not decode is `invalid_params`, as a typed
    /// calendar argument is; every other refusal keeps its planner code.
    fn schedule_calendar(
        &self,
        calendar: Option<Value>,
        start: Option<UtcDateTime>,
    ) -> Result<Option<ScheduleCalendar>, McpError> {
        let Some(calendar) = calendar else {
            return Ok(None);
        };
        let spec = parse_calendar_arg(&calendar)?;
        let start = start.unwrap_or_else(|| self.planner.now());
        Ok(Some(ScheduleCalendar::new(spec, start)))
    }

    /// Serve the MCP surface over stdio. Blocks until the peer disconnects.
    ///
    /// No SIGINT/drain handling is wired here yet; a future revision can
    /// adopt the cancellation-token pattern from
    /// `crates/praxec/src/main.rs::serve` if graceful shutdown becomes
    /// necessary for operators spawning this binary as a long-running child.
    pub async fn serve_stdio(self) -> anyhow::Result<()> {
        let service = self.serve(stdio()).await?;
        service.waiting().await?;
        Ok(())
    }

    /// Transport-free dispatch entry point. Tests call this directly to
    /// exercise each tool without spinning up a stdio transport.
    ///
    /// Behaviour matches what `ServerHandler::call_tool` does, minus the
    /// `CallToolResult` wrapping.
    pub async fn dispatch_call(&self, request: CallToolRequestParams) -> Result<Value, McpError> {
        let args: Value = request
            .arguments
            .as_ref()
            .map(|m| Value::Object(m.clone()))
            .unwrap_or_else(|| json!({}));

        let result = match request.name.as_ref() {
            TOOL_SUBMIT => self.handle_submit(args).await,
            TOOL_ACQUIRE_COHORT => self.handle_acquire_cohort(args).await,
            TOOL_HEARTBEAT => self.handle_heartbeat(args).await,
            TOOL_MARK_STATUS => self.handle_mark_status(args).await,
            TOOL_STATUS => self.handle_status(args).await,
            TOOL_GET => self.handle_get(args).await,
            TOOL_FORCE_RELEASE => self.handle_force_release(args).await,
            TOOL_ACCEPT => self.handle_accept(args).await,
            TOOL_LINT => self.handle_lint(args).await,
            TOOL_SCHEDULE => self.handle_schedule(args).await,
            TOOL_SIMULATE => self.handle_simulate(args).await,
            TOOL_RELEASE_COMPILE => {
                let parsed: ReleaseCompileArgs = parse_args(args)?;
                to_value(
                    &run_blocking(move || crate::release_dag::compile(&parsed.workflow)).await?,
                )
            }
            TOOL_RELEASE_DIFF => {
                let parsed: ReleaseDiffArgs = parse_args(args)?;
                to_value(
                    &run_blocking(move || {
                        crate::release_dag::diff(&parsed.workflow, &parsed.graph)
                    })
                    .await?,
                )
            }
            TOOL_SYNC => self.handle_sync(args).await,
            TOOL_LIST => self.handle_list(args).await,
            TOOL_EXPORT => self.handle_export(args).await,
            TOOL_REVISE => self.handle_revise(args).await,
            TOOL_FORK => self.handle_fork(args).await,
            TOOL_SELECT => self.handle_select(args).await,
            TOOL_ARCHIVE => self.handle_archive(args).await,
            TOOL_COMPARE => self.handle_compare(args).await,
            TOOL_BASELINE => self.handle_baseline(args).await,
            TOOL_EV => self.handle_ev(args).await,
            TOOL_SNAPSHOT => self.handle_snapshot(args).await,
            TOOL_REVIEW => self.handle_review(args).await,
            TOOL_OVERVIEW => self.handle_overview(args).await,
            TOOL_EXPLAIN => self.handle_explain(args).await,
            TOOL_OPTIMIZE => self.handle_optimize(args).await,
            TOOL_REFRESH_EVIDENCE => self.handle_refresh_evidence(args).await,
            TOOL_CRASH => self.handle_crash(args).await,
            other => Err(McpError::invalid_params(
                format!(
                    "Unknown tool '{other}'. Available: {}.",
                    PLAN_TOOL_NAMES.join(", ")
                ),
                None,
            )),
        };
        result.map(|mut value| {
            if let (Some(report), Some(object)) = (&self.durable_state, value.as_object_mut()) {
                object.insert("durable_state".to_string(), report.clone());
            }
            value
        })
    }

    // -------------------------------------------------------------------
    // Per-tool handlers
    // -------------------------------------------------------------------

    async fn handle_submit(&self, args: Value) -> Result<Value, McpError> {
        let parsed: SubmitArgs = parse_args(args)?;
        match parsed.name {
            None => {
                let plan_id = self
                    .planner
                    .submit_plan(parsed.graph)
                    .await
                    .map_err(planner_error_to_mcp)?;
                to_value(&SubmitResponse { plan_id: plan_id.0 })
            }
            Some(name) => {
                let project = match parsed.project {
                    Some(project) => project,
                    None => self.default_project()?,
                };
                let variant = parsed.variant.unwrap_or_else(|| "main".to_string());
                let outcome = self
                    .planner
                    .sync_plan(SyncRequest::new(project, name, variant, parsed.graph))
                    .await
                    .map_err(planner_error_to_mcp)?;
                to_value(&outcome)
            }
        }
    }

    async fn handle_acquire_cohort(&self, args: Value) -> Result<Value, McpError> {
        let parsed: AcquireCohortArgs = parse_args(args)?;
        if parsed.ids.as_ref().is_some_and(Vec::is_empty) {
            return Err(McpError::invalid_params(
                "ids must be non-empty when provided",
                None,
            ));
        }
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let max_count = parsed
            .max_count
            .unwrap_or_else(|| parsed.ids.as_ref().map_or(1, Vec::len));
        let mut request = AcquireRequest::new(plan_id, CallerId(parsed.caller_id), max_count);
        if let Some(ids) = parsed.ids {
            request = request.with_ids(ids);
        }
        if let Some(filter) = parsed.filter.and_then(|f| f.metadata) {
            request = request.with_metadata_filter(filter);
        }
        if let Some(ttl) = ttl_from_seconds(parsed.ttl_seconds)? {
            request = request.with_ttl(ttl);
        }
        if let Some(thread) = parsed.thread {
            request = request.with_thread(thread);
        }
        if let Some(seconds) = parsed.affinity_seconds {
            request = request.with_affinity_seconds(seconds);
        }
        let cohort: Cohort = self
            .planner
            .acquire_cohort(request)
            .await
            .map_err(planner_error_to_mcp)?;
        // A SCALAR termination signal for declarative cohort drivers: a
        // state-machine guard-expr (e.g. praxec's) can't test array
        // emptiness and fails-fast on a missing path, so a loop that calls
        // acquire_cohort repeatedly until the plan is drained guards on
        // `exhausted == true` rather than inspecting `rows`. True when this
        // acquisition returned no rows (nothing ready / all complete).
        let exhausted = cohort.rows.is_empty();
        let blocked_count = cohort.blocked.len();
        let needs_operator = cohort.blocked.iter().any(|b| b.code == "LAPSE_LIMIT");
        let mut value = to_value(&cohort)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("exhausted".to_string(), Value::Bool(exhausted));
            obj.insert("blocked_count".to_string(), json!(blocked_count));
            obj.insert("needs_operator".to_string(), Value::Bool(needs_operator));
        }
        Ok(value)
    }

    async fn handle_heartbeat(&self, args: Value) -> Result<Value, McpError> {
        let parsed: HeartbeatArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let mut request =
            HeartbeatRequest::new(plan_id, parsed.deliverable_id, CallerId(parsed.caller_id));
        if let Some(ttl) = ttl_from_seconds(parsed.ttl_seconds)? {
            request = request.with_ttl(ttl);
        }
        self.planner
            .heartbeat(request)
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&OkResponse::new())
    }

    async fn handle_mark_status(&self, args: Value) -> Result<Value, McpError> {
        let parsed: MarkStatusArgs = parse_args(args)?;
        let evidence = parsed
            .evidence
            .map(EvidenceArg::into_evidence)
            .transpose()?;
        crate::planner::validate_actuals(
            &parsed.status,
            parsed.earned_pct,
            parsed.actual_effort_hours,
            evidence.as_ref().and_then(Evidence::as_note),
        )
        .map_err(planner_error_to_mcp)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let mut request = MarkStatusRequest::new(
            plan_id,
            parsed.deliverable_id,
            CallerId(parsed.caller_id),
            parsed.status,
        );
        // Validated above: the percent is an integer 0..=100 and the hours
        // fit an f32.
        if let Some(pct) = parsed.earned_pct {
            request = request.with_earned_pct(pct as u8);
        }
        if let Some(hours) = parsed.actual_effort_hours {
            request = request.with_actual_effort_hours(hours as f32);
        }
        if let Some(evidence) = evidence {
            request = request.with_evidence(evidence);
        }
        let baseline_taken = self
            .planner
            .mark_status(request)
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&OkResponse::with_baseline_taken(baseline_taken))
    }

    async fn handle_status(&self, args: Value) -> Result<Value, McpError> {
        let parsed: StatusArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let status: PlanStatus = self
            .planner
            .status(&plan_id)
            .await
            .map_err(planner_error_to_mcp)?;
        let near = crate::schedule::near_critical(&status.schedule, None);
        let mut value = to_value(&status)?;
        value["near_critical"] = to_value(&near)?;
        // Contract blast radius (#164), present only for plans with contracts.
        let definition = self
            .planner
            .get_plan(&plan_id)
            .await
            .map_err(planner_error_to_mcp)?;
        if let (Some(object), Some(contracts)) = (
            value.as_object_mut(),
            crate::lint_rules::contract_summary(&definition.graph),
        ) {
            object.insert("contracts".to_string(), to_value(&contracts)?);
        }
        Ok(value)
    }

    async fn handle_get(&self, args: Value) -> Result<Value, McpError> {
        let parsed: GetArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let definition: PlanDefinition = self
            .planner
            .get_plan(&plan_id)
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&definition)
    }

    async fn handle_accept(&self, args: Value) -> Result<Value, McpError> {
        let parsed: AcceptArgs = parse_args(args)?;
        let evidence = parsed.evidence.into_evidence()?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let outcome = self
            .planner
            .accept_with_outcome(
                AcceptRequest::new(plan_id, parsed.deliverable_id, parsed.accepted_by, evidence)
                    .override_lock(parsed.override_lock),
            )
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&AcceptResponse { ok: true, outcome })
    }

    async fn handle_refresh_evidence(&self, args: Value) -> Result<Value, McpError> {
        let parsed: RefreshEvidenceArgs = parse_args(args)?;
        let evidence = parsed
            .evidence
            .map(EvidenceArg::into_evidence)
            .transpose()?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let outcome = self
            .planner
            .refresh_evidence(crate::plan::RefreshEvidenceRequest {
                plan_id,
                deliverable_id: parsed.deliverable_id,
                caller_id: CallerId(parsed.caller_id),
                action: parsed.action,
                evidence,
                reason: parsed.reason,
                expected_latest: parsed.expected_latest,
            })
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&outcome)
    }

    async fn handle_force_release(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ForceReleaseArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        self.planner
            .force_release(
                ForceReleaseRequest::new(plan_id, parsed.deliverable_id, parsed.reason)
                    .reset_counters(parsed.reset_counters),
            )
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&OkResponse::new())
    }

    async fn handle_lint(&self, args: Value) -> Result<Value, McpError> {
        if is_project_lint(&args) {
            return self.handle_project_lint(parse_args(args)?).await;
        }
        let parsed: GraphOrPlanIdArgs = parse_args(args)?;
        let stored_plan = parsed.plan_id.clone();
        let graph = self
            .resolve_graph(parsed.graph, parsed.plan_id, parsed.path)
            .await?;
        let (graph, child_findings) = self.expand_for_lint(graph, stored_plan.as_deref())?;
        let strict = parsed.strict;
        let root = self.planner.project_root().map(|r| r.root().to_path_buf());
        let (mut report, coverage, contracts) = run_blocking(move || {
            let opts = crate::lint::LintOptions {
                root: root.as_deref(),
                strict,
            };
            Ok((
                crate::lint::lint_with(&graph, &opts),
                crate::lint_rules::edge_ref_coverage(&graph),
                crate::lint_rules::contract_summary(&graph),
            ))
        })
        .await?;
        for finding in child_findings {
            crate::lint::push_finding(&mut report, finding);
        }
        if let Some(plan_id) = stored_plan {
            let plan_id = PlanId(plan_id);
            let status = self
                .planner
                .status(&plan_id)
                .await
                .map_err(planner_error_to_mcp)?;
            let applicable = status.selected != Some(false)
                && self
                    .planner
                    .has_progress_without_baseline(&plan_id)
                    .map_err(planner_error_to_mcp)?;
            if applicable {
                let label = match (&status.name, &status.variant) {
                    (Some(name), Some(variant)) => format!("{name}/{variant}"),
                    _ => plan_id.0.clone(),
                };
                crate::lint::push_finding(
                    &mut report,
                    LintFinding {
                        code: "NO_BASELINE".to_string(),
                        severity: Severity::Warning,
                        message: format!(
                            "plan '{label}' has recorded progress but no earned-value baseline; \
                             call plan.baseline"
                        ),
                        ids: Vec::new(),
                        path: None,
                    },
                );
            }
        }
        // `edge_ref_coverage` is a summary next to the report rather than
        // one EDGE_NO_ARTIFACT_REF info finding per edge (docs/lint.md).
        let mut value = to_value(&report)?;
        if let Some(object) = value.as_object_mut()
            && coverage.edges > 0
        {
            object.insert("edge_ref_coverage".to_string(), to_value(&coverage)?);
        }
        // Contract blast radius (#164), present only for plans with contracts.
        if let (Some(object), Some(contracts)) = (value.as_object_mut(), contracts) {
            object.insert("contracts".to_string(), to_value(&contracts)?);
        }
        Ok(value)
    }

    async fn handle_schedule(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ScheduleToolArgs = parse_args(args)?;
        let request = ScheduleRequest {
            capacities: parsed.capacities,
            resource_key: parsed.resource_key,
            project_buffer_pct: parsed.project_buffer_pct,
        };
        check_schedule_params(&request)?;
        let near_hours = check_near_critical_hours(parsed.near_critical_hours)?;
        let calendar = self.schedule_calendar(parsed.calendar, parsed.start)?;
        let stored_plan = parsed.plan_id.clone();
        let graph = self
            .resolve_graph(parsed.graph, parsed.plan_id, None)
            .await?;
        let graph = self.expand_for_analysis(graph, stored_plan.as_deref(), Some(&request))?;
        let (schedule, near, findings) = run_blocking(move || {
            let schedule = resource_schedule_on_calendar(&graph, &request, calendar.as_ref())?;
            let cpm = crate::schedule::compute_cpm(&graph)?;
            let rows = crate::schedule::schedule_rows(&graph, &cpm);
            let findings = crate::lint_rules::caravan_schedule_findings(&graph, &schedule);
            Ok((
                schedule,
                crate::schedule::near_critical(&rows, near_hours),
                findings,
            ))
        })
        .await?;
        let mut value = to_value(&schedule)?;
        value["near_critical"] = to_value(&near)?;
        // FAN_IN_CARAVAN point 3 (#163) is a capacity effect, so it is
        // reported here; the key is present only with a finding.
        if let Some(object) = value.as_object_mut()
            && !findings.is_empty()
        {
            object.insert("findings".to_string(), to_value(&findings)?);
        }
        Ok(value)
    }

    async fn handle_simulate(&self, args: Value) -> Result<Value, McpError> {
        let parsed: SimulateToolArgs = parse_args(args)?;
        check_risk(parsed.risk.as_ref())?;
        let request = SimulateRequest {
            schedule: parsed.schedule,
            monte_carlo: parsed.monte_carlo,
            risk: parsed.risk,
        };
        if let Some(schedule) = &request.schedule {
            check_schedule_params(schedule)?;
        }
        if let Some(mc) = &request.monte_carlo {
            crate::monte_carlo::check_iterations(mc.iterations)
                .map_err(|reason| McpError::invalid_params(reason, None))?;
        }
        let calendar = self.schedule_calendar(parsed.calendar, parsed.start)?;
        let stored_plan = parsed.plan_id.clone();
        let graph = self
            .resolve_graph(parsed.graph, parsed.plan_id, parsed.path)
            .await?;
        let graph =
            self.expand_for_analysis(graph, stored_plan.as_deref(), request.schedule.as_ref())?;
        let result = run_blocking(move || {
            crate::simulate::simulate_on_calendar(&graph, &request, calendar.as_ref())
        })
        .await?;
        to_value(&result)
    }

    // ── Portfolio handlers ─────────────────────────────────────────────────

    async fn handle_sync(&self, args: Value) -> Result<Value, McpError> {
        let parsed: SyncArgs = parse_args(args)?;
        let (graph, source) = match (parsed.path, parsed.graph) {
            (Some(_), Some(_)) => {
                return Err(McpError::invalid_params(
                    "provide exactly one of path or graph",
                    None,
                ));
            }
            (Some(path), None) => {
                let root = self.project_root()?;
                let file = root
                    .resolve_plan_file(&path)
                    .map_err(planner_error_to_mcp)?;
                let (graph, hash) = root.read_graph(&file).map_err(planner_error_to_mcp)?;
                (graph, Some((file, hash)))
            }
            (None, Some(graph)) => (graph, None),
            (None, None) => {
                return Err(McpError::invalid_params(
                    "plan.sync requires exactly one of path or graph",
                    None,
                ));
            }
        };
        let project = match parsed.project {
            Some(project) => project,
            None => self.default_project()?,
        };
        let (name, variant) = match (&source, parsed.name, parsed.variant) {
            (Some((file, _)), name, variant) => {
                // The path names the variant: an explicit name, variant or
                // project may only repeat it.
                let root_key = self.project_root()?.project_key();
                if name.as_ref().is_some_and(|n| *n != file.name)
                    || variant.as_ref().is_some_and(|v| *v != file.variant)
                    || project != root_key
                {
                    return Err(planner_error_to_mcp(PlannerError::InvalidPath {
                        reason: "name/variant/project must match the plan file path".to_string(),
                    }));
                }
                (file.name.clone(), file.variant.clone())
            }
            (None, Some(name), variant) => (name, variant.unwrap_or_else(|| "main".to_string())),
            (None, None, _) => {
                return Err(McpError::invalid_params(
                    "an inline graph requires name",
                    None,
                ));
            }
        };
        let mut request = SyncRequest::new(project, name, variant, graph).force(parsed.force);
        if let Some((file, hash)) = source {
            request = request
                .with_source_path(file.rel_path)
                .with_content_hash(hash);
        }
        let outcome = self
            .planner
            .sync_plan(request)
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&outcome)
    }

    async fn handle_list(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ListArgs = parse_args(args)?;
        if parsed.active && parsed.include_archived {
            return Err(McpError::invalid_params(
                "active and include_archived are mutually exclusive",
                None,
            ));
        }
        let project = match parsed.project {
            Some(project) => project,
            None => self.default_project()?,
        };
        let lines = if parsed.active {
            self.planner.list_active_plans(&project).await
        } else {
            self.planner
                .list_plans(&project, parsed.include_archived)
                .await
        }
        .map_err(planner_error_to_mcp)?;
        to_value(&lines)
    }

    async fn handle_export(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ExportArgs = parse_args(args)?;
        let root = self.project_root()?;
        let path = self
            .planner
            .export_plan(
                &PlanId(parsed.plan_id),
                root,
                parsed.path.as_deref(),
                parsed.force,
            )
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&ExportResponse { path })
    }

    async fn handle_revise(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ReviseArgs = parse_args(args)?;
        let (revision, diff) = self
            .planner
            .revise_plan(
                ReviseRequest::new(PlanId(parsed.plan_id), parsed.graph).force(parsed.force),
            )
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&ReviseResponse { revision, diff })
    }

    async fn handle_fork(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ForkArgs = parse_args(args)?;
        let outcome = self
            .planner
            .fork_plan(
                ForkRequest::new(PlanId(parsed.plan_id), parsed.variant).with_edits(parsed.edits),
            )
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&outcome)
    }

    async fn handle_select(&self, args: Value) -> Result<Value, McpError> {
        let parsed: SelectArgs = parse_args(args)?;
        let outcome = self
            .planner
            .select_variant(&PlanId(parsed.plan_id), parsed.force)
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&outcome)
    }

    async fn handle_archive(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ArchiveArgs = parse_args(args)?;
        let project = match parsed.project {
            Some(project) => project,
            None => self.default_project()?,
        };
        self.planner
            .archive(
                &project,
                &parsed.name,
                parsed.variant.as_deref(),
                parsed.archived,
                parsed.force,
            )
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&OkResponse::new())
    }

    async fn handle_compare(&self, args: Value) -> Result<Value, McpError> {
        let parsed: CompareArgs = parse_args(args)?;
        check_compare_weights(&parsed.weights)?;
        if let Some(schedule) = &parsed.schedule {
            check_schedule_params(schedule)?;
        }
        if let Some(mc) = &parsed.monte_carlo {
            crate::monte_carlo::check_iterations(mc.iterations)
                .map_err(|reason| McpError::invalid_params(reason, None))?;
        }
        check_risk(parsed.risk.as_ref())?;
        let request = CompareRequest {
            schedule: parsed.schedule,
            monte_carlo: parsed.monte_carlo,
            weights: parsed.weights,
            risk: parsed.risk,
        };
        let compare = match (parsed.plan_ids, parsed.plan) {
            (Some(ids), None) => {
                let distinct: std::collections::HashSet<&str> =
                    ids.iter().map(String::as_str).collect();
                if distinct.len() != ids.len() {
                    return Err(McpError::invalid_params("plan_ids must be distinct", None));
                }
                ComparePlansRequest::by_ids(ids.into_iter().map(PlanId).collect(), request)
            }
            (None, Some(name)) => {
                let project = match parsed.project {
                    Some(project) => project,
                    None => self.default_project()?,
                };
                ComparePlansRequest::by_plan(project, name, request)
            }
            _ => {
                return Err(McpError::invalid_params(
                    "provide exactly one of plan_ids or plan",
                    None,
                ));
            }
        };
        // Gather inputs from the store, then score off the async runtime.
        let inputs = self
            .planner
            .compare_inputs(&compare)
            .map_err(planner_error_to_mcp)?;
        let request = compare.request;
        let comparison = run_blocking(move || crate::compare::compare(&inputs, &request)).await?;
        to_value(&comparison)
    }

    // ── Earned-value handlers ──────────────────────────────────────────────

    async fn handle_baseline(&self, args: Value) -> Result<Value, McpError> {
        let parsed: BaselineArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let mut request = BaselineRequest::new(plan_id).with_calendar_input(parsed.calendar);
        request.start = parsed.start;
        request.reason = parsed.reason;
        request.backfill_from = parsed.backfill_from;
        request.capacities = parsed.capacities;
        request.resource_key = parsed.resource_key;
        request.project_buffer_pct = parsed.project_buffer_pct;
        request.schedule = parsed.schedule;
        let outcome = self
            .planner
            .baseline(request)
            .await
            .map_err(planner_error_to_mcp)?;
        to_value(&outcome)
    }

    async fn handle_ev(&self, args: Value) -> Result<Value, McpError> {
        let parsed: EvArgs = parse_args(args)?;
        let planner = Arc::clone(&self.planner);
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let report = run_blocking_planner("ev", async move {
            Planner::ev(&*planner, &plan_id, parsed.as_of).await
        })
        .await?;
        to_value(&report)
    }

    async fn handle_snapshot(&self, args: Value) -> Result<Value, McpError> {
        let parsed: SnapshotArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let mut request = SnapshotRequest::new(plan_id).with_format(parsed.format);
        request.as_of = parsed.as_of;
        let planner = Arc::clone(&self.planner);
        let outcome = run_blocking_planner("snapshot", async move {
            Planner::snapshot(&*planner, request).await
        })
        .await?;
        to_value(&outcome)
    }

    /// `plan.overview`. The evidence target and the list options are
    /// checked before any read (`INVALID_EVIDENCE` / `INVALID_VALUE`); the
    /// snapshot is read off the runtime's worker threads, at `as_of` or the
    /// planner clock's now.
    async fn handle_overview(&self, args: Value) -> Result<Value, McpError> {
        let parsed: OverviewArgs = parse_args(args)?;
        let evidence_target = parsed
            .evidence_target
            .map(Identity::from_json)
            .transpose()
            .map_err(planner_error_to_mcp)?;
        let options = OverviewOptions {
            detail: parsed.detail,
            limit: parsed.limit,
            filter: parsed.filter,
            evidence_target,
        };
        options.validate().map_err(planner_error_to_mcp)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let mut request = OverviewRequest::new(PlanRef::Id(plan_id))
            .with_as_of(parsed.as_of.unwrap_or_else(|| self.planner.now()));
        request.options = options;
        let planner = Arc::clone(&self.planner);
        let overview = run_blocking_planner("overview", async move {
            crate::overview::overview(&*planner, request).await
        })
        .await?;
        match parsed.format {
            ReadFormat::Json => to_value(&overview),
            ReadFormat::Markdown => Ok(markdown_response(crate::overview::render_markdown(
                &overview,
            ))),
        }
    }

    /// `plan.explain`, read like `plan.overview`.
    async fn handle_explain(&self, args: Value) -> Result<Value, McpError> {
        let parsed: ExplainArgs = parse_args(args)?;
        let plan_id = self
            .resolve_plan_selector(parsed.plan_id, parsed.plan, parsed.active, parsed.project)
            .await?;
        let mut request = ExplainRequest::new(PlanRef::Id(plan_id))
            .with_as_of(parsed.as_of.unwrap_or_else(|| self.planner.now()));
        request.deliverable_id = parsed.deliverable_id;
        request.limit = parsed.limit;
        let planner = Arc::clone(&self.planner);
        let explanation = run_blocking_planner("explain", async move {
            crate::explain::explain(&*planner, request).await
        })
        .await?;
        match parsed.format {
            ReadFormat::Json => to_value(&explanation),
            ReadFormat::Markdown => Ok(markdown_response(crate::explain::render_markdown(
                &explanation,
            ))),
        }
    }

    /// `plan.optimize`: offline and deterministic. Params are range-checked
    /// first (`invalid_params`); a graph that does not simulate is
    /// `INVALID_GRAPH`, as from `plan.simulate`.
    async fn handle_optimize(&self, args: Value) -> Result<Value, McpError> {
        let parsed: OptimizeToolArgs = parse_args(args)?;
        check_risk(parsed.risk.as_ref())?;
        if parsed.max_proposals == Some(0) {
            return Err(McpError::invalid_params(
                "max_proposals must be >= 1 when provided",
                None,
            ));
        }
        let request = OptimizeRequest {
            schedule: leveling_request(
                parsed.capacities,
                parsed.resource_key,
                parsed.project_buffer_pct,
            )?,
            max_proposals: parsed.max_proposals,
            risk: parsed.risk,
        };
        let graph = self
            .resolve_graph(parsed.graph, parsed.plan_id, parsed.path)
            .await?;
        let report = run_blocking(move || crate::optimize::optimize(&graph, &request)).await?;
        to_value(&report)
    }

    /// `plan.crash`: offline and deterministic (#162). Params are checked
    /// first (`invalid_params`); a graph that does not simulate is
    /// `INVALID_GRAPH`, as from `plan.simulate`.
    async fn handle_crash(&self, args: Value) -> Result<Value, McpError> {
        let parsed: CrashToolArgs = parse_args(args)?;
        let target_hours = match (parsed.target_hours, parsed.target_finish) {
            (Some(hours), None) => hours,
            (None, Some(finish)) => {
                let Some(start) = parsed.start else {
                    return Err(McpError::invalid_params(
                        "target_finish requires start",
                        None,
                    ));
                };
                (finish - start).as_millis() as f32 / 3_600_000.0
            }
            _ => {
                return Err(McpError::invalid_params(
                    "provide exactly one of target_hours or target_finish",
                    None,
                ));
            }
        };
        if !target_hours.is_finite() || target_hours < 0.0 {
            return Err(McpError::invalid_params(
                "the target must be finite and not before start",
                None,
            ));
        }
        if parsed
            .near_critical_hours
            .is_some_and(|n| !n.is_finite() || n < 0.0)
        {
            return Err(McpError::invalid_params(
                "near_critical_hours must be finite and >= 0",
                None,
            ));
        }
        let schedule = leveling_request(
            parsed.capacities,
            parsed.resource_key,
            parsed.project_buffer_pct,
        )?;
        if parsed.calendars.is_some() && schedule.is_none() {
            return Err(McpError::invalid_params(
                "calendars require capacities",
                None,
            ));
        }
        let calendar = self.schedule_calendar(parsed.calendars, parsed.start)?;
        let graph = match parsed.plan {
            Some(name) => {
                if parsed.graph.is_some() || parsed.plan_id.is_some() || parsed.path.is_some() {
                    return Err(McpError::invalid_params(
                        "provide exactly one of graph, plan_id, plan, or path",
                        None,
                    ));
                }
                let plan_id = self
                    .resolve_plan_selector(None, Some(name), false, parsed.project)
                    .await?;
                self.planner
                    .get_plan(&plan_id)
                    .await
                    .map_err(planner_error_to_mcp)?
                    .graph
            }
            None if parsed.project.is_some() => {
                return Err(McpError::invalid_params(
                    "project applies only to plan",
                    None,
                ));
            }
            None => {
                self.resolve_graph(parsed.graph, parsed.plan_id, parsed.path)
                    .await?
            }
        };
        let request = crate::crash::CrashRequest {
            target_hours,
            schedule,
            near_critical_hours: parsed.near_critical_hours,
        };
        let report =
            run_blocking(move || crate::crash::crash(&graph, &request, calendar.as_ref())).await?;
        to_value(&report)
    }

    /// `plan.review`. Params are range-checked first (`invalid_params`).
    /// At most [`MAX_CONCURRENT_REVIEWS`] run at once (later calls wait).
    /// The whole review runs on the blocking pool, with the runtime handle
    /// driving its single judge call from there: the engine simulates the
    /// plan up to once per proposal, which must not stall the async
    /// workers. The store is not held: the graph is resolved (and any lock
    /// released) before the review starts. Every outcome but a panic or bad
    /// params is audited; an engine error keeps its [`PlannerError`] prefix.
    async fn handle_review(&self, args: Value) -> Result<Value, McpError> {
        let ReviewToolArgs {
            graph,
            plan_id,
            path,
            capacities,
            resource_key,
            project_buffer_pct,
            max_questions,
            scope,
        } = parse_args(args)?;
        let request = review_request(
            capacities,
            resource_key,
            project_buffer_pct,
            max_questions,
            scope,
        )?;
        let audited_plan_id = plan_id.clone();
        let graph = match self.resolve_graph(graph, plan_id, path).await {
            Ok(graph) => graph,
            Err(err) => {
                // A selector mistake is a rejected param (unaudited); a
                // missing plan or bad path is a failed review.
                if err.code != rmcp::model::ErrorCode::INVALID_PARAMS {
                    let event = review_audit_event(
                        Err(mcp_error_code(&err)),
                        audited_plan_id,
                        None,
                        self.judge.provider(),
                    );
                    self.planner.record_audit(event).await;
                }
                return Err(err);
            }
        };
        let judge = self.judge.clone();
        let configured_model = judge.configured_model();
        let provider = judge.provider();
        let slots = self.review_slots.clone();
        let runtime = tokio::runtime::Handle::current();
        let outcome = spawn_analysis("review", move || {
            // Wait for a slot only when the judge will be asked: no key, an
            // unusable config or lint errors end the review before any
            // call. The permit lives in this closure, so it is held until
            // the review ends even if the caller's future is dropped.
            let calls_judge = matches!(judge, ReviewJudge::Model(_))
                && !crate::lint::lint(&graph)
                    .findings
                    .iter()
                    .any(|f| f.severity == crate::lint::Severity::Error);
            let _slot = calls_judge
                .then(|| runtime.block_on(slots.acquire_owned()).ok())
                .flatten();
            runtime.block_on(crate::review::review(&graph, &request, judge.as_judge()))
        })
        .await?
        .map(|mut report| {
            // Provenance on every path, the no-judge and config-error
            // reviews included.
            report.provider.get_or_insert_with(|| provider.to_string());
            report
        });
        let audit_outcome = match &outcome {
            Ok(report) => Ok(report),
            Err(err) => Err(Some(error_code(err))),
        };
        let event = review_audit_event(audit_outcome, audited_plan_id, configured_model, provider);
        self.planner.record_audit(event).await;
        to_value(&outcome.map_err(planner_error_to_mcp)?)
    }
}

/// The provider an unusable `CPM_REVIEW_PROVIDER` setting stands for: an
/// unknown provider name leaves review off (`disabled`); any other refusal
/// comes from the command adapter's own settings (`command`).
fn unusable_provider(err: &ConfigError) -> &'static str {
    match err {
        ConfigError::UnknownReviewProvider => PROVIDER_DISABLED,
        _ => crate::llm::command::PROVIDER_NAME,
    }
}

/// Build and range-check `plan.review`'s request (`invalid_params`).
fn review_request(
    capacities: Option<std::collections::BTreeMap<String, u32>>,
    resource_key: Option<String>,
    project_buffer_pct: Option<f32>,
    max_questions: Option<u16>,
    scope: ReviewScope,
) -> Result<ReviewRequest, McpError> {
    if let Some(cap) = max_questions {
        crate::review::check_max_questions(cap)
            .map_err(|reason| McpError::invalid_params(reason, None))?;
    }
    Ok(ReviewRequest {
        capacities: leveling_request(capacities, resource_key, project_buffer_pct)?,
        max_questions,
        scope,
    })
}

/// The flat optional leveling inputs of `plan.review` and `plan.optimize`:
/// `resource_key` and `project_buffer_pct` need `capacities`, and the
/// buffer is range-checked (`invalid_params`).
fn leveling_request(
    capacities: Option<std::collections::BTreeMap<String, u32>>,
    resource_key: Option<String>,
    project_buffer_pct: Option<f32>,
) -> Result<Option<ScheduleRequest>, McpError> {
    match capacities {
        Some(capacities) => {
            let schedule = ScheduleRequest {
                capacities,
                resource_key: resource_key
                    .unwrap_or_else(crate::resource_schedule::default_resource_key),
                project_buffer_pct: project_buffer_pct
                    .unwrap_or_else(crate::resource_schedule::default_buffer_pct),
            };
            check_schedule_params(&schedule)?;
            Ok(Some(schedule))
        }
        None if resource_key.is_some() || project_buffer_pct.is_some() => {
            Err(McpError::invalid_params(
                "resource_key and project_buffer_pct require capacities",
                None,
            ))
        }
        None => Ok(None),
    }
}

/// Parse a `calendar` argument with [`CalendarSpec::parse`]: a single
/// calendar that does not decode is `invalid_params`; an invalid value keeps
/// its planner code (`INVALID_GRAPH` for a legacy field, `INVALID_VALUE`
/// for `day_start` and the map form).
fn parse_calendar_arg(value: &Value) -> Result<CalendarSpec, McpError> {
    CalendarSpec::parse(value).map_err(|err| match err {
        CalendarArgError::Params(reason) => {
            McpError::invalid_params(format!("invalid arguments: {reason}"), None)
        }
        CalendarArgError::Invalid(err) => planner_error_to_mcp(err),
    })
}

/// The Markdown form of a read tool's response.
fn markdown_response(markdown: String) -> Value {
    json!({ "format": "markdown", "markdown": markdown })
}

/// The `plan.review` audit record: what was asked of whom and the outcome,
/// never the key or the prompt (only its hash). `model` is the provider's,
/// else the configured one when the judge was called; a failed review
/// (`Err`, engine or graph-resolution error) is status `"error"` with its
/// stable `code` (the error prefix, e.g. `PLAN_NOT_FOUND`). `provider` is
/// always set (`direct`, `command` or `disabled`).
fn review_audit_event(
    outcome: Result<&ReviewReport, Option<String>>,
    plan_id: Option<String>,
    configured_model: Option<String>,
    provider: &str,
) -> AuditEvent {
    let payload = match outcome {
        Ok(report) => json!({
            "status": report.status,
            "provider": report.provider.as_deref().unwrap_or(provider),
            "code": null,
            "failure_class": report.failure_class,
            "plan_id": plan_id,
            "question_count": report.question_count,
            "prompt_hash": report.prompt_hash,
            "model": report.model.clone().or(if report.jev_called { configured_model } else { None }),
            "endpoint": report.endpoint,
            "jev_called": report.jev_called,
        }),
        Err(code) => json!({
            "status": "error",
            "provider": provider,
            "code": code,
            "failure_class": null,
            "plan_id": plan_id,
            "question_count": 0,
            "prompt_hash": null,
            "model": null,
            "endpoint": null,
            "jev_called": false,
        }),
    };
    AuditEvent::new("plan.review").with_payload(payload)
}

/// The stable prefix of an MCP error's message (`PLAN_NOT_FOUND`,
/// `INVALID_PATH`, …), when it has one.
fn mcp_error_code(err: &McpError) -> Option<String> {
    let (prefix, _) = err.message.split_once(':')?;
    (!prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        .then(|| prefix.to_string())
}

/// The stable prefix of a [`PlannerError`] (`INVALID_CAPACITIES`, …).
fn error_code(err: &PlannerError) -> String {
    let text = err.to_string();
    text.split(':')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Range checks the analysis tools apply before any work, as
/// `invalid_params`. The library repeats them as `INVALID_GRAPH`.
fn check_schedule_params(request: &ScheduleRequest) -> Result<(), McpError> {
    crate::resource_schedule::check_buffer_pct(request.project_buffer_pct)
        .map_err(|reason| McpError::invalid_params(reason, None))
}

/// `plan.schedule`'s `near_critical_hours` must be finite and `>= 0`
/// (`invalid_params`).
fn check_near_critical_hours(hours: Option<f32>) -> Result<Option<f32>, McpError> {
    match hours {
        Some(h) if !h.is_finite() || h < 0.0 => Err(McpError::invalid_params(
            format!("near_critical_hours must be finite and >= 0; got {h}"),
            None,
        )),
        other => Ok(other),
    }
}

/// `near_critical_hours` of `plan.schedule` (#161).
fn near_critical_hours_schema() -> Value {
    json!({
        "type": "number",
        "minimum": 0,
        "description": "Near-critical threshold in hours: near_critical lists deliverables with 0 < CPM total float <= this (default 10% of the CPM makespan)."
    })
}

/// A `risk` argument that does not validate is `INVALID_VALUE:`, before any
/// graph is read.
fn check_risk(risk: Option<&RiskRequest>) -> Result<(), McpError> {
    crate::risk_report::risk_config(risk)
        .map(|_| ())
        .map_err(planner_error_to_mcp)
}

/// The `risk` argument of `plan.simulate`, `plan.compare` and
/// `plan.optimize` (`crate::risk_report`).
fn risk_schema() -> Value {
    json!({
        "type": "object",
        "description": "IDesign risk configuration for the scorecard's `risk` object (criticality, fibonacci, activity and geometric_activity risk, band counts, outliers). Every field is optional; the defaults reproduce risk_band. A value out of range is INVALID_VALUE.",
        "properties": {
            "bands": {
                "type": "object",
                "description": "How non-zero float is binned into red, yellow and green (zero float is critical). {mode: \"relative\", high_end, medium_end}: ratios of the max float, 0 < high_end < medium_end < 1 (default 1/3, 2/3). {mode: \"absolute\", red_max_hours, yellow_max_hours}: hour cut-offs, 0 < red < yellow.",
                "properties": {
                    "mode": { "type": "string", "enum": ["relative", "absolute"] },
                    "high_end": { "type": "number" },
                    "medium_end": { "type": "number" },
                    "red_max_hours": { "type": "number" },
                    "yellow_max_hours": { "type": "number" }
                },
                "required": ["mode"],
                "additionalProperties": false
            },
            "thresholds": {
                "type": "object",
                "description": "0 < low < target < high < 1 (defaults 0.4, 0.5, 0.75); divergence in (0, 1] (default 0.2); outlier_sigma > 0 (default 2).",
                "properties": {
                    "low": { "type": "number" },
                    "high": { "type": "number" },
                    "target": { "type": "number" },
                    "divergence": { "type": "number" },
                    "outlier_sigma": { "type": "number" }
                },
                "additionalProperties": false
            },
            "headline": { "type": "string", "enum": ["criticality", "fibonacci", "activity", "geometric_activity"], "description": "The metric risk.risk_band and the decompress/compress actions use (default criticality)." },
            "actions": { "type": "boolean", "description": "Add recommended actions to risk.actions (default false): decompress (hours to move the finish out to reach target, plus the critical and near-critical activities to de-risk), compress (hours to pull it in), metrics_diverge (Fibonacci risk as the tie-breaker), float_outlier." }
        },
        "additionalProperties": false
    })
}

/// `plan.compare` rejects any weight that is not finite and `>= 0`.
fn check_compare_weights(weights: &CompareWeights) -> Result<(), McpError> {
    let criteria = [
        ("makespan", weights.makespan),
        ("p80", weights.p80),
        ("criticality_risk", weights.criticality_risk),
        ("total_effort", weights.total_effort),
        ("peak_load", weights.peak_load),
    ];
    for (name, value) in criteria {
        if !value.is_finite() || value < 0.0 {
            return Err(McpError::invalid_params(
                format!("weights.{name} must be finite and >= 0"),
                None,
            ));
        }
    }
    Ok(())
}

/// Run a [`Planner`] call whose future does synchronous store and CPM work
/// (`plan.ev`, `plan.snapshot`) on the blocking pool via [`spawn_analysis`],
/// driven to completion there by the runtime handle (as `plan.review`'s
/// judge call is), so it never stalls the runtime's worker threads. A panic
/// is the generic "`<what>` task failed"; an engine error keeps its
/// [`PlannerError`] prefix.
async fn run_blocking_planner<T, Fut>(what: &'static str, call: Fut) -> Result<T, McpError>
where
    T: Send + 'static,
    Fut: std::future::Future<Output = Result<T, PlannerError>> + Send + 'static,
{
    let runtime = tokio::runtime::Handle::current();
    spawn_analysis(what, move || runtime.block_on(call))
        .await?
        .map_err(planner_error_to_mcp)
}

/// Run CPU-bound analysis off the async runtime's worker threads.
async fn run_blocking<T, F>(work: F) -> Result<T, McpError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, PlannerError> + Send + 'static,
{
    spawn_analysis("analysis", work)
        .await?
        .map_err(planner_error_to_mcp)
}

/// Run `work` on the blocking pool. A panic or cancellation becomes the
/// generic `internal_error` "`<what>` task failed"; the detail (which may
/// quote data) goes to the log only.
async fn spawn_analysis<T, F>(what: &'static str, work: F) -> Result<T, McpError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(|e| {
        tracing::error!(error = %e, "{what} task failed");
        McpError::internal_error(format!("{what} task failed"), None)
    })
}

// ---------------------------------------------------------------------------
// ServerHandler impl
// ---------------------------------------------------------------------------

impl ServerHandler for PlanServer {
    fn get_info(&self) -> ServerConfig {
        let mut server_info =
            Implementation::new(self.server_name.clone(), self.server_version.clone());
        server_info.title = Some("cpm-planner".to_string());
        server_info.description = Some(
            "MCP server exposing the open-source Praxec CPM planner via thirty tools.".to_string(),
        );

        let mut info = InitializeResult::default();
        info.protocol_version = ProtocolVersion::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = server_info;
        info.instructions = Some(instructions().to_string());
        info
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        if context.peer.peer_info().is_none() {
            context.peer.set_peer_info(request);
        }
        Ok(self.get_info())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(plan_tool_definitions()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        self.dispatch_call(request)
            .await
            .map(|value| CallToolResult::structured(value).into())
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        plan_tool_definitions().into_iter().find(|t| t.name == name)
    }

    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("cpm-planner client initialized");
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse tool arguments, mapping serde failures to `invalid_params`.
fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, McpError> {
    serde_json::from_value(args)
        .map_err(|e| McpError::invalid_params(format!("invalid arguments: {e}"), None))
}

/// Convert an optional wire `ttl_seconds` into a lease TTL.
///
/// `None` means "use the planner default". `Some(0)` is rejected here, at
/// the server layer, as invalid params; positive values pass through and
/// the planner clamps them to its configured maximum.
fn ttl_from_seconds(secs: Option<u64>) -> Result<Option<Duration>, McpError> {
    match secs {
        None => Ok(None),
        Some(0) => Err(McpError::invalid_params(
            "ttl_seconds must be >= 1 when provided",
            None,
        )),
        Some(s) => Ok(Some(Duration::from_secs(s))),
    }
}

/// Serialise a response into a JSON `Value`, mapping serde failures to
/// `internal_error`. Each response type is a small struct or a wire type
/// that already derives `Serialize`; this fallible boundary exists so the
/// crate-level `clippy::unwrap_used` lint stays clean.
fn to_value<T: Serialize>(value: &T) -> Result<Value, McpError> {
    serde_json::to_value(value)
        .map_err(|e| McpError::internal_error(format!("response serialisation failed: {e}"), None))
}

/// Map a [`PlannerError`] into an MCP `internal_error` whose message is
/// the variant's `Display` output. The error message starts with the
/// stable code prefix (e.g. `LOCK_HELD:`, `LOCK_NOT_HELD:`,
/// `INVALID_GRAPH:`) so clients can pattern-match on the prefix to drive
/// retry / triage logic without relying on free-form text.
///
/// Per SPEC §33 PA4 FMECA F2: operators need structured error codes, not
/// generic strings.
fn planner_error_to_mcp(err: PlannerError) -> McpError {
    McpError::internal_error(err.to_string(), None)
}

/// `instructions()` is surfaced via `InitializeResult.instructions` so a
/// connecting agent gets a one-shot orientation to the tool surface.
fn instructions() -> &'static str {
    r#"This is the cpm-planner MCP server — the open-source CPM planner.

Tools (thirty total, all in the `plan` namespace):
  Selectors (plan.status, plan.get, plan.ev, plan.snapshot, plan.baseline,
  plan.overview, plan.explain, plan.acquire_cohort, plan.heartbeat,
  plan.mark_status, plan.accept, plan.refresh_evidence and
  plan.force_release): pass exactly one of plan_id, plan (a plan line name,
  resolved to its selected variant) or active: true (the project's single line
  that is unarchived and whose selected variant is unarchived and not complete).
  plan and active also accept an optional project (default: the discovered
  project root); plan_id refuses project. No active line is NO_ACTIVE_PLAN;
  several are AMBIGUOUS_ACTIVE_PLAN, naming them. An unknown line, or one with
  no selected variant, is PLAN_NOT_FOUND. Supplying none, several, or project
  with plan_id is invalid params. Recurring jobs and agents should look the
  plan up with active (or plan) rather than pin a plan_id, so they follow the
  work to the next line. active matches only an incomplete line and changes
  when another line goes live: resolve once (plan.status returns plan_id, as
  does acquire_cohort), then keep that plan_id for heartbeats, marks and the
  final status/ev of the plan. A pinned id of an archived variant still reads
  through plan.status/plan.ev with archived: true and active_plan.
  plan.submit          — submit a PlanGraph, get a plan_id (idempotent on identical graphs)
                        a prerequisite is an id string or {id, consumes?, kind?: artifact|interface, lag_hours?}; a deliverable's duration_hours (calendar time; when absent the default is the effort estimate, explicit or estimator-derived) and lag_hours (minimum wait after a prerequisite finishes) drive the schedule
                        a milestone (milestone: true) is zero-length unless you give it an estimate or duration; it is still an ordinary deliverable someone must complete (accept or mark Complete), and it is not leased if metadata.kind=manual or gate
                        an optional earning_rule (zero_hundred default: 100% only when complete; fifty_fifty: 50% once in progress or any earned_pct is reported; weighted: the reported earned_pct) sets how earned value credits progress; it is part of the plan's identity
                        an optional estimate {optimistic, likely, pessimistic} (0 <= optimistic <= likely <= pessimistic) is a three-point effort estimate; scheduled length precedence is duration_hours > estimated_effort_hours > estimate.likely > 0 for a milestone > estimator default, and Monte Carlo samples the estimate only when neither duration_hours nor estimated_effort_hours is set
                        limits: at most 5000 deliverables; every hour value (effort, duration, lag, estimate) must be finite and between 0 and 1000000 (INVALID_GRAPH)
  plan.acquire_cohort  — atomically acquire ready deliverables with no conflicting file claims (an owned_files entry may be {path, mode: "append"}: append claims on one path may be co-leased and are listed in the response's shared_paths; exclusive claims never overlap anything at once; plan.submit accepts a shared file only when the claimants are ordered by prerequisites, or all claims are append); a call that leases at least one deliverable is execution-starting: it takes the plan's first earned-value baseline in auto mode and reports baseline_taken {baseline_number, as_of, reason:"first_execution"} (in refuse mode it fails with BASELINE_REQUIRED unless the plan already has one); thread affinity: a caller that completes a metadata.thread deliverable is offered that thread's next ready deliverable first, optional thread (a token) prefers one thread, and optional affinity_seconds (default 0) holds back deliverables of a thread another caller advanced less than that long ago, reported in blocked as AFFINITY_HOLD
  plan.heartbeat       — refresh a held lock's TTL
  plan.mark_status     — set a deliverable's status (Complete/Failed releases the lock); lockless Complete/Ready/InProgress requires complete prerequisites (PREREQUISITES_INCOMPLETE) and is audited; a lockless InProgress persists across restarts and is not leasable until handed back with a lockless Ready (plan.force_release does not affect it)
                        optional earned-value progress: earned_pct (integer 0..100, only with in_progress; accepted and ignored with complete), actual_effort_hours (total so far, finite 0..1000000; replaces leased hours as actual cost), evidence (a note of <= 2048 chars, or an evidence record {schema_version: 1, scope, summary, ref?, party?, identity?}; appended to the deliverable's list, at most 100 entries); violations are INVALID_ACTUALS, a malformed record is INVALID_EVIDENCE, a record whose scope may not close the deliverable is EVIDENCE_SCOPE_MISMATCH, closing a deliverable with a declared metadata.evidence_scope without a matching record is EVIDENCE_REQUIRED, and a gate record that does not match its metadata.candidate's identity is EVIDENCE_STALE. plan.select copies the actuals of every deliverable whose Complete status it carries (leased hours add up; the carried deliverable's reported earned_pct and hours win; the newest 100 evidence entries are kept). Every lease that ends (complete, failed, force_release, expiry, accept override, forced revise/select/archive) adds its hours (up to expiry for a lapsed lease) to the deliverable's leased hours; a mark to in_progress or complete is execution-starting: in auto mode it takes the plan's first baseline (reported as baseline_taken) if none exists, in refuse mode it is BASELINE_REQUIRED
  plan.status          — read-only snapshot ([id, status, attempt_count, failure_count, lapse_count] rows, critical_path (one real chain, always __start__ to __finish__), critical_ids, per-deliverable schedule (es/ef/ls/lf/float, free_float/independent_float/interfering_float, hours; synthetic __start__/__finish__ endpoint rows have synthetic=true and critical=true; critical_ids lists only real deliverables), near_critical ([{id, total_float}] with 0 < total float <= 10% of the CPM makespan), the ready set in float-ascending order (smallest float first, then smallest latest start, then id; acquire_cohort still leases by longest remaining tail), plan_complete, milestones (one row per `milestone: true` deliverable, or metadata.milestone == true: id, critical_path from __start__ to it, hours = its earliest finish, complete), held locks, baseline (the latest {baseline_number, as_of, schedule}, or null before the first), threads (one row per metadata.thread: holder, affine_caller, next_ready, completed, total; omitted for a plan without threads); for a named variant also name, variant, selected, archived and active_plan (the project's single active line's name when the variant is archived; archived and active_plan are null for an unnamed plan), and definition_drift). __start__ and __finish__ are reserved deliverable ids (INVALID_GRAPH)
                        definition_drift: null when unknown (no root for the variant's project, no tracked file, file missing/unreadable/over 8 MiB); false when the file matches the last synced/exported bytes or its graph equals the head graph (re-formatting is not drift); true when the file's graph differs from the head or does not parse — so after an inline revise it is true until plan.export or plan.sync {path}
  plan.get             — return the submitted PlanGraph (deliverables, estimates, files, metadata) for a plan_id, plan or active selector
  plan.force_release   — operator escape hatch; emits audit event with `reason`; optional reset_counters:true also clears lapse/failure counters and revives a circuit-broken deliverable
  plan.accept          — a manager/owner marks a deliverable Complete without a lease (audited; evidence required: a note or an evidence record, checked as on plan.mark_status and appended to the deliverable's evidence list; override_lock to take over a live lease)
  plan.lint            — static checks without submitting: cycles (with the loop), redundant edges, edges without rationale, interface edges not targeting a contract, deliverables feeding no milestone, unordered file overlaps; linting by plan_id also adds NO_BASELINE (warning) when the plan is executable and has progress but no earned-value baseline
  plan.schedule        — level a graph against resource capacities (`metadata.owner` by default): makespan, per-deliverable start/finish, per-resource load, driving chain (dependency vs resource waits), project and feeding buffers; capacities is required and every resource carrying work needs >= 1 unit (INVALID_CAPACITIES: lists the missing ones); project_buffer_pct 0..100 (default 25); optional calendar (one calendar {hours_per_day, day_start "HH:MM", workdays, utc_offset_minutes}, or a per-resource map {default: calendar, <resource>: calendar}) and start (RFC 3339, default now) place each deliverable in its resource's working windows: hours are wall-clock from start, rows add start_at/finish_at/calendars/calendar_wait_hours, cpm_makespan is the unlevelled makespan on the same calendars, and the driving chain reports waited_on "calendar"; without calendar the output is unchanged
  plan.simulate        — read-only what-if: lint, critical path, schedule, milestones, optional resource schedule (schedule: same inputs as plan.schedule) and Monte Carlo (monte_carlo: iterations 1..50000, default 2000; seed, default 0xC0FFEE, reproducible on the same platform and build; iterations × (deliverables + prerequisite edges) must not exceed 200000000), and the scorecard; persists nothing; optional calendar and start (as on plan.schedule) apply to the resource schedule and to Monte Carlo; optional risk configures the IDesign risk metrics (scorecard.risk), bands, thresholds and recommended actions
  plan.release.compile — offline bounded release-DAG compiler; workflow schema_version 1; outputs a lint-clean ordinary graph with per-node source/confidence and policy digest; never executes or accepts work
  plan.release.diff    — compare a retained graph with workflow/promotion policy and history; stale means revise/sync the plan before baselining or continuing
  plan.sync            — register or update one variant of a named plan line from a plan file (path: .cpm-planner/plans/<name>/<variant>.json, tracked by content hash for drift; any name/variant/project given must match the path) or an inline graph (requires name; variant defaults to "main"); project defaults to the discovered root; force releases live locks of removed deliverables
  plan.list            — list every plan line of project (default: discovered root), variants sorted; archived omitted unless include_archived; active: true returns only the active lines (not combinable with include_archived)
  plan.export          — write the head graph of a plan_id to its variant file (or a confined path) and return the root-relative path; refuses another variant's tracked file or unsynced local edits unless force; the file is not synced (exporting to the variant's own tracked file records its hash)
  plan.revise          — replace a plan's graph in place, carrying progress over; returns the new revision and diff; force releases live locks of removed deliverables
  plan.fork            — copy a named variant's head graph, apply ordered edits, register it as a new draft (not selected) variant; an archived line is refused (ARCHIVE_REFUSED) before any file is written
  plan.select          — make a variant its line's selected (only executable) variant, carrying progress over (Complete statuses of identically defined deliverables, with their earned-value actuals); force releases locks on the previous variant; selecting a variant that gains progress is execution-starting, so in auto mode a variant with no baseline takes one (reported as baseline_taken) and in refuse mode it is BASELINE_REQUIRED
  plan.archive         — archive (archived defaults true) or unarchive a whole line or one variant; archived variants stay readable but refuse sync/select/execute
  plan.compare         — compare stored plans (plan_ids: 2..16 distinct ids, or plan line name in project, default the discovered root, for every live variant, at most 16) on the scorecard: Pareto front, weighted rank, recommended; weights must be finite and >= 0; the Monte Carlo budget (200000000) is shared across variants; optional risk applies to every scorecard
  plan.baseline        — freeze the plan's CPM schedule (es/ef), or with capacities the levelled schedule plan.schedule computes, and budgets (effort basis x metadata.cost_rate, default 1) as its next numbered earned-value baseline; optional start (RFC 3339, default now) and calendar {hours_per_day (0 < h <= 24, default 8), day_start ("HH:MM", default 00:00), workdays (default mon..fri), utc_offset_minutes (default 0)} (omitted: wall-clock hours on the first baseline, the previous baseline's calendar on a re-baseline; null: wall-clock hours; a map with a default entry gives each resource its own calendar and PV accrues only inside each deliverable's windows); optional capacities, resource_key and project_buffer_pct (reused by a re-baseline that omits them) and schedule ("cpm" or "levelled"; omitted: levelled when capacities resolve; levelled without capacities, capacities with cpm, or resource_key/project_buffer_pct with no effect are INVALID_VALUE); optional backfill_from (RFC 3339) sets start retroactively and marks the baseline backfilled:true (reported by plan.ev) and must not be in the future or before the plan's creation time (INVALID_VALUE); re-baselining needs a non-blank reason (<= 2048 chars, INVALID_GRAPH otherwise) and keeps actuals and snapshots; baselines, actuals and snapshots belong to one variant, so a newly selected variant takes its own baseline 1 with no reason needed; selected, unarchived variant only; audited as plan.ev.baselined
  plan.ev              — earned-value report against the latest baseline as of as_of (RFC 3339, default now; as_of is the PV status date, while EV and AC reflect progress and actuals recorded up to the moment the call runs): baseline_number, backfilled (true when plan.baseline was given backfill_from), bac, pv, ev, ac, sv, cv, spi, cpi, eac, etc, vac, tcpi, per-deliverable rows, critical_float_consumed_hours, alerts (SPI_BELOW_0_9 / CPI_BELOW_0_9 when below 0.9 on the two latest stored non-backfilled snapshots by as_of of the current baseline; the current reading is not one of them), excluded_unbaselined; AC sums every recorded hour of the plan (removed and unbaselined deliverables included, at rate 1 when the baseline has no row); a baselined deliverable removed by plan.revise reports status "removed" and keeps its earned percent at removal (100 if complete), and re-adding it restarts its earned percent (hours keep accumulating); a ratio with a zero denominator is null and explained in `undefined` (never NaN); read-only on any variant, including an archived one (which reports archived: true and, when the project has exactly one active line, its active_plan name); NOT_BASELINED before plan.baseline
  plan.snapshot        — compute the plan.ev report and append it as a snapshot (as_of is the PV status date; EV and AC are as recorded when the call runs, so a snapshot whose as_of is more than an hour before taken_at is marked backfilled: true, raises no alerts and is skipped by later alerts); returns summary (undefined explains each null ratio; alerts consider only readings up to its own position: this snapshot and the latest earlier one by as_of of the current baseline, so a backfill never takes alerts from newer readings), snapshot_count and export of the newest 100 snapshots by as_of (ties by taken_at), oldest first, so a backfilled as_of lands in date order; a backfill older than those 100 is stored and counted but not listed: a list of summaries (format "json", default) or a Markdown table with columns date, PV, EV, AC, SPI, CPI, EAC (format "markdown"); selected, unarchived variant only; NOT_BASELINED before plan.baseline
  plan.review          — optional AI review (read-only; graph, plan_id or path; optional capacities/resource_key/project_buffer_pct, max_questions 1..64, default 64, and scope full or critical_path): lint always runs and lint errors return status invalid_graph with no judge call; otherwise ONE batched call to Jev (TypeSafe's calibrated-judgment model, via OpenRouter) scores likely false dependencies, missing dependencies, split and interface-split candidates, crash options, wave merges and merge candidates. Probabilities are advisory, not facts. proposals are plan.fork edit lists, each verified by simulate (lints clean, shortens the makespan) and ranked by hours_saved / max(cost, 1). CPM_REVIEW_PROVIDER=command delegates the judgment to the CPM_REVIEW_COMMAND adapter, with no fallback. Without an OpenRouter key, or with an unusable LLM setting, status is review_unavailable with a reason, plus lint; a provider failure is review_unavailable with "<class>: <message>". Every review reports provider (direct, command or disabled), also when no judge was asked. The plan graph is sent to OpenRouter
  plan.overview        — read-only, deterministic one-call snapshot at as_of (default now) joining plan.status, plan.get and plan.ev with each deliverable's evidence status: counts, EV headline, critical path with remaining hours, milestones, ready work (action acquire/accept/operator, file_conflicts), blocked work (class and root blockers), leases, attention and stale evidence; detail brief|full, limit 1..1000, filter {owner, milestone}, evidence_target (an identity, INVALID_EVIDENCE when malformed), format json (default) or markdown ({format, markdown})
  plan.explain         — read-only, deterministic: for deliverable_id, why it is not moving (state, blocker class, root blockers, driving chain) and what completing it unlocks (unlocks, milestones fed with slack, critical_path_impact); always next_work in classes ready_critical, ready_slack, blocked_dependency, blocked_manual, blocked_external, blocked_gate, file_conflicting; as_of, limit 1..1000 (default 10), format json or markdown
  plan.refresh_evidence — append-only evidence lifecycle of a Complete deliverable (no lease, no reopen, no definition change): action refresh records re-verified evidence (a record, checked like a closing record), action invalidate withdraws the newest so gates naming it as metadata.candidate refuse to close until a refresh; the same refresh or invalidation again is a no-op (changed: false); expected_latest is a compare-and-set on the newest identity digest ("none" for none, else EVIDENCE_CONFLICT); returns changed, evidence_recorded, previous_identity, latest_identity, status, stale_consumers and next_action
  plan.optimize        — offline, deterministic optimization (graph, plan_id or path; optional capacities/resource_key/project_buffer_pct and max_proposals, default 32): proposes plan.fork edit lists (merge, false_dependency, parallel_cohort, gate_consolidation, gate_bypass, relationship_type, fan_in_union, pool_route; never a cyclic one), each checked by lint, schedule and simulate, preserving acceptance criteria, gates, milestones, approvals, contracts and owned files, never lengthening the makespan or adding effort, ranked by score, with rejected candidates and their reasons; optional risk adds the baseline's risk summary and actions; no model or network call; INVALID_GRAPH when the graph does not simulate
  plan.crash           — offline, deterministic least-cost crashing (graph, plan_id, plan or path; target_hours or target_finish with start; optional capacities/resource_key/project_buffer_pct, calendars, start, near_critical_hours): deliverables with metadata.modes [{pool, duration_hours?, estimate?, cost}] start in their cheapest mode, then the critical or near-critical one with the least cost slope moves to a faster mode while the re-levelled makespan shrinks, until the target is met; returns met, makespan, cost, cost_unit, assignment, the time-cost curve, rejected steps and plan.fork edits; manual, gate, contract, milestone and child-plan deliverables never change
  plan.submit with a `name` (optional `project`/`variant`, variant defaults to "main") registers a named variant instead of an unnamed plan
  plan.lint, plan.simulate, plan.optimize and plan.review take exactly one of an inline graph, a stored plan_id, or a plan-file path; plan.schedule takes graph or plan_id; plan.schedule and plan.simulate reject what plan.submit rejects, and plan.lint reports it as findings

Plan-as-code workflow: author the graph as
.cpm-planner/plans/<name>/<variant>.json, check it with plan.lint {path},
then register it with plan.sync {path} and execute its plan_id. Design many
variants and pick one: plan.fork creates a draft variant from edits,
plan.compare scores every live variant, and plan.select makes exactly one
executable. Never keep untracked scratch graphs — the files under
.cpm-planner/plans/ are the source of truth for definitions.

Improvement workflow: run plan.optimize {path} first: it is free, offline
and deterministic, and catches the structural waste the graph shows by
itself. plan.review stays the optional AI step for judgments the graph cannot
make alone: run it on a lint-clean plan and read its findings as advisory
judgments (check them against what you know). Apply a proposal you agree with
via plan.fork {edits} (or design the edits for split and missing-dependency
findings yourself), then plan.compare and plan.select.

Reading a plan: plan.overview is the one-call picture (what is critical, what
is ready, what is blocked and on whom, which evidence is stale); plan.explain
{deliverable_id} says why one deliverable is not moving and what finishing it
unlocks.

Leases default to 5 minutes. Pass ttl_seconds (≤ server max, default 8h)
on acquire/heartbeat for long-running work, and heartbeat at least every
ttl/3.

Every plan's first execution takes an earned-value baseline automatically
(CPM_BASELINE_MODE=auto, the default), reported as baseline_taken on the
acquire/mark/select response; set CPM_BASELINE_MODE=refuse to make those
calls fail with BASELINE_REQUIRED until plan.baseline is called. plan.status
reports the plan's baseline (or null).

Errors carry stable prefixes: LOCK_HELD, LOCK_NOT_HELD, LOCK_EXPIRED,
OVERLAP_DETECTED, MISSING_PREREQUISITE, PLAN_NOT_FOUND, NO_ACTIVE_PLAN,
AMBIGUOUS_ACTIVE_PLAN, DELIVERABLE_NOT_FOUND, LAPSE_LIMIT,
PREREQUISITES_INCOMPLETE, INVALID_GRAPH,
INVALID_CAPACITIES, VARIANT_NOT_SELECTED, ARCHIVE_REFUSED, INVALID_PATH,
INVALID_ACTUALS, INVALID_VALUE, INVALID_EVIDENCE, EVIDENCE_SCOPE_MISMATCH,
EVIDENCE_REQUIRED, EVIDENCE_STALE, EVIDENCE_CONFLICT, BASELINE_REQUIRED, NOT_BASELINED,
BACKEND_ERROR. AFFINITY_HOLD is an acquire_cohort blocked code, not an error.

DeliverableStatus is internally tagged on `status`:
  {"status":"pending"} | {"status":"ready"} | {"status":"in_progress"} |
  {"status":"complete"} | {"status":"failed","reason":"..."}

Circuit-breaker (visible in plan.status): every lease increments
attempt_count (telemetry). An EXPLICIT mark_status failed increments
failure_count — a ready deliverable with 3 failed attempts is auto-failed
by the next acquire_cohort (reason "circuit-break: exceeded 3 failed
attempts") instead of being re-leased forever. A lease that lapses via
TTL with no terminal mark (driver killed/timed out) increments
lapse_count instead: environmental losses never trip the failure breaker,
but at 10 lapses acquire_cohort stops re-leasing that deliverable: it is
skipped (the rest of the plan stays leasable) and reported in the acquire
response's `blocked` list as {id, code:"LAPSE_LIMIT", reason}. Fix the
environment, then clear it with plan.force_release {reset_counters: true}.
The response also carries scalar `blocked_count` and `needs_operator`.
exhausted:true with needs_operator:true means the plan is stalled on
lapse-limited deliverables (clear with plan.force_release {reset_counters:
true}), not drained.

Targeted acquire: plan.acquire_cohort accepts optional `ids` (only those
deliverables are considered; unknown id -> DELIVERABLE_NOT_FOUND) and
`filter: {"metadata": {key: value}}` (only deliverables whose metadata
equals every pair; others are silently skipped). ids that do not match
filter.metadata are ignored (not reported in blocked). Deliverables with
metadata.kind = "manual" or "gate" are never leased. With `ids`, each requested id
that is not leased appears in `blocked` with code MANUAL, NOT_READY,
LOCKED, LAPSE_LIMIT, FILE_CONFLICT, AFFINITY_HOLD or MAX_COUNT.
"#
}

// ── Plan-of-plans (#154): child plan nodes and project-mode lint ─────────────

/// `plan.lint` in project mode: `project: true` and/or `lines`, with an
/// optional `project_key`; never with a graph selector.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectLintArgs {
    #[serde(default)]
    project: bool,
    #[serde(default)]
    lines: Option<Vec<String>>,
    #[serde(default)]
    project_key: Option<String>,
    #[serde(default)]
    strict: bool,
}

/// Whether `plan.lint` arguments ask for project mode.
fn is_project_lint(args: &Value) -> bool {
    ["project", "lines", "project_key"]
        .iter()
        .any(|k| args.get(k).is_some())
}

impl PlanServer {
    /// The project child lines resolve in: the stored plan's own project,
    /// else the discovered root's.
    fn child_project(
        &self,
        plan_id: Option<&str>,
    ) -> Result<(Option<String>, Option<String>), McpError> {
        if let Some(plan_id) = plan_id
            && let Some((project, line)) = self
                .planner
                .plan_line(&PlanId(plan_id.to_string()))
                .map_err(planner_error_to_mcp)?
        {
            return Ok((Some(project), Some(line)));
        }
        Ok((
            self.planner.project_root().map(ProjectRoot::project_key),
            None,
        ))
    }

    /// One child line: the selected variant in the store, else the plan
    /// file `.cpm-planner/plans/<line>/main.json` (progress unknown).
    fn load_child_line(
        &self,
        project: Option<&str>,
        line: &str,
    ) -> Result<Option<crate::child_plans::ChildPlan>, PlannerError> {
        if let Some(project) = project
            && let Some((_, child)) = self.planner.child_plan(project, line)?
        {
            return Ok(Some(child));
        }
        let Some(root) = self.planner.project_root() else {
            return Ok(None);
        };
        let Ok(file) = root.plan_file(line, "main") else {
            return Ok(None);
        };
        if !root.root().join(&file.rel_path).is_file() {
            return Ok(None);
        }
        let (graph, _) = root.read_graph(&file)?;
        Ok(Some(crate::child_plans::ChildPlan {
            graph,
            complete: std::collections::HashSet::new(),
        }))
    }

    /// Expand `graph`'s child nodes (a no-op without any).
    fn expand_children(
        &self,
        graph: PlanGraph,
        plan_id: Option<&str>,
        schedule: Option<&ScheduleRequest>,
    ) -> Result<crate::child_plans::Expansion, McpError> {
        if !graph
            .deliverables
            .iter()
            .any(crate::child_plans::is_child_node)
        {
            return Ok(crate::child_plans::Expansion {
                graph,
                children: Vec::new(),
                issues: Vec::new(),
            });
        }
        let (project, root_line) = self.child_project(plan_id)?;
        let mut loaded: std::collections::HashMap<String, crate::child_plans::ChildPlan> =
            std::collections::HashMap::new();
        let mut missing: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue = crate::child_plans::child_lines(&graph);
        while let Some(line) = queue.pop() {
            if loaded.contains_key(&line) || missing.contains(&line) {
                continue;
            }
            match self
                .load_child_line(project.as_deref(), &line)
                .map_err(planner_error_to_mcp)?
            {
                Some(child) => {
                    queue.extend(crate::child_plans::child_lines(&child.graph));
                    loaded.insert(line, child);
                }
                None => {
                    missing.insert(line);
                }
            }
        }
        Ok(crate::child_plans::expand(
            &graph,
            root_line.as_deref(),
            schedule,
            |line| loaded.get(line).cloned(),
        ))
    }

    /// `plan.lint`: the expanded graph plus the child-plan findings.
    fn expand_for_lint(
        &self,
        graph: PlanGraph,
        plan_id: Option<&str>,
    ) -> Result<(PlanGraph, Vec<LintFinding>), McpError> {
        let mut findings = crate::child_plans::parent_edge_findings(&graph);
        let expansion = self.expand_children(graph, plan_id, None)?;
        findings.extend(expansion.issues.iter().map(|i| i.finding()));
        Ok((expansion.graph, findings))
    }

    /// `plan.schedule` / `plan.simulate`: the expanded graph; a child that
    /// cannot be expanded is `INVALID_GRAPH`.
    fn expand_for_analysis(
        &self,
        graph: PlanGraph,
        plan_id: Option<&str>,
        schedule: Option<&ScheduleRequest>,
    ) -> Result<PlanGraph, McpError> {
        let expansion = self.expand_children(graph, plan_id, schedule)?;
        match expansion.issues.first() {
            Some(issue) => Err(planner_error_to_mcp(issue.error())),
            None => Ok(expansion.graph),
        }
    }

    /// `plan.lint` in project mode.
    async fn handle_project_lint(&self, args: ProjectLintArgs) -> Result<Value, McpError> {
        if !args.project && args.lines.is_none() {
            return Err(McpError::invalid_params(
                "project mode needs project: true or lines",
                None,
            ));
        }
        let project = self.selector_project(args.project_key)?;
        let mut all: Vec<crate::project_lint::ProjectLine> = Vec::new();
        let summaries = self
            .planner
            .list_plans(&project, false)
            .await
            .map_err(planner_error_to_mcp)?;
        for summary in summaries {
            let Some(selected) = summary.variants.iter().find(|v| v.selected) else {
                continue;
            };
            let plan_id = selected.plan_id.clone();
            let graph = self
                .planner
                .get_plan(&plan_id)
                .await
                .map_err(planner_error_to_mcp)?
                .graph;
            let statuses = self
                .planner
                .status(&plan_id)
                .await
                .map_err(planner_error_to_mcp)?
                .deliverables
                .into_iter()
                .map(|(id, status, ..)| (id, status))
                .collect();
            all.push(crate::project_lint::ProjectLine {
                line: summary.name,
                variant: selected.variant.clone(),
                plan_id: Some(plan_id.0),
                graph,
                statuses: Some(statuses),
            });
        }
        if let Some(root) = self.planner.project_root()
            && root.project_key() == project
        {
            for file in root.list_plan_files().map_err(planner_error_to_mcp)? {
                if file.variant != "main" || all.iter().any(|l| l.line == file.name) {
                    continue;
                }
                let (graph, _) = root.read_graph(&file).map_err(planner_error_to_mcp)?;
                all.push(crate::project_lint::ProjectLine {
                    line: file.name,
                    variant: file.variant,
                    plan_id: None,
                    graph,
                    statuses: None,
                });
            }
        }
        if let Some(lines) = &args.lines {
            let unknown: Vec<&str> = lines
                .iter()
                .filter(|l| !all.iter().any(|p| &p.line == *l))
                .map(String::as_str)
                .collect();
            if !unknown.is_empty() {
                return Err(McpError::invalid_params(
                    format!(
                        "unknown plan line(s) in project '{project}': {}",
                        unknown.join(", ")
                    ),
                    None,
                ));
            }
        }
        let focus = args.lines;
        let strict = args.strict;
        let root = self.planner.project_root().map(|r| r.root().to_path_buf());
        let report = run_blocking(move || {
            let opts = crate::lint::LintOptions {
                root: root.as_deref(),
                strict,
            };
            Ok(crate::project_lint::lint_project_with(
                &all,
                focus.as_deref(),
                &opts,
            ))
        })
        .await?;
        to_value(&report)
    }
}
