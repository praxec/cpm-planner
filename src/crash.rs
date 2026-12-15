//! Least-cost crashing across executor pools (`plan.crash`, #162).
//!
//! A deliverable may declare alternative executor **modes** in
//! `metadata.modes`: `[{"pool", "duration_hours"?, "estimate"?, "cost"}]`.
//! Each mode names the pool (the deliverable's resource, `metadata.owner` by
//! default) that would do the work, how long it takes there and what it
//! costs. [`crash`] solves the classic time-cost trade-off over those modes:
//!
//! 1. every crashable deliverable with modes starts in its cheapest mode
//!    (ties: the slowest), the least-cost point of the curve;
//! 2. while the makespan misses the target, the critical and near-critical
//!    deliverables (total float at most `near_critical_hours`, plus the
//!    levelled driving chain) that have a faster mode are tried in order of
//!    least cost slope (`Δcost / Δduration`); the first step that shortens
//!    the re-levelled makespan is kept and becomes a curve point, every step
//!    tried before it is reported in `rejected` (a pool without capacity, or
//!    a crash that saturates its pool, does not shorten the schedule);
//! 3. it stops when the target is met or no step helps.
//!
//! `manual`/`external`, `gate`, `contract: true`, milestone and child-plan
//! deliverables are never changed. The result's `edits` turn the input graph
//! into the final assignment and feed `plan.fork { edits }` unchanged. Output
//! is a pure function of the graph and the request; no model or network is
//! involved.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::calendar::ScheduleCalendar;
use crate::edits::{GraphEdit, apply_edits};
use crate::estimator::EffortEstimator;
use crate::plan::{Deliverable, Estimate, PlanGraph, PlannerError};
use crate::resource_schedule::{
    ScheduleRequest, calendar_schedule, default_resource_key, resource_schedule_with_cpm,
};
use crate::schedule::{compute_cpm, schedule_rows, scheduled_length};
use crate::simulate::{SimulateRequest, simulate_on_calendar};

/// Metadata key holding a deliverable's alternative executor modes.
pub const MODES_KEY: &str = "modes";

/// Metadata key naming the cost unit (any deliverable; first one wins).
pub const COST_UNIT_KEY: &str = "cost_unit";

/// Cost unit when no deliverable names one.
pub const DEFAULT_COST_UNIT: &str = "units";

/// Share of the CPM makespan used as `near_critical_hours` when absent.
pub const DEFAULT_NEAR_CRITICAL_SHARE: f32 = 0.1;

const EPS: f32 = 1e-3;

/// One alternative executor mode of a deliverable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mode {
    /// Pool (resource name) that does the work in this mode.
    pub pool: String,
    /// Scheduled length in this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_hours: Option<f32>,
    /// Three-point estimate in this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Estimate>,
    /// Cost of the deliverable in this mode, in the plan's cost unit.
    pub cost: f32,
}

impl Mode {
    /// Scheduled length in this mode: `duration_hours`, else
    /// `estimate.likely`, else `current` (a cost-only mode).
    pub fn length(&self, current: f32) -> f32 {
        self.duration_hours
            .or(self.estimate.map(|e| e.likely))
            .unwrap_or(current)
    }
}

/// The modes `d` declares, `Ok(None)` when it declares none.
///
/// # Errors
///
/// A reason naming the deliverable when `metadata.modes` is not an array of
/// modes, is empty, or holds a negative or non-finite cost or duration.
pub fn modes_of(d: &Deliverable) -> Result<Option<Vec<Mode>>, String> {
    let Some(raw) = d.metadata.get(MODES_KEY) else {
        return Ok(None);
    };
    let modes: Vec<Mode> = serde_json::from_value(raw.clone())
        .map_err(|e| format!("metadata.modes of '{}' is malformed: {e}", d.id))?;
    if modes.is_empty() {
        return Err(format!("metadata.modes of '{}' is empty", d.id));
    }
    for m in &modes {
        let hours = m
            .duration_hours
            .into_iter()
            .chain(m.estimate.map(|e| e.likely));
        if !m.cost.is_finite() || m.cost < 0.0 {
            return Err(format!(
                "metadata.modes of '{}': cost of pool '{}' must be finite and >= 0",
                d.id, m.pool
            ));
        }
        if m.pool.trim().is_empty() {
            return Err(format!("metadata.modes of '{}': pool is blank", d.id));
        }
        for h in hours {
            if !h.is_finite() || !(0.0..=crate::plan::MAX_HOURS).contains(&h) {
                return Err(format!(
                    "metadata.modes of '{}': hours of pool '{}' out of range",
                    d.id, m.pool
                ));
            }
        }
    }
    Ok(Some(modes))
}

