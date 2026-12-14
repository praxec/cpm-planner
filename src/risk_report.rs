//! IDesign risk report for the scorecard: the four risk metrics, configurable
//! band and target thresholds, and optional recommended actions.
//!
//! Metrics (N counts activities with non-zero scheduled duration; milestones
//! and the synthetic endpoints are excluded; F_i is CPM total float in hours,
//! M the largest F_i):
//!
//! - criticality: `(4C + 3R + 2Y + G) / 4N`
//! - fibonacci: `(φ³C + φ²R + φY + G) / φ³N`
//! - activity: `1 - ΣF_i / (M N)`
//! - geometric activity: `1 - ((Π(F_i + 1))^(1/N) - 1) / M` (offset one hour)
//!
//! Reported values are rounded to 6 decimals.
//!
//! C, R, Y and G count the critical (zero float), red, yellow and green
//! activities under the configured [`BandsRequest`].
//!
//! Actions follow IDesign risk practice: decompress a plan above the target
//! band (move the finish out so every activity gains float), recompress one
//! below it, use Fibonacci risk as the tie-breaker when activity and
//! criticality risk disagree, and distrust activity risk when one float is
//! an outlier. They are recommendations computed from the CPM floats, never
//! edits applied to the plan.

use crate::plan::{PlanGraph, PlannerError};
use crate::risk::{
    AbsoluteThresholds, ActivityRiskResult, BandThresholds, CriticalityBand, RiskBandFlag,
    RiskTargets, ValidatedThresholdSet, activity_risk_f64, classify_band, criticality_risk,
    fibonacci_risk, geometric_activity_risk,
};
use crate::task::Task;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// ── Request ──────────────────────────────────────────────────────────────────

/// The `risk` argument of `plan.simulate`, `plan.compare` and
/// `plan.optimize`. Every field is optional; the defaults reproduce the
/// scorecard's historical `risk_band`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskRequest {
    /// How non-zero float is binned (default relative thirds).
    #[serde(default)]
    pub bands: BandsRequest,
    /// Target band and action triggers.
    #[serde(default)]
    pub thresholds: ThresholdsRequest,
    /// The metric `risk.risk_band` and the decompress/compress actions use.
    #[serde(default)]
    pub headline: RiskMetric,
    /// Compute recommended actions (default false).
    #[serde(default)]
    pub actions: bool,
}

/// Band cut-offs: ratios of the max float, or absolute hours.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum BandsRequest {
    /// Red when `F / M <= high_end`, yellow when `<= medium_end`.
    Relative {
        #[serde(default = "third")]
        high_end: f64,
        #[serde(default = "two_thirds")]
        medium_end: f64,
    },
    /// Red when `F <= red_max_hours`, yellow when `<= yellow_max_hours`.
    Absolute {
        red_max_hours: f64,
        yellow_max_hours: f64,
    },
}

fn third() -> f64 {
    1.0 / 3.0
}
fn two_thirds() -> f64 {
    2.0 / 3.0
}

impl Default for BandsRequest {
    fn default() -> Self {
        Self::Relative {
            high_end: third(),
            medium_end: two_thirds(),
        }
    }
}

/// Target band and action triggers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdsRequest {
    /// Below this the plan is over-decompressed (default 0.4).
    #[serde(default = "d_low")]
    pub low: f64,
    /// Above this the plan is high risk (default 0.75).
    #[serde(default = "d_high")]
    pub high: f64,
    /// The value decompression or compression aims for (default 0.5).
    #[serde(default = "d_target")]
    pub target: f64,
    /// `|activity - criticality|` above this triggers the tie-breaker
    /// action (default 0.2).
    #[serde(default = "d_divergence")]
    pub divergence: f64,
    /// A float above `mean + outlier_sigma × stddev` is an outlier
    /// (default 2.0).
    #[serde(default = "d_sigma")]
    pub outlier_sigma: f64,
}

