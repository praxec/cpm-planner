//! Shared CPM computation: turns a validated [`PlanGraph`] into a
//! [`CriticalPathResult`]. Used when a plan is submitted, when the store
//! recomputes results cached by an older kernel version, and by the
//! read-only analysis tools.
//!
//! Only [`compute_cpm`] is public; the row builders and length helpers are
//! crate-internal.

use crate::algorithm::CpmAlgorithm;
use crate::estimator::EffortEstimator;
use crate::plan::{
    Deliverable, FINISH_ID, MilestoneRow, PlanGraph, PlannerError, Relation, START_ID, ScheduleRow,
};
use crate::task::{CriticalPathResult, DependencyLink, Task, TaskKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Run the CPM kernel over `graph`, exactly as `plan.submit` does.
///
/// Each deliverable's scheduled length is `duration_hours`, else
/// `estimated_effort_hours`, else `estimate.likely`, else `0` for a
/// milestone, else a default-config estimator's kind-aware effort. The
/// synthetic `__start__` / `__finish__` tasks are added, so the result's
/// `tasks` and `critical_path` include them.
///
/// `graph` should already be valid (as `plan.submit` would accept it). If
/// the kernel still leaves tasks unscheduled (a cycle or duplicate id
/// slipped through), the result surfaces as [`PlannerError::InvalidGraph`]
/// instead of a confidently-wrong schedule.
///
/// # Errors
///
/// [`PlannerError::InvalidGraph`] when any task could not be scheduled.
pub fn compute_cpm(graph: &PlanGraph) -> Result<CriticalPathResult, PlannerError> {
    let estimator = EffortEstimator::new();
    let mut tasks: Vec<Task> = graph
        .deliverables
        .iter()
        .map(|d| deliverable_to_task(d, &estimator))
        .collect();
    add_endpoints(graph, &mut tasks);
    let result = CpmAlgorithm::calculate(&mut tasks);
    if !result.unscheduled.is_empty() {
        return Err(PlannerError::InvalidGraph {
            reason: format!(
                "internal CPM inconsistency: deliverables passed cycle validation but \
                 could not be scheduled: [{}]",
                result.unscheduled.join(", ")
            ),
        });
    }
    Ok(result)
}

/// Inject the synthetic zero-effort `__start__` / `__finish__` tasks.
/// Every root deliverable depends on `__start__`; `__finish__` depends on
/// every sink (a deliverable no other deliverable lists as a prerequisite)
/// and on every deliverable whose finish no `fs`/`ff` edge without a lead
/// carries forward.
/// Only the CPM input is touched; the stored graph never contains them.
#[doc(hidden)]
pub fn add_endpoints(graph: &PlanGraph, tasks: &mut Vec<Task>) {
    // A deliverable whose finish no successor link keeps at or before that
    // successor's finish (only `ss`/`sf` links or leads point at it) also
    // feeds `__finish__`, so the project end covers it (#160). With
    // finish-to-start edges and no leads these are exactly the sinks.
    let covered: HashSet<&str> = graph
        .deliverables
        .iter()
        .flat_map(|d| d.prerequisites.iter())
        .filter(|p| !p.relation().from_start() && p.lag_hours() >= 0.0)
        .map(|p| p.id())
        .collect();
    for t in tasks.iter_mut().filter(|t| t.dependencies.is_empty()) {
        t.dependencies.push(START_ID.to_string());
    }
    let sinks: Vec<String> = graph
        .deliverables
        .iter()
        .filter(|d| !covered.contains(d.id.as_str()))
        .map(|d| d.id.clone())
        .collect();
    tasks.push(endpoint_task(START_ID, Vec::new()));
    let finish_deps = if sinks.is_empty() {
        vec![START_ID.to_string()]
    } else {
        sinks
    };
    tasks.push(endpoint_task(FINISH_ID, finish_deps));
}

fn endpoint_task(id: &str, dependencies: Vec<String>) -> Task {
    Task {
        id: id.to_string(),
        name: id.to_string(),
        kind: TaskKind::Custom {
            description: String::new(),
        },
        effort_hours: 0.0,
        dependencies,
        ..Task::default()
    }
}

/// Kind-aware effort derived from `metadata`, used as the last resort when
/// neither an explicit effort, a three-point estimate nor a milestone
/// zero-length rule applies.
fn derived_effort(d: &Deliverable, estimator: &EffortEstimator) -> f32 {
    let kind = TaskKind::Custom {
        description: d
            .metadata
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    };
    // Coarse complexity hint from metadata; defaults to false.
    let is_complex = d
        .metadata
        .get("complexity")
        .or_else(|| d.metadata.get("is_complex"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    estimator.estimate(&kind, is_complex)
}

/// Scheduled length in hours for a deliverable. Precedence:
/// `duration_hours`, else `estimated_effort_hours`, else `estimate.likely`,
/// else `0.0` for a milestone with no duration, else the estimator's
/// kind-aware effort.
#[doc(hidden)]
pub fn scheduled_length(d: &Deliverable, estimator: &EffortEstimator) -> f32 {
    if let Some(hours) = d.duration_hours {
        return hours;
    }
    if let Some(hours) = d.estimated_effort_hours {
        return hours;
    }
    if let Some(estimate) = d.estimate {
        return estimate.likely;
    }
    if d.is_milestone() {
        return 0.0;
    }
    derived_effort(d, estimator)
}

/// Cost basis in hours for a deliverable: `estimated_effort_hours`, else
/// `estimate.likely`, else `0.0` for a milestone, else the estimator's
/// kind-aware effort. Unlike [`scheduled_length`] this ignores
/// `duration_hours`: calendar time is not cost.
#[doc(hidden)]
pub fn effort_basis(d: &Deliverable, estimator: &EffortEstimator) -> f32 {
    if let Some(hours) = d.estimated_effort_hours {
        return hours;
    }
    if let Some(estimate) = d.estimate {
        return estimate.likely;
    }
    if d.is_milestone() {
        return 0.0;
    }
    derived_effort(d, estimator)
}

/// Convert each [`Deliverable`] into a [`Task`] for the CPM kernel.
///
/// The task's scheduled length comes from [`scheduled_length`]; a
/// `complexity` hint can be carried in `metadata` (boolean
/// `complexity`/`is_complex`) to opt a deliverable into the configured
/// complexity multiplier.
#[doc(hidden)]
pub fn deliverable_to_task(d: &Deliverable, estimator: &EffortEstimator) -> Task {
    let description = d
        .metadata
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let kind = TaskKind::Custom { description };

    let scheduled_hours = scheduled_length(d, estimator);
    // A dependency reached only by `fs` edges keeps one lag: a repeated id
    // takes its largest, independent of order (0 is not stored). A
    // dependency with any other relationship keeps every edge as a link.
    let mixed: HashSet<&str> = d
        .prerequisites
        .iter()
        .filter(|p| p.relation() != Relation::Fs)
        .map(|p| p.id())
        .collect();
    let mut fs_lag: HashMap<&str, f32> = HashMap::new();
    let mut links_by_dependency: HashMap<String, Vec<DependencyLink>> = HashMap::new();
    for p in &d.prerequisites {
        if mixed.contains(p.id()) {
            links_by_dependency
                .entry(p.id().to_string())
                .or_default()
                .push(DependencyLink {
                    relation: p.relation(),
                    lag_hours: p.lag_hours(),
                });
        } else {
            let lag = fs_lag.entry(p.id()).or_insert(p.lag_hours());
            *lag = lag.max(p.lag_hours());
        }
    }
    let lag_by_dependency: HashMap<String, f32> = fs_lag
        .into_iter()
        .filter(|(_, lag)| *lag != 0.0)
        .map(|(id, lag)| (id.to_string(), lag))
        .collect();

    Task {
        id: d.id.clone(),
        name: d.id.clone(),
        kind,
        effort_hours: scheduled_hours,
        lag_by_dependency,
        links_by_dependency,
        dependencies: crate::graph::prerequisite_ids(d)
            .map(str::to_string)
            .collect(),
        ..Task::default()
    }
}

/// Schedule rows for `graph`: `__start__`, each deliverable in graph order,
/// then `__finish__`. The synthetic endpoints are flagged. Shared by
/// `plan.status` and `plan.simulate` so both report identical rows.
#[doc(hidden)]
pub fn schedule_rows(graph: &PlanGraph, cpm: &CriticalPathResult) -> Vec<ScheduleRow> {
    let by_id = task_index(cpm);
    let floats = float_kinds(&cpm.tasks);
    let float_of: HashMap<&str, FloatKinds> = cpm
        .tasks
        .iter()
        .zip(floats)
        .map(|(t, f)| (t.id.as_str(), f))
        .collect();
    let task_of = |id: &str| by_id.get(id).copied();
    let row_of = |t: &Task, synthetic: bool| {
        let f = float_of.get(t.id.as_str()).copied().unwrap_or_default();
        ScheduleRow {
            id: t.id.clone(),
            es: t.earliest_start,
            ef: t.earliest_finish,
            ls: t.latest_start,
            lf: t.latest_finish,
            float: t.float,
            critical: t.is_critical,
            synthetic,
            free_float: f.free,
            independent_float: f.independent,
            interfering_float: f.interfering,
        }
    };
    let mut rows: Vec<ScheduleRow> = Vec::new();
    rows.extend(task_of(START_ID).map(|t| row_of(t, true)));
    rows.extend(
        graph
            .deliverables
            .iter()
            .filter_map(|d| task_of(&d.id))
            .map(|t| row_of(t, false)),
    );
    rows.extend(task_of(FINISH_ID).map(|t| row_of(t, true)));
    rows
}

/// Milestone rows for `graph`; `is_complete` supplies each milestone's
/// completion flag (`plan.simulate` has no statuses and passes `false`).
#[doc(hidden)]
pub fn milestone_rows(
    graph: &PlanGraph,
    cpm: &CriticalPathResult,
    is_complete: impl Fn(&str) -> bool,
) -> Vec<MilestoneRow> {
    let by_id = task_index(cpm);
    graph
        .deliverables
        .iter()
        .filter(|d| d.is_milestone())
        .filter_map(|d| {
            let task = *by_id.get(d.id.as_str())?;
            Some(MilestoneRow {
                id: d.id.clone(),
                critical_path: CpmAlgorithm::trace_path_to(&cpm.tasks, &d.id),
                hours: task.earliest_finish,
                complete: is_complete(&d.id),
            })
        })
        .collect()
}

/// Id -> task lookup over a CPM result, built once per row listing.
fn task_index(cpm: &CriticalPathResult) -> HashMap<&str, &Task> {
    cpm.tasks.iter().map(|t| (t.id.as_str(), t)).collect()
}

/// Free, independent and interfering float of one task (#161).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct FloatKinds {
    free: f32,
    independent: f32,
    interfering: f32,
}

/// Slack a link leaves before it binds its successor's early dates: the
/// successor's constrained end (start for `fs`/`ss`, finish for `ff`/`sf`)
/// minus the lag minus the task's constraining end (finish for `fs`/`ff`,
/// start for `ss`/`sf`).
fn link_slack(link: DependencyLink, own_start: f32, own_finish: f32, succ: &Task) -> f32 {
    let succ_end = if link.relation.to_finish() {
        succ.earliest_finish
    } else {
        succ.earliest_start
    };
    let own = if link.relation.from_start() {
        own_start
    } else {
        own_finish
    };
    succ_end - link.lag_hours - own
}

/// Free, independent and interfering float of every task, by index, over a
/// computed CPM result (`docs/precedence.md`).
///
/// - free: how far the task can slip without delaying any successor's
///   earliest dates (or the project finish), with every predecessor early;
/// - independent: the same slack when every predecessor finishes as late
///   as it may, floored at 0;
/// - interfering: total float minus free float.
fn float_kinds(tasks: &[Task]) -> Vec<FloatKinds> {
    let project_end = tasks
        .iter()
        .map(|t| t.earliest_finish)
        .fold(0.0_f32, f32::max);
    let index: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let succs = crate::algorithm::successor_links(tasks);
    tasks
        .iter()
        .zip(&succs)
        .map(|(t, succ)| {
            let slack_from = |start: f32, finish: f32| {
                succ.iter()
                    .map(|&(j, link)| link_slack(link, start, finish, &tasks[j]))
                    .fold(project_end - finish, f32::min)
            };
            let total = t.float.max(0.0);
            let free = slack_from(t.earliest_start, t.earliest_finish).clamp(0.0, total);
            let mut seen: HashSet<&str> = HashSet::new();
            let late_start = t
                .dependencies
                .iter()
                .filter(|d| seen.insert(d.as_str()))
                .filter_map(|d| index.get(d.as_str()).map(|&p| (d, &tasks[p])))
                .flat_map(|(d, p)| {
                    t.links(d)
                        .map(|l| l.earliest_start(p.latest_start, p.latest_finish, t.effort_hours))
                })
                .fold(0.0_f32, f32::max);
            let independent =
                slack_from(late_start, late_start + t.effort_hours).clamp(0.0, free);
            FloatKinds {
                free,
                independent,
                interfering: (total - free).max(0.0),
            }
        })
        .collect()
}

/// A deliverable on a near-critical path (#161): positive total float at
/// or below the threshold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NearCritical {
    pub id: String,
    pub total_float: f32,
}

/// Share of the CPM makespan that is the default `near_critical_hours`.
pub const NEAR_CRITICAL_SHARE: f32 = 0.1;

/// Non-synthetic rows with `0 < float <= hours`, smallest float first, then
/// id. `hours` defaults to [`NEAR_CRITICAL_SHARE`] of the makespan (the
/// largest `ef` in `rows`). Critical rows (float below 1e-3) are excluded.
pub fn near_critical(rows: &[ScheduleRow], hours: Option<f32>) -> Vec<NearCritical> {
    let makespan = rows.iter().map(|r| r.ef).fold(0.0_f32, f32::max);
    let limit = hours.unwrap_or(makespan * NEAR_CRITICAL_SHARE);
    let mut out: Vec<NearCritical> = rows
        .iter()
        .filter(|r| !r.synthetic && !r.critical && r.float > 0.0 && r.float <= limit)
        .map(|r| NearCritical {
            id: r.id.clone(),
            total_float: r.float,
        })
        .collect();
    out.sort_by(|a, b| {
        a.total_float
            .total_cmp(&b.total_float)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}