/// Whether `d` may change executor mode: never `manual`/`external`, `gate`,
/// `contract: true`, milestone or child-plan deliverables.
pub fn is_crashable(d: &Deliverable) -> bool {
    let meta = |k: &str| d.metadata.get(k);
    let kind = meta("kind").and_then(Value::as_str);
    !d.is_milestone()
        && !matches!(kind, Some("manual" | "external" | "gate"))
        && meta("external").and_then(Value::as_bool) != Some(true)
        && meta("contract").and_then(Value::as_bool) != Some(true)
        && meta("child_plan").is_none()
}

/// The graph-wide cost unit: the first `metadata.cost_unit` string.
pub fn cost_unit(graph: &PlanGraph) -> String {
    graph
        .deliverables
        .iter()
        .find_map(|d| d.metadata.get(COST_UNIT_KEY).and_then(Value::as_str))
        .unwrap_or(DEFAULT_COST_UNIT)
        .to_string()
}

/// The pool `d` currently uses under `key`.
pub fn pool_of<'d>(d: &'d Deliverable, key: &str) -> Option<&'d str> {
    d.metadata.get(key).and_then(Value::as_str)
}

/// Edits that move `d` to `mode` (pool under `key`, then length).
pub fn mode_edits(d: &Deliverable, mode: &Mode, key: &str) -> Vec<GraphEdit> {
    let mut out = Vec::new();
    if pool_of(d, key) != Some(mode.pool.as_str()) {
        out.push(GraphEdit::SetMetadata {
            id: d.id.clone(),
            key: key.to_string(),
            value: Value::String(mode.pool.clone()),
        });
    }
    if let Some(e) = mode.estimate
        && d.estimate != Some(e)
    {
        out.push(GraphEdit::SetEstimate {
            id: d.id.clone(),
            estimate: Some(e),
        });
    }
    // `duration_hours` and `estimated_effort_hours` shadow an estimate, so an
    // estimate-only mode also sets the duration when either is present.
    let duration = mode.duration_hours.or_else(|| {
        mode.estimate
            .filter(|_| d.duration_hours.is_some() || d.estimated_effort_hours.is_some())
            .map(|e| e.likely)
    });
    if let Some(h) = duration
        && d.duration_hours != Some(h)
    {
        out.push(GraphEdit::SetDuration {
            id: d.id.clone(),
            hours: Some(h),
        });
    }
    out
}

/// Input to [`crash`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrashRequest {
    /// Makespan to reach, hours (wall-clock hours from the start on a
    /// calendar).
    pub target_hours: f32,
    /// Capacities; when present every step is re-levelled and the levelled
    /// makespan is the one crashed.
    #[serde(default)]
    pub schedule: Option<ScheduleRequest>,
    /// Total float up to which a deliverable counts as near-critical;
    /// [`DEFAULT_NEAR_CRITICAL_SHARE`] of the CPM makespan when absent.
    #[serde(default)]
    pub near_critical_hours: Option<f32>,
}

/// One deliverable's executor mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub id: String,
    pub pool: String,
    pub duration_hours: f32,
    pub cost: f32,
}

/// One point of the time-cost curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub makespan: f32,
    pub cost: f32,
    /// What changed from the previous point; empty for the first
    /// (least-cost) point.
    pub assignment_changes: Vec<Assignment>,
}

/// A crash step that did not shorten the schedule, or could not be placed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrashRejection {
    pub id: String,
    pub pool: String,
    pub reason: String,
}

/// Everything [`crash`] reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrashReport {
    pub target_hours: f32,
    /// The final makespan is at most the target.
    pub met: bool,
    /// Final makespan (levelled when capacities were given).
    pub makespan: f32,
    /// Summed mode cost of the final assignment.
    pub cost: f32,
    pub cost_unit: String,
    /// Final mode of every crashable deliverable with modes, by id.
    pub assignment: Vec<Assignment>,
    /// Least-cost point first, then one point per kept step.
    pub curve: Vec<CurvePoint>,
    /// Steps tried and not kept, by id then pool (latest reason).
    pub rejected: Vec<CrashRejection>,
    /// `plan.fork` edits from the input graph to the final assignment.
    pub edits: Vec<GraphEdit>,
}