fn d_low() -> f64 {
    0.4
}
fn d_high() -> f64 {
    0.75
}
fn d_target() -> f64 {
    0.5
}
fn d_divergence() -> f64 {
    0.2
}
fn d_sigma() -> f64 {
    2.0
}

impl Default for ThresholdsRequest {
    fn default() -> Self {
        Self {
            low: d_low(),
            high: d_high(),
            target: d_target(),
            divergence: d_divergence(),
            outlier_sigma: d_sigma(),
        }
    }
}

/// One of the four IDesign risk metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskMetric {
    #[default]
    Criticality,
    Fibonacci,
    Activity,
    GeometricActivity,
}

impl RiskMetric {
    fn name(self) -> &'static str {
        match self {
            Self::Criticality => "criticality",
            Self::Fibonacci => "fibonacci",
            Self::Activity => "activity",
            Self::GeometricActivity => "geometric_activity",
        }
    }
}

/// A validated [`RiskRequest`].
#[derive(Debug, Clone, Copy)]
pub struct RiskConfig {
    bands: BandThresholds,
    targets: RiskTargets,
    divergence: f64,
    outlier_sigma: f64,
    headline: RiskMetric,
    actions: bool,
    request: RiskRequest,
}

impl Default for RiskConfig {
    fn default() -> Self {
        let request = RiskRequest::default();
        Self {
            bands: BandThresholds::default(),
            targets: RiskTargets::default(),
            divergence: d_divergence(),
            outlier_sigma: d_sigma(),
            headline: RiskMetric::Criticality,
            actions: false,
            request,
        }
    }
}

impl RiskRequest {
    /// Check every field.
    ///
    /// # Errors
    /// [`PlannerError::InvalidValue`] naming the first bad field.
    pub fn validate(&self) -> Result<RiskConfig, PlannerError> {
        let invalid = |reason: String| PlannerError::InvalidValue {
            reason: format!("risk.{reason}"),
        };
        let bands = match self.bands {
            BandsRequest::Relative {
                high_end,
                medium_end,
            } => BandThresholds::Relative(
                ValidatedThresholdSet::try_new(high_end, medium_end)
                    .map_err(|r| invalid(format!("bands: {r}")))?,
            ),
            BandsRequest::Absolute {
                red_max_hours,
                yellow_max_hours,
            } => BandThresholds::Absolute(
                AbsoluteThresholds::try_new(red_max_hours, yellow_max_hours)
                    .map_err(|r| invalid(format!("bands: {r}")))?,
            ),
        };
        let t = &self.thresholds;
        let targets = RiskTargets::try_new(t.low, t.target, t.high)
            .map_err(|r| invalid(format!("thresholds: {r}")))?;
        if !(t.divergence > 0.0 && t.divergence <= 1.0) {
            return Err(invalid(format!(
                "thresholds.divergence must be in (0, 1]; got {}",
                t.divergence
            )));
        }
        if !(t.outlier_sigma.is_finite() && t.outlier_sigma > 0.0) {
            return Err(invalid(format!(
                "thresholds.outlier_sigma must be finite and > 0; got {}",
                t.outlier_sigma
            )));
        }
        Ok(RiskConfig {
            bands,
            targets,
            divergence: t.divergence,
            outlier_sigma: t.outlier_sigma,
            headline: self.headline,
            actions: self.actions,
            request: *self,
        })
    }
}

/// Validate an optional request; `None` is the default configuration.
///
/// # Errors
/// As [`RiskRequest::validate`].
pub fn risk_config(req: Option<&RiskRequest>) -> Result<RiskConfig, PlannerError> {
    req.map_or_else(|| Ok(RiskConfig::default()), RiskRequest::validate)
}

impl RiskConfig {
    /// The target band.
    #[must_use]
    pub fn targets(&self) -> &RiskTargets {
        &self.targets
    }

    /// The band thresholds.
    #[must_use]
    pub fn bands(&self) -> &BandThresholds {
        &self.bands
    }
}