struct Measure {
    makespan: f32,
    /// Critical and near-critical deliverable ids.
    critical: BTreeSet<String>,
}

fn round(v: f32) -> f32 {
    ((f64::from(v) * 100.0).round() / 100.0) as f32
}

fn measure(
    graph: &PlanGraph,
    schedule: Option<&ScheduleRequest>,
    calendar: Option<&ScheduleCalendar>,
    near: Option<f32>,
) -> Result<Measure, PlannerError> {
    let cpm = compute_cpm(graph)?;
    let near = near.unwrap_or(DEFAULT_NEAR_CRITICAL_SHARE * cpm.critical_path_duration);
    let mut critical: BTreeSet<String> = schedule_rows(graph, &cpm)
        .into_iter()
        .filter(|r| !r.synthetic && r.float <= near + EPS)
        .map(|r| r.id)
        .collect();
    let makespan = match schedule {
        None => cpm.critical_path_duration,
        Some(s) => {
            let levelled = match calendar {
                None => resource_schedule_with_cpm(graph, s, &cpm)?,
                Some(c) => calendar_schedule(graph, s, c)?,
            };
            critical.extend(levelled.driving_chain.into_iter().map(|l| l.id));
            levelled.makespan
        }
    };
    Ok(Measure { makespan, critical })
}

struct Slot {
    modes: Vec<Mode>,
    /// Index of the current mode.
    current: usize,
}