// ── Report ───────────────────────────────────────────────────────────────────

/// The scorecard's `risk` object.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RiskSummary {
    pub criticality: f64,
    pub fibonacci: f64,
    pub activity: f64,
    pub geometric_activity: f64,
    pub counts: BandCounts,
    /// The largest float among the counted activities, hours.
    pub max_float_hours: f64,
    /// The metric `risk_band` flags.
    pub headline: RiskMetric,
    /// `in_target`, `high_risk`, `over_decompressed`, or `not_applicable`
    /// when no activity is counted.
    pub risk_band: String,
    /// The band cut-offs used.
    pub bands: BandsRequest,
    /// The thresholds used.
    pub thresholds: ThresholdsRequest,
    /// Activities whose float is above `mean + outlier_sigma × stddev`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outliers: Vec<FloatOutlier>,
    /// Recommended actions; only when the request asked for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<RiskAction>,
}

/// Activities per band; `n` is their total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BandCounts {
    pub critical: usize,
    pub red: usize,
    pub yellow: usize,
    pub green: usize,
    pub n: usize,
}

/// One outlier float.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatOutlier {
    pub id: String,
    pub float_hours: f64,
    /// `mean + outlier_sigma × stddev`, hours.
    pub threshold_hours: f64,
}

/// What an action recommends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskActionKind {
    /// Headline risk above `high`.
    Decompress,
    /// Headline risk below `low`.
    Compress,
    /// Activity and criticality risk disagree by more than `divergence`.
    MetricsDiverge,
    /// At least one float is an outlier.
    FloatOutlier,
}

/// One recommended action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskAction {
    pub kind: RiskActionKind,
    /// The numbers that triggered it.
    pub reason: String,
    pub suggestion: String,
    /// Activities the suggestion is about, most at risk first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Hours to move the finish out (`decompress`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decompress_hours: Option<f64>,
    /// Hours to pull the finish in (`compress`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compress_hours: Option<f64>,
    /// The four metrics after the decompression, compression or outlier cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected: Option<RiskMetrics>,
}

/// The four metric values.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RiskMetrics {
    pub criticality: f64,
    pub fibonacci: f64,
    pub activity: f64,
    pub geometric_activity: f64,
}

impl RiskMetrics {
    fn get(&self, metric: RiskMetric) -> f64 {
        match metric {
            RiskMetric::Criticality => self.criticality,
            RiskMetric::Fibonacci => self.fibonacci,
            RiskMetric::Activity => self.activity,
            RiskMetric::GeometricActivity => self.geometric_activity,
        }
    }
}

/// `in_target` / `high_risk` / `over_decompressed` for `risk`.
#[must_use]
pub fn band_name(flag: RiskBandFlag) -> &'static str {
    match flag {
        RiskBandFlag::InTarget => "in_target",
        RiskBandFlag::HighRisk => "high_risk",
        RiskBandFlag::OverDecompressed => "over_decompressed",
    }
}

/// The counted activities: every real task with non-zero scheduled length
/// that is not a milestone, as `(id, float in whole minutes)`.
#[must_use]
pub fn counted_activities(graph: &PlanGraph, tasks: &[Task]) -> Vec<(String, u64)> {
    let milestones: HashSet<&str> = graph
        .deliverables
        .iter()
        .filter(|d| d.is_milestone())
        .map(|d| d.id.as_str())
        .collect();
    let real: HashSet<&str> = graph.deliverables.iter().map(|d| d.id.as_str()).collect();
    tasks
        .iter()
        .filter(|t| real.contains(t.id.as_str()))
        .filter(|t| t.effort_hours > 0.0 && !milestones.contains(t.id.as_str()))
        .map(|t| (t.id.clone(), to_minutes(t.float)))
        .collect()
}

/// Hours to whole minutes; negative or NaN is 0. Rounding to the minute keeps
/// `f32` noise from moving an activity between bands.
#[must_use]
pub fn to_minutes(hours: f32) -> u64 {
    (f64::from(hours) * 60.0).round().max(0.0) as u64
}