/// Crash `graph` toward `req.target_hours`. See the module docs.
///
/// # Errors
///
/// [`PlannerError::InvalidGraph`] when the graph does not simulate (as from
/// `plan.simulate`), [`PlannerError::InvalidValue`] for a malformed
/// `metadata.modes` or an out-of-range target, and
/// [`PlannerError::InvalidCapacities`] when the least-cost assignment needs
/// a pool with no capacity.
pub fn crash(
    graph: &PlanGraph,
    req: &CrashRequest,
    calendar: Option<&ScheduleCalendar>,
) -> Result<CrashReport, PlannerError> {
    if !req.target_hours.is_finite() || req.target_hours < 0.0 {
        return Err(PlannerError::InvalidValue {
            reason: format!(
                "target_hours must be finite and >= 0; got {}",
                req.target_hours
            ),
        });
    }
    if let Some(n) = req.near_critical_hours
        && (!n.is_finite() || n < 0.0)
    {
        return Err(PlannerError::InvalidValue {
            reason: format!("near_critical_hours must be finite and >= 0; got {n}"),
        });
    }
    simulate_on_calendar(
        graph,
        &SimulateRequest {
            schedule: req.schedule.clone(),
            monte_carlo: None,
            risk: None,
        },
        calendar.filter(|_| req.schedule.is_some()),
    )?;
    let key = req
        .schedule
        .as_ref()
        .map_or_else(default_resource_key, |s| s.resource_key.clone());
    let estimator = EffortEstimator::new();

    // Least-cost start: cheapest mode, ties to the slowest.
    let mut slots: BTreeMap<String, Slot> = BTreeMap::new();
    for d in &graph.deliverables {
        let Some(modes) = modes_of(d).map_err(|reason| PlannerError::InvalidValue { reason })?
        else {
            continue;
        };
        if !is_crashable(d) {
            continue;
        }
        let now = scheduled_length(d, &estimator);
        let current = (0..modes.len())
            .min_by(|&a, &b| {
                modes[a]
                    .cost
                    .total_cmp(&modes[b].cost)
                    .then(modes[b].length(now).total_cmp(&modes[a].length(now)))
                    .then(modes[a].pool.cmp(&modes[b].pool))
            })
            .expect("modes_of refuses an empty list");
        slots.insert(d.id.clone(), Slot { modes, current });
    }
    let by_id = |g: &PlanGraph, id: &str| -> Deliverable {
        g.deliverables
            .iter()
            .find(|d| d.id == id)
            .cloned()
            .expect("slot ids come from the graph")
    };
    let start_edits: Vec<GraphEdit> = slots
        .iter()
        .flat_map(|(id, s)| mode_edits(&by_id(graph, id), &s.modes[s.current], &key))
        .collect();
    let mut current = apply_edits(graph, &start_edits)?;
    let schedule = req.schedule.as_ref();
    let mut m = measure(&current, schedule, calendar, req.near_critical_hours)?;

    let lengths = |g: &PlanGraph, id: &str, s: &Slot, i: usize| -> f32 {
        s.modes[i].length(scheduled_length(&by_id(g, id), &estimator))
    };
    let cost_of = |slots: &BTreeMap<String, Slot>| -> f32 {
        round(slots.values().map(|s| s.modes[s.current].cost).sum())
    };
    let mut curve = vec![CurvePoint {
        makespan: round(m.makespan),
        cost: cost_of(&slots),
        assignment_changes: Vec::new(),
    }];
    let mut rejected: BTreeMap<(String, String), String> = BTreeMap::new();

    while m.makespan > req.target_hours + EPS {
        // Faster modes of critical deliverables, least cost slope first.
        let mut steps: Vec<(f32, String, usize)> = Vec::new();
        for (id, s) in &slots {
            if !m.critical.contains(id) {
                continue;
            }
            let now_len = lengths(&current, id, s, s.current);
            let now_cost = s.modes[s.current].cost;
            for (i, mode) in s.modes.iter().enumerate() {
                let saved = now_len - mode.length(now_len);
                if i == s.current || saved <= EPS {
                    continue;
                }
                steps.push(((mode.cost - now_cost) / saved, id.clone(), i));
            }
        }
        steps.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut kept = None;
        for (_, id, i) in steps {
            let s = &slots[&id];
            let mode = &s.modes[i];
            let edits = mode_edits(&by_id(&current, &id), mode, &key);
            let tried = apply_edits(&current, &edits).and_then(|g| {
                measure(&g, schedule, calendar, req.near_critical_hours).map(|n| (g, n))
            });
            let rkey = (id.clone(), mode.pool.clone());
            match tried {
                Ok((g, n)) if n.makespan < m.makespan - EPS => {
                    rejected.remove(&rkey);
                    kept = Some((id, i, g, n));
                    break;
                }
                Ok((_, n)) => {
                    rejected.insert(
                        rkey,
                        format!(
                            "makespan does not shrink ({} h -> {} h): pool '{}' saturates or \
                             '{id}' does not drive the finish",
                            round(m.makespan),
                            round(n.makespan),
                            mode.pool
                        ),
                    );
                }
                Err(PlannerError::InvalidCapacities { missing }) => {
                    rejected.insert(
                        rkey,
                        format!("no capacity for pool(s) [{}]", missing.join(", ")),
                    );
                }
                Err(e) => {
                    rejected.insert(rkey, e.to_string());
                }
            }
        }
        let Some((id, i, g, n)) = kept else {
            break;
        };
        current = g;
        m = n;
        let slot = slots.get_mut(&id).expect("kept step names a slot");
        slot.current = i;
        let mode = &slot.modes[i];
        let change = Assignment {
            id: id.clone(),
            pool: mode.pool.clone(),
            duration_hours: round(scheduled_length(&by_id(&current, &id), &estimator)),
            cost: round(mode.cost),
        };
        curve.push(CurvePoint {
            makespan: round(m.makespan),
            cost: cost_of(&slots),
            assignment_changes: vec![change],
        });
    }

    let assignment = slots
        .iter()
        .map(|(id, s)| Assignment {
            id: id.clone(),
            pool: s.modes[s.current].pool.clone(),
            duration_hours: round(scheduled_length(&by_id(&current, id), &estimator)),
            cost: round(s.modes[s.current].cost),
        })
        .collect();
    let edits = slots
        .iter()
        .flat_map(|(id, s)| mode_edits(&by_id(graph, id), &s.modes[s.current], &key))
        .collect();
    Ok(CrashReport {
        target_hours: req.target_hours,
        met: m.makespan <= req.target_hours + EPS,
        makespan: round(m.makespan),
        cost: cost_of(&slots),
        cost_unit: cost_unit(graph),
        assignment,
        curve,
        rejected: rejected
            .into_iter()
            .map(|((id, pool), reason)| CrashRejection { id, pool, reason })
            .collect(),
        edits,
    })
}