/// The four metrics for floats in minutes.
fn metrics_of(minutes: &[u64], bands: &BandThresholds) -> (RiskMetrics, BandCounts, u64) {
    let max = minutes.iter().copied().max().unwrap_or(0);
    let classes: Vec<CriticalityBand> = minutes
        .iter()
        .map(|&m| classify_band(m, max, bands))
        .collect();
    let mut counts = BandCounts {
        n: minutes.len(),
        ..BandCounts::default()
    };
    for c in &classes {
        match c {
            CriticalityBand::Critical => counts.critical += 1,
            CriticalityBand::High => counts.red += 1,
            CriticalityBand::Medium => counts.yellow += 1,
            CriticalityBand::Low => counts.green += 1,
        }
    }
    if minutes.is_empty() {
        let zero = RiskMetrics {
            criticality: 0.0,
            fibonacci: 0.0,
            activity: 0.0,
            geometric_activity: 0.0,
        };
        return (zero, counts, 0);
    }
    let hours: Vec<f64> = minutes.iter().map(|&m| m as f64 / 60.0).collect();
    let max_hours = max as f64 / 60.0;
    let value = |r: ActivityRiskResult| match r {
        ActivityRiskResult::Risk(v) => v,
        // Every counted activity is critical.
        ActivityRiskResult::AllCritical => 1.0,
    };
    // Rounded to 6 decimals: `ln`/`exp` come from the platform libm, whose
    // last bit can differ between targets, and reports must be identical.
    let m = RiskMetrics {
        criticality: round6(criticality_risk(&classes)),
        fibonacci: round6(fibonacci_risk(&classes)),
        activity: round6(value(activity_risk_f64(&hours, max_hours))),
        geometric_activity: round6(value(geometric_activity_risk(&hours, max_hours))),
    };
    (m, counts, max)
}

/// Unrounded criticality risk of the counted activities (0 when none).
#[must_use]
pub fn criticality_of(activities: &[(String, u64)], cfg: &RiskConfig) -> f64 {
    let max = activities.iter().map(|(_, m)| *m).max().unwrap_or(0);
    let classes: Vec<CriticalityBand> = activities
        .iter()
        .map(|(_, m)| classify_band(*m, max, &cfg.bands))
        .collect();
    if classes.is_empty() {
        0.0
    } else {
        criticality_risk(&classes)
    }
}

/// Build the `risk` object for the counted activities.
#[must_use]
pub fn risk_summary(activities: &[(String, u64)], cfg: &RiskConfig) -> RiskSummary {
    let minutes: Vec<u64> = activities.iter().map(|(_, m)| *m).collect();
    let (metrics, counts, max) = metrics_of(&minutes, &cfg.bands);
    let headline = metrics.get(cfg.headline);
    let risk_band = if counts.n == 0 {
        "not_applicable".to_string()
    } else {
        band_name(cfg.targets.flag(headline)).to_string()
    };
    let outliers = outliers(activities, cfg.outlier_sigma);
    let mut summary = RiskSummary {
        criticality: metrics.criticality,
        fibonacci: metrics.fibonacci,
        activity: metrics.activity,
        geometric_activity: metrics.geometric_activity,
        counts,
        max_float_hours: max as f64 / 60.0,
        headline: cfg.headline,
        risk_band,
        bands: cfg.request.bands,
        thresholds: cfg.request.thresholds,
        outliers,
        actions: Vec::new(),
    };
    if cfg.actions && counts.n > 0 {
        summary.actions = actions(activities, &metrics, &summary.outliers, cfg);
    }
    summary
}

/// Floats above `mean + sigma × stddev` (population stddev), largest first.
fn outliers(activities: &[(String, u64)], sigma: f64) -> Vec<FloatOutlier> {
    if activities.len() < 2 {
        return Vec::new();
    }
    let hours: Vec<f64> = activities.iter().map(|(_, m)| *m as f64 / 60.0).collect();
    let n = hours.len() as f64;
    let mean = hours.iter().sum::<f64>() / n;
    let sd = (hours.iter().map(|h| (h - mean).powi(2)).sum::<f64>() / n).sqrt();
    if sd <= 0.0 {
        return Vec::new();
    }
    let threshold = mean + sigma * sd;
    let mut out: Vec<FloatOutlier> = activities
        .iter()
        .zip(&hours)
        .filter(|(_, h)| **h > threshold)
        .map(|((id, _), h)| FloatOutlier {
            id: id.clone(),
            float_hours: *h,
            threshold_hours: round6(threshold),
        })
        .collect();
    out.sort_by(|a, b| {
        b.float_hours
            .total_cmp(&a.float_hours)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

// ── Actions ──────────────────────────────────────────────────────────────────

/// Largest decompression searched: 100 000 hours, in minutes.
const MAX_SHIFT_MINUTES: u64 = 100_000 * 60;

fn actions(
    activities: &[(String, u64)],
    current: &RiskMetrics,
    outliers: &[FloatOutlier],
    cfg: &RiskConfig,
) -> Vec<RiskAction> {
    let minutes: Vec<u64> = activities.iter().map(|(_, m)| *m).collect();
    let metric = cfg.headline;
    let value = current.get(metric);
    let t = &cfg.targets;
    let mut out = Vec::new();

    match t.flag(value) {
        RiskBandFlag::HighRisk => out.push(decompress(activities, &minutes, value, cfg)),
        RiskBandFlag::OverDecompressed => out.push(compress(&minutes, value, cfg)),
        RiskBandFlag::InTarget => {}
    }

    let gap = (current.activity - current.criticality).abs();
    if gap > cfg.divergence {
        out.push(RiskAction {
            kind: RiskActionKind::MetricsDiverge,
            reason: format!(
                "activity risk {} and criticality risk {} differ by {} (> {})",
                round4(current.activity),
                round4(current.criticality),
                round4(gap),
                cfg.divergence
            ),
            suggestion: format!(
                "Use Fibonacci risk ({}) as the tie-breaker. Criticality risk depends on the \
                 band cut-offs; check them against the plan's float distribution before \
                 acting on either reading.",
                round4(current.fibonacci)
            ),
            ids: Vec::new(),
            decompress_hours: None,
            compress_hours: None,
            projected: None,
        });
    }

    if !outliers.is_empty() {
        let cap = outliers[0].threshold_hours;
        // `cap` is rounded; it still lies below every outlier float.
        let capped: Vec<f64> = minutes
            .iter()
            .map(|&m| (m as f64 / 60.0).min(cap))
            .collect();
        let capped_max = capped.iter().copied().fold(0.0, f64::max);
        let capped_activity = match activity_risk_f64(&capped, capped_max) {
            ActivityRiskResult::Risk(v) => v,
            ActivityRiskResult::AllCritical => 1.0,
        };
        let names: Vec<String> = outliers
            .iter()
            .map(|o| format!("{} ({} h)", o.id, round2(o.float_hours)))
            .collect();
        out.push(RiskAction {
            kind: RiskActionKind::FloatOutlier,
            reason: format!(
                "float above {} h (mean + {} stddev): {}; activity risk {} with the outlier, \
                 {} with it capped at {} h; geometric activity risk {}",
                round2(cap),
                cfg.outlier_sigma,
                names.join(", "),
                round4(current.activity),
                round4(capped_activity),
                round2(cap),
                round4(current.geometric_activity)
            ),
            suggestion: "Activity risk is skewed by the outlier float: read geometric activity \
                         risk or the capped value instead. Check whether the outlier is a \
                         dangling activity that should be connected to the network."
                .to_string(),
            ids: outliers.iter().map(|o| o.id.clone()).collect(),
            decompress_hours: None,
            compress_hours: None,
            projected: None,
        });
    }
    out
}

/// Metrics after adding `shift` minutes of float to every activity (the
/// finish moves out by `shift`).
fn after_decompress(minutes: &[u64], shift: u64, bands: &BandThresholds) -> RiskMetrics {
    let shifted: Vec<u64> = minutes.iter().map(|&m| m + shift).collect();
    metrics_of(&shifted, bands).0
}

/// Metrics after removing `shift` minutes of float from every activity
/// (floats floor at zero; the finish moves in by `shift`).
fn after_compress(minutes: &[u64], shift: u64, bands: &BandThresholds) -> RiskMetrics {
    let shifted: Vec<u64> = minutes.iter().map(|&m| m.saturating_sub(shift)).collect();
    metrics_of(&shifted, bands).0
}

fn decompress(
    activities: &[(String, u64)],
    minutes: &[u64],
    value: f64,
    cfg: &RiskConfig,
) -> RiskAction {
    let metric = cfg.headline;
    let target = cfg.targets.target();
    let ok = |shift: u64| after_decompress(minutes, shift, &cfg.bands).get(metric) <= target;
    // Every metric is non-increasing in the shift: grow an upper bound, then
    // bisect for the smallest whole minute that reaches the target.
    let mut hi = 60;
    while hi < MAX_SHIFT_MINUTES && !ok(hi) {
        hi = (hi * 2).min(MAX_SHIFT_MINUTES);
    }
    let shift = if ok(hi) {
        let mut lo = 0;
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if ok(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        Some(hi)
    } else {
        None
    };

    // Red (near-critical) activities, least float first, then critical ones.
    let max = minutes.iter().copied().max().unwrap_or(0);
    let mut red: Vec<&(String, u64)> = activities
        .iter()
        .filter(|(_, m)| classify_band(*m, max, &cfg.bands) == CriticalityBand::High)
        .collect();
    red.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut critical: Vec<&String> = activities
        .iter()
        .filter(|(_, m)| *m == 0)
        .map(|(id, _)| id)
        .collect();
    critical.sort();
    let ids: Vec<String> = red
        .into_iter()
        .map(|(id, _)| id.clone())
        .chain(critical.into_iter().cloned())
        .collect();

    let (reason_tail, hours, projected) = match shift {
        Some(s) => {
            let p = after_decompress(minutes, s, &cfg.bands);
            (
                format!(
                    "; moving the finish out by {} h brings it to {}",
                    round2(s as f64 / 60.0),
                    round4(p.get(metric))
                ),
                Some(round2(s as f64 / 60.0)),
                Some(p),
            )
        }
        None => (
            format!(
                "; no decompression up to {} h reaches {target} with these bands",
                MAX_SHIFT_MINUTES / 60
            ),
            None,
            None,
        ),
    };
    RiskAction {
        kind: RiskActionKind::Decompress,
        reason: format!(
            "{} risk {} is above {} (target {target}){reason_tail}",
            metric.name(),
            round4(value),
            cfg.targets.high()
        ),
        suggestion: "The plan is fragile: decompress it by moving the committed finish out \
                     (add float, a project buffer, or relax the deadline) toward the target. \
                     Where the date cannot move, de-risk the listed critical and near-critical \
                     activities: add capacity, split them, or re-sequence so they gain float."
            .to_string(),
        ids,
        decompress_hours: hours,
        compress_hours: None,
        projected,
    }
}

fn compress(minutes: &[u64], value: f64, cfg: &RiskConfig) -> RiskAction {
    let metric = cfg.headline;
    let target = cfg.targets.target();
    let max = minutes.iter().copied().max().unwrap_or(0);
    let ok = |shift: u64| after_compress(minutes, shift, &cfg.bands).get(metric) >= target;
    // Non-decreasing in the shift, and every activity is critical at `max`.
    let shift = if ok(max) {
        let (mut lo, mut hi) = (0, max);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if ok(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        Some(if ok(lo) { lo } else { hi })
    } else {
        None
    };
    let (reason_tail, hours, projected) = match shift {
        Some(s) => {
            let p = after_compress(minutes, s, &cfg.bands);
            (
                format!(
                    "; pulling the finish in by {} h brings it to {}",
                    round2(s as f64 / 60.0),
                    round4(p.get(metric))
                ),
                Some(round2(s as f64 / 60.0)),
                Some(p),
            )
        }
        None => (
            format!("; no compression reaches {target} with these bands"),
            None,
            None,
        ),
    };
    RiskAction {
        kind: RiskActionKind::Compress,
        reason: format!(
            "{} risk {} is below {} (target {target}){reason_tail}",
            metric.name(),
            round4(value),
            cfg.targets.low()
        ),
        suggestion: "The plan is over-decompressed: the float is more than the risk needs. \
                     Consider an earlier committed finish, a smaller buffer, or fewer \
                     resources, and re-check the risk after the change."
            .to_string(),
        ids: Vec::new(),
        decompress_hours: None,
        compress_hours: hours,
        projected,
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acts(floats_hours: &[(&str, f64)]) -> Vec<(String, u64)> {
        floats_hours
            .iter()
            .map(|(id, h)| ((*id).to_string(), (h * 60.0).round() as u64))
            .collect()
    }

    fn cfg(json: serde_json::Value) -> RiskConfig {
        serde_json::from_value::<RiskRequest>(json)
            .unwrap()
            .validate()
            .unwrap()
    }

    #[test]
    fn default_config_matches_the_historical_band() {
        let a = acts(&[("a", 0.0), ("b", 0.0), ("c", 4.0), ("d", 12.0)]);
        let s = risk_summary(&a, &RiskConfig::default());
        // bands C, C, H (4/12 <= 1/3), L: (4 + 4 + 3 + 1) / 16
        assert!((s.criticality - 12.0 / 16.0).abs() < 1e-12);
        assert_eq!(s.risk_band, "in_target");
        assert_eq!(
            s.counts,
            BandCounts {
                critical: 2,
                red: 1,
                yellow: 0,
                green: 1,
                n: 4
            }
        );
        assert!(s.actions.is_empty());
    }

    #[test]
    fn empty_is_not_applicable() {
        let s = risk_summary(&[], &RiskConfig::default());
        assert_eq!(s.risk_band, "not_applicable");
        assert_eq!(s.counts.n, 0);
    }

    #[test]
    fn all_critical_reads_one_everywhere() {
        let a = acts(&[("a", 0.0), ("b", 0.0)]);
        let s = risk_summary(&a, &RiskConfig::default());
        assert_eq!(
            (s.criticality, s.fibonacci, s.activity, s.geometric_activity),
            (1.0, 1.0, 1.0, 1.0)
        );
        assert_eq!(s.risk_band, "high_risk");
    }

    #[test]
    fn decompress_reaches_the_target() {
        // C, C, C, H, L: (12 + 3 + 1) / 20 = 0.8
        let a = acts(&[("a", 0.0), ("b", 0.0), ("c", 0.0), ("d", 1.0), ("e", 10.0)]);
        let c = cfg(serde_json::json!({ "actions": true }));
        let s = risk_summary(&a, &c);
        assert_eq!(s.risk_band, "high_risk");
        let d = s
            .actions
            .iter()
            .find(|x| x.kind == RiskActionKind::Decompress)
            .unwrap();
        let hours = d.decompress_hours.unwrap();
        // Above 5 h every critical activity leaves the red third.
        assert!((hours - 5.02).abs() < 1e-9, "decompress {hours}");
        assert!(d.projected.unwrap().criticality <= 0.5);
        // One minute less does not reach the target.
        let minutes: Vec<u64> = a.iter().map(|x| x.1).collect();
        let less = (hours * 60.0).round() as u64 - 1;
        assert!(after_decompress(&minutes, less, &c.bands).criticality > 0.5);
        // Red first, then critical.
        assert_eq!(d.ids, vec!["d", "a", "b", "c"]);
    }

    #[test]
    fn compress_reaches_the_target() {
        // All green-ish: lots of float everywhere.
        let a = acts(&[("a", 30.0), ("b", 35.0), ("c", 40.0), ("d", 40.0)]);
        let c = cfg(serde_json::json!({
            "actions": true,
            "headline": "activity"
        }));
        let s = risk_summary(&a, &c);
        assert_eq!(s.risk_band, "over_decompressed", "activity {}", s.activity);
        let x = s
            .actions
            .iter()
            .find(|x| x.kind == RiskActionKind::Compress)
            .unwrap();
        assert!(x.compress_hours.unwrap() > 0.0);
        assert!(x.projected.unwrap().activity >= 0.5);
    }

    #[test]
    fn outlier_is_named_and_capped() {
        let mut v: Vec<(&str, f64)> = vec![
            ("a", 2.0),
            ("b", 2.0),
            ("c", 3.0),
            ("d", 2.0),
            ("e", 3.0),
            ("f", 2.0),
            ("g", 2.0),
        ];
        v.push(("z", 200.0));
        let a = acts(&v);
        let c = cfg(serde_json::json!({ "actions": true }));
        let s = risk_summary(&a, &c);
        assert_eq!(s.outliers.len(), 1);
        assert_eq!(s.outliers[0].id, "z");
        let x = s
            .actions
            .iter()
            .find(|x| x.kind == RiskActionKind::FloatOutlier)
            .unwrap();
        assert_eq!(x.ids, vec!["z"]);
    }

    #[test]
    fn divergence_recommends_fibonacci() {
        // Equal floats: every activity is green (criticality 0.25) and has the
        // max float (activity 0).
        let a = acts(&[("a", 10.0), ("b", 10.0), ("c", 10.0)]);
        let c = cfg(serde_json::json!({ "actions": true }));
        let s = risk_summary(&a, &c);
        assert!((s.activity - s.criticality).abs() > 0.2);
        assert!(
            s.actions
                .iter()
                .any(|x| x.kind == RiskActionKind::MetricsDiverge)
        );
    }

    #[test]
    fn absolute_bands_use_hours() {
        let a = acts(&[("a", 0.0), ("b", 4.0), ("c", 16.0), ("d", 80.0)]);
        let c = cfg(serde_json::json!({
            "bands": { "mode": "absolute", "red_max_hours": 8, "yellow_max_hours": 24 }
        }));
        let s = risk_summary(&a, &c);
        assert_eq!(
            s.counts,
            BandCounts {
                critical: 1,
                red: 1,
                yellow: 1,
                green: 1,
                n: 4
            }
        );
    }

    #[test]
    fn validation_rejects_bad_values() {
        for bad in [
            serde_json::json!({ "thresholds": { "low": 0.6, "target": 0.5 } }),
            serde_json::json!({ "thresholds": { "divergence": 0 } }),
            serde_json::json!({ "thresholds": { "outlier_sigma": -1 } }),
            serde_json::json!({ "bands": { "mode": "relative", "high_end": 0.8, "medium_end": 0.5 } }),
            serde_json::json!({ "bands": { "mode": "absolute", "red_max_hours": 0, "yellow_max_hours": 4 } }),
        ] {
            let req: RiskRequest = serde_json::from_value(bad.clone()).unwrap();
            let err = req.validate().unwrap_err().to_string();
            assert!(err.starts_with("INVALID_VALUE: risk."), "{bad}: {err}");
        }
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(serde_json::from_value::<RiskRequest>(serde_json::json!({ "nope": 1 })).is_err());
        assert!(
            serde_json::from_value::<RiskRequest>(
                serde_json::json!({ "bands": { "mode": "absolute", "red_max_hours": 1, "yellow_max_hours": 2, "x": 1 } })
            )
            .is_err()
        );
    }
}
