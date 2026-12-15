//! iDesign risk engine for CPM Planner.
//!
//! Provides activity-risk and criticality-risk calculations following the
//! iDesign methodology, with const weights and a 0.4-0.75 band flag.
//!
//! # Float units
//! All `float` parameters here are **token-unit integers** (i.e. the integer
//! version of `Task::float` after rounding or as supplied by the caller).
//! Using integers eliminates floating-point comparison edge cases in the
//! `CriticalityBand` classifier.

// ── Criticality weights ──────────────────────────────────────────────────────

/// Weight for a Critical-band task.
pub const W_CRITICAL: u64 = 4;
/// Weight for a High-band task.
pub const W_HIGH: u64 = 3;
/// Weight for a Medium-band task.
pub const W_MEDIUM: u64 = 2;
/// Weight for a Low-band task.
pub const W_LOW: u64 = 1;

// ── CriticalityBand ──────────────────────────────────────────────────────────

/// Band that a task's float value falls into relative to the project maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CriticalityBand {
    /// Float == 0: on the critical path.
    Critical,
    /// Float in the lower third of the max range.
    High,
    /// Float in the middle third of the max range.
    Medium,
    /// Float in the upper third of the max range.
    Low,
}

// ── ValidatedThresholdSet ────────────────────────────────────────────────────

/// A strictly-ordered pair of thresholds (high_end < medium_end) used by
/// [`classify`].
///
/// The smart constructor panics at construction time if the invariant is
/// violated, so callers that hold a `ValidatedThresholdSet` are guaranteed
/// strict ordering.
#[derive(Debug, Clone, Copy)]
pub struct ValidatedThresholdSet {
    /// Upper bound (inclusive) of the **High** band (as a ratio in `[0,1)`).
    high_end: f64,
    /// Upper bound (inclusive) of the **Medium** band (as a ratio in `[0,1)`).
    medium_end: f64,
}

impl ValidatedThresholdSet {
    /// Create a new threshold set.
    ///
    /// # Panics
    /// Panics if `high_end >= medium_end` or either value is outside `(0, 1)`.
    #[must_use]
    pub fn new(high_end: f64, medium_end: f64) -> Self {
        assert!(
            high_end > 0.0 && high_end < 1.0,
            "high_end must be in (0, 1), got {high_end}"
        );
        assert!(
            medium_end > 0.0 && medium_end < 1.0,
            "medium_end must be in (0, 1), got {medium_end}"
        );
        assert!(
            high_end < medium_end,
            "high_end ({high_end}) must be strictly less than medium_end ({medium_end})"
        );
        Self {
            high_end,
            medium_end,
        }
    }

    /// The default 1/3-2/3 thresholds described in the iDesign methodology.
    #[must_use]
    pub fn default_thirds() -> Self {
        Self {
            high_end: 1.0 / 3.0,
            medium_end: 2.0 / 3.0,
        }
    }
}

// ── classify ─────────────────────────────────────────────────────────────────

/// Classify a task's float value into a [`CriticalityBand`].
///
/// - `float == 0`          => [`CriticalityBand::Critical`]
/// - `max_float == 0`      => every non-zero float would be impossible;
///   caller should guard, but we return `Critical` for safety.
/// - ratio `<= thresholds.high_end`   => [`CriticalityBand::High`]
/// - ratio `<= thresholds.medium_end` => [`CriticalityBand::Medium`]
/// - otherwise             => [`CriticalityBand::Low`]
#[must_use]
pub fn classify(float: u64, max_float: u64) -> CriticalityBand {
    let thresholds = ValidatedThresholdSet::default_thirds();
    classify_with(float, max_float, &thresholds)
}

/// Like [`classify`] but with an explicit threshold set.
#[must_use]
pub fn classify_with(
    float: u64,
    max_float: u64,
    thresholds: &ValidatedThresholdSet,
) -> CriticalityBand {
    if float == 0 || max_float == 0 {
        return CriticalityBand::Critical;
    }
    let ratio = float as f64 / max_float as f64;
    if ratio <= thresholds.high_end {
        CriticalityBand::High
    } else if ratio <= thresholds.medium_end {
        CriticalityBand::Medium
    } else {
        CriticalityBand::Low
    }
}

// ── ActivityRiskResult ───────────────────────────────────────────────────────

/// Result of [`activity_risk`].
#[derive(Debug, Clone, PartialEq)]
pub enum ActivityRiskResult {
    /// Computed risk score in `[0, 1]`.
    Risk(f64),
    /// Returned when `max_float == 0` (all tasks are on the critical path).
    /// No division is performed.
    AllCritical,
}

// ── activity_risk ─────────────────────────────────────────────────────────────

/// Compute the iDesign **activity risk** for a set of task float values.
///
/// Formula (when `max_float > 0`):
/// ```text
/// activity_risk = 1.0 - sum(floats) / (max_float * len(floats))
/// ```
///
/// Returns [`ActivityRiskResult::AllCritical`] when `max_float == 0` to
/// prevent division by zero.
///
/// # Edge cases
/// - Empty slice with `max_float > 0`: `sum == 0`, `len == 0` would
///   produce NaN (0/0). We treat an empty schedule as fully critical and
///   return `AllCritical` regardless of `max_float`.
#[must_use]
pub fn activity_risk(floats: &[u64], max_float: u64) -> ActivityRiskResult {
    if max_float == 0 || floats.is_empty() {
        return ActivityRiskResult::AllCritical;
    }
    let sum: u64 = floats.iter().sum();
    let denominator = max_float * floats.len() as u64;
    ActivityRiskResult::Risk(1.0 - (sum as f64) / (denominator as f64))
}

// ── criticality_risk ──────────────────────────────────────────────────────────

/// Compute the iDesign **criticality risk** from a set of [`CriticalityBand`]s.
///
/// Formula:
/// ```text
/// criticality_risk = sum(W_band_i) / (W_CRITICAL * len(bands))
/// ```
///
/// Returns `1.0` for an empty slice (maximally critical; no information to
/// suggest otherwise).
#[must_use]
pub fn criticality_risk(bands: &[CriticalityBand]) -> f64 {
    if bands.is_empty() {
        return 1.0;
    }
    let sum: u64 = bands
        .iter()
        .map(|b| match b {
            CriticalityBand::Critical => W_CRITICAL,
            CriticalityBand::High => W_HIGH,
            CriticalityBand::Medium => W_MEDIUM,
            CriticalityBand::Low => W_LOW,
        })
        .sum();
    let max_possible = W_CRITICAL * bands.len() as u64;
    sum as f64 / max_possible as f64
}

// ── RiskBandFlag ─────────────────────────────────────────────────────────────

/// Categorical flag for a risk score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskBandFlag {
    /// Score in `[0.4, 0.75]`: healthy range.
    InTarget,
    /// Score `> 0.75`: too many high-criticality tasks.
    HighRisk,
    /// Score `< 0.4`: schedule is over-decomposed / too much slack.
    OverDecompressed,
}

// ── band_flag ─────────────────────────────────────────────────────────────────

/// Map a risk score to a [`RiskBandFlag`].
///
/// | Range        | Flag               |
/// |--------------|--------------------|
/// | `< 0.4`      | `OverDecompressed` |
/// | `0.4 - 0.75` | `InTarget`         |
/// | `> 0.75`     | `HighRisk`         |
#[must_use]
pub fn band_flag(risk: f64) -> RiskBandFlag {
    if risk < 0.4 {
        RiskBandFlag::OverDecompressed
    } else if risk > 0.75 {
        RiskBandFlag::HighRisk
    } else {
        RiskBandFlag::InTarget
    }
}

// ── Fibonacci risk ───────────────────────────────────────────────────────────

/// The golden ratio φ = (1 + √5) / 2, the base of the Fibonacci risk weights.
pub const PHI: f64 = std::f64::consts::GOLDEN_RATIO;

/// Fibonacci-risk weight of `band`: φ³ Critical, φ² High (red), φ Medium
/// (yellow), 1 Low (green).
#[must_use]
pub fn fibonacci_weight(band: CriticalityBand) -> f64 {
    match band {
        CriticalityBand::Critical => PHI * PHI * PHI,
        CriticalityBand::High => PHI * PHI,
        CriticalityBand::Medium => PHI,
        CriticalityBand::Low => 1.0,
    }
}

/// Compute the IDesign **Fibonacci risk** from a set of [`CriticalityBand`]s.
///
/// Formula:
/// ```text
/// fibonacci_risk = (φ³C + φ²R + φY + G) / (φ³ N)
/// ```
/// Ranges from `1/φ³ ≈ 0.236` (all green) to `1.0` (all critical). Returns
/// `1.0` for an empty slice, as [`criticality_risk`] does.
#[must_use]
pub fn fibonacci_risk(bands: &[CriticalityBand]) -> f64 {
    if bands.is_empty() {
        return 1.0;
    }
    let sum: f64 = bands.iter().map(|b| fibonacci_weight(*b)).sum();
    sum / (fibonacci_weight(CriticalityBand::Critical) * bands.len() as f64)
}

// ── Geometric activity risk ──────────────────────────────────────────────────

/// Compute the IDesign **geometric activity risk** for float values in any
/// one unit (the `+ 1` offset is one of that unit).
///
/// Formula (when `max_float > 0`):
/// ```text
/// geometric_activity_risk = 1 - ((Π (F_i + 1))^(1/N) - 1) / M
/// ```
/// The product is taken as `exp(mean(ln(F_i + 1)))` so long plans cannot
/// overflow. The geometric mean damps one very large float, which the
/// arithmetic [`activity_risk`] lets dominate.
///
/// Returns [`ActivityRiskResult::AllCritical`] when `max_float <= 0` or the
/// slice is empty, matching [`activity_risk`]. Negative or NaN floats count
/// as zero; the result is clamped to `[0, 1]`.
#[must_use]
pub fn geometric_activity_risk(floats: &[f64], max_float: f64) -> ActivityRiskResult {
    if floats.is_empty() || max_float.is_nan() || max_float <= 0.0 {
        return ActivityRiskResult::AllCritical;
    }
    let mean_ln = floats
        .iter()
        .map(|&f| (sanitize(f) + 1.0).ln())
        .sum::<f64>()
        / floats.len() as f64;
    let geometric_mean = mean_ln.exp() - 1.0;
    ActivityRiskResult::Risk((1.0 - geometric_mean / max_float).clamp(0.0, 1.0))
}

/// [`activity_risk`] over `f64` floats in any one unit; negative or NaN
/// floats count as zero.
#[must_use]
pub fn activity_risk_f64(floats: &[f64], max_float: f64) -> ActivityRiskResult {
    if floats.is_empty() || max_float.is_nan() || max_float <= 0.0 {
        return ActivityRiskResult::AllCritical;
    }
    let sum: f64 = floats.iter().map(|&f| sanitize(f)).sum();
    ActivityRiskResult::Risk((1.0 - sum / (max_float * floats.len() as f64)).clamp(0.0, 1.0))
}

fn sanitize(f: f64) -> f64 {
    if f.is_nan() { 0.0 } else { f.max(0.0) }
}

// ── Configurable band thresholds ─────────────────────────────────────────────

impl ValidatedThresholdSet {
    /// Fallible [`ValidatedThresholdSet::new`]: the reason instead of a
    /// panic when the invariant does not hold.
    ///
    /// # Errors
    /// When either value is outside `(0, 1)` or `high_end >= medium_end`.
    pub fn try_new(high_end: f64, medium_end: f64) -> Result<Self, String> {
        if !(high_end > 0.0 && high_end < 1.0) {
            return Err(format!("high_end must be in (0, 1); got {high_end}"));
        }
        if !(medium_end > 0.0 && medium_end < 1.0) {
            return Err(format!("medium_end must be in (0, 1); got {medium_end}"));
        }
        if high_end >= medium_end {
            return Err(format!(
                "high_end ({high_end}) must be less than medium_end ({medium_end})"
            ));
        }
        Ok(Self {
            high_end,
            medium_end,
        })
    }

    /// Upper bound (inclusive) of the High band, as a ratio of max float.
    #[must_use]
    pub fn high_end(&self) -> f64 {
        self.high_end
    }

    /// Upper bound (inclusive) of the Medium band, as a ratio of max float.
    #[must_use]
    pub fn medium_end(&self) -> f64 {
        self.medium_end
    }
}

/// How non-zero float is binned into the High (red), Medium (yellow) and
/// Low (green) bands. Zero float is always [`CriticalityBand::Critical`].
#[derive(Debug, Clone, Copy)]
pub enum BandThresholds {
    /// Ratios of the plan's max float (the default is
    /// [`ValidatedThresholdSet::default_thirds`]).
    Relative(ValidatedThresholdSet),
    /// Absolute float cut-offs in hours: red when `0 < F <= red_max`,
    /// yellow when `F <= yellow_max`, green above.
    Absolute(AbsoluteThresholds),
}

impl Default for BandThresholds {
    fn default() -> Self {
        Self::Relative(ValidatedThresholdSet::default_thirds())
    }
}

/// Absolute red/yellow cut-offs in hours, with `0 < red_max < yellow_max`.
#[derive(Debug, Clone, Copy)]
pub struct AbsoluteThresholds {
    red_max_hours: f64,
    yellow_max_hours: f64,
}

impl AbsoluteThresholds {
    /// # Errors
    /// When either value is not finite and `> 0`, or `red_max >= yellow_max`.
    pub fn try_new(red_max_hours: f64, yellow_max_hours: f64) -> Result<Self, String> {
        if !(red_max_hours.is_finite() && red_max_hours > 0.0) {
            return Err(format!(
                "red_max_hours must be finite and > 0; got {red_max_hours}"
            ));
        }
        if !(yellow_max_hours.is_finite() && yellow_max_hours > 0.0) {
            return Err(format!(
                "yellow_max_hours must be finite and > 0; got {yellow_max_hours}"
            ));
        }
        if red_max_hours >= yellow_max_hours {
            return Err(format!(
                "red_max_hours ({red_max_hours}) must be less than yellow_max_hours \
                 ({yellow_max_hours})"
            ));
        }
        Ok(Self {
            red_max_hours,
            yellow_max_hours,
        })
    }

    /// Red cut-off, hours.
    #[must_use]
    pub fn red_max_hours(&self) -> f64 {
        self.red_max_hours
    }

    /// Yellow cut-off, hours.
    #[must_use]
    pub fn yellow_max_hours(&self) -> f64 {
        self.yellow_max_hours
    }
}

/// Classify float in **minutes** against `thresholds`; `max_minutes` is the
/// plan's max float (used by relative thresholds only).
#[must_use]
pub fn classify_band(
    minutes: u64,
    max_minutes: u64,
    thresholds: &BandThresholds,
) -> CriticalityBand {
    match thresholds {
        BandThresholds::Relative(t) => classify_with(minutes, max_minutes, t),
        BandThresholds::Absolute(a) => {
            if minutes == 0 {
                return CriticalityBand::Critical;
            }
            let hours = minutes as f64 / 60.0;
            if hours <= a.red_max_hours {
                CriticalityBand::High
            } else if hours <= a.yellow_max_hours {
                CriticalityBand::Medium
            } else {
                CriticalityBand::Low
            }
        }
    }
}

// ── Configurable target band ─────────────────────────────────────────────────

/// The risk target band: `low <= risk <= high` is in target, with `target`
/// the value decompression aims for. Invariant `0 < low < target < high < 1`.
#[derive(Debug, Clone, Copy)]
pub struct RiskTargets {
    low: f64,
    target: f64,
    high: f64,
}

impl Default for RiskTargets {
    /// The IDesign 0.4 / 0.5 / 0.75 band.
    fn default() -> Self {
        Self {
            low: 0.4,
            target: 0.5,
            high: 0.75,
        }
    }
}

impl RiskTargets {
    /// # Errors
    /// Unless `0 < low < target < high < 1`.
    pub fn try_new(low: f64, target: f64, high: f64) -> Result<Self, String> {
        let ordered = low > 0.0 && low < target && target < high && high < 1.0;
        if !ordered {
            return Err(format!(
                "thresholds must satisfy 0 < low < target < high < 1; got low {low}, \
                 target {target}, high {high}"
            ));
        }
        Ok(Self { low, target, high })
    }

    /// Lower edge of the target band.
    #[must_use]
    pub fn low(&self) -> f64 {
        self.low
    }

    /// The value decompression or compression aims for.
    #[must_use]
    pub fn target(&self) -> f64 {
        self.target
    }

    /// Upper edge of the target band.
    #[must_use]
    pub fn high(&self) -> f64 {
        self.high
    }

    /// Flag `risk` against this band (both edges are in target).
    #[must_use]
    pub fn flag(&self, risk: f64) -> RiskBandFlag {
        if risk < self.low {
            RiskBandFlag::OverDecompressed
        } else if risk > self.high {
            RiskBandFlag::HighRisk
        } else {
            RiskBandFlag::InTarget
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Weight constants ──────────────────────────────────────────────────────

    #[test]
    fn test_weights_are_exactly_4_3_2_1() {
        assert_eq!(W_CRITICAL, 4, "W_CRITICAL must be exactly 4");
        assert_eq!(W_HIGH, 3, "W_HIGH must be exactly 3");
        assert_eq!(W_MEDIUM, 2, "W_MEDIUM must be exactly 2");
        assert_eq!(W_LOW, 1, "W_LOW must be exactly 1");
    }

    // ── classify ──────────────────────────────────────────────────────────────

    #[test]
    fn test_classify_zero_float_is_critical() {
        assert_eq!(classify(0, 12), CriticalityBand::Critical);
    }

    #[test]
    fn test_classify_high_band() {
        // 3 / 12 = 0.25 <= 1/3
        assert_eq!(classify(3, 12), CriticalityBand::High);
        // 4 / 12 = 0.333... <= 1/3 (boundary inclusive)
        assert_eq!(classify(4, 12), CriticalityBand::High);
    }

    #[test]
    fn test_classify_medium_band() {
        // 5 / 12 = 0.4166 -- just above 1/3
        assert_eq!(classify(5, 12), CriticalityBand::Medium);
        // 8 / 12 = 0.6666... <= 2/3 (boundary inclusive)
        assert_eq!(classify(8, 12), CriticalityBand::Medium);
    }

    #[test]
    fn test_classify_low_band() {
        // 9 / 12 = 0.75 > 2/3
        assert_eq!(classify(9, 12), CriticalityBand::Low);
        // 12 / 12 = 1.0
        assert_eq!(classify(12, 12), CriticalityBand::Low);
    }

    #[test]
    fn test_classify_max_float_zero_returns_critical() {
        assert_eq!(classify(5, 0), CriticalityBand::Critical);
    }

    // ── ValidatedThresholdSet ─────────────────────────────────────────────────

    #[test]
    #[should_panic]
    fn test_threshold_inverted_panics() {
        let _ = ValidatedThresholdSet::new(0.7, 0.3);
    }

    #[test]
    #[should_panic]
    fn test_threshold_equal_panics() {
        let _ = ValidatedThresholdSet::new(0.5, 0.5);
    }

    // ── activity_risk ─────────────────────────────────────────────────────────

    #[test]
    fn test_activity_risk_all_critical_when_max_float_zero() {
        let floats = [0u64, 0, 0];
        assert_eq!(activity_risk(&floats, 0), ActivityRiskResult::AllCritical);
    }

    #[test]
    fn test_activity_risk_all_zero_floats_with_positive_max() {
        // sum = 0, denom = 12 * 3 = 36  => risk = 1 - 0/36 = 1.0
        let floats = [0u64, 0, 0];
        assert_eq!(activity_risk(&floats, 12), ActivityRiskResult::Risk(1.0));
    }

    #[test]
    fn test_activity_risk_known_distribution() {
        // floats: [0, 4, 8], max_float = 12
        // sum = 12, denom = 12 * 3 = 36
        // risk = 1 - 12/36 = 1 - 0.333... = 0.666...
        let floats = [0u64, 4, 8];
        let max_float = 12u64;
        let expected = 1.0 - 12.0_f64 / 36.0_f64;
        match activity_risk(&floats, max_float) {
            ActivityRiskResult::Risk(r) => {
                assert!((r - expected).abs() < 1e-10, "expected {expected}, got {r}");
            }
            ActivityRiskResult::AllCritical => panic!("expected Risk, got AllCritical"),
        }
    }

    #[test]
    fn test_activity_risk_empty_returns_all_critical() {
        assert_eq!(activity_risk(&[], 10), ActivityRiskResult::AllCritical);
    }

    // ── criticality_risk ──────────────────────────────────────────────────────

    #[test]
    fn test_criticality_risk_all_critical_is_one() {
        // All tasks on critical path => all bands == Critical
        // sum = 4*3 = 12, max = 4*3 = 12  => 1.0
        let bands = [
            CriticalityBand::Critical,
            CriticalityBand::Critical,
            CriticalityBand::Critical,
        ];
        let r = criticality_risk(&bands);
        assert!(
            (r - 1.0).abs() < 1e-10,
            "all-critical criticality_risk must be 1.0, got {r}"
        );
    }

    #[test]
    fn test_criticality_risk_empty_is_one() {
        let r = criticality_risk(&[]);
        assert!(
            (r - 1.0).abs() < 1e-10,
            "empty criticality_risk must be 1.0, got {r}"
        );
    }

    #[test]
    fn test_criticality_risk_known_distribution() {
        // bands: [Critical(4), High(3), Medium(2), Low(1)]
        // sum = 10, max = 4*4 = 16  => 10/16 = 0.625
        let bands = [
            CriticalityBand::Critical,
            CriticalityBand::High,
            CriticalityBand::Medium,
            CriticalityBand::Low,
        ];
        let expected = 10.0_f64 / 16.0_f64;
        let r = criticality_risk(&bands);
        assert!((r - expected).abs() < 1e-10, "expected {expected}, got {r}");
    }

    #[test]
    fn test_criticality_risk_all_low_is_one_quarter() {
        // sum = 1*4 = 4, max = 4*4 = 16  => 4/16 = 0.25
        let bands = [CriticalityBand::Low; 4];
        let r = criticality_risk(&bands);
        assert!(
            (r - 0.25).abs() < 1e-10,
            "all-low criticality_risk must be 0.25, got {r}"
        );
    }

    // ── band_flag ─────────────────────────────────────────────────────────────

    #[test]
    fn test_band_flag_below_0_4_is_over_decompressed() {
        assert_eq!(band_flag(0.0), RiskBandFlag::OverDecompressed);
        assert_eq!(band_flag(0.39), RiskBandFlag::OverDecompressed);
        // 0.4 is boundary -- should be InTarget
        assert_eq!(band_flag(0.4), RiskBandFlag::InTarget);
    }

    #[test]
    fn test_band_flag_in_target_range() {
        assert_eq!(band_flag(0.4), RiskBandFlag::InTarget);
        assert_eq!(band_flag(0.57), RiskBandFlag::InTarget);
        assert_eq!(band_flag(0.75), RiskBandFlag::InTarget);
    }

    #[test]
    fn test_band_flag_above_0_75_is_high_risk() {
        assert_eq!(band_flag(0.751), RiskBandFlag::HighRisk);
        assert_eq!(band_flag(1.0), RiskBandFlag::HighRisk);
        // 0.75 is boundary -- should be InTarget
        assert_eq!(band_flag(0.75), RiskBandFlag::InTarget);
    }

    // ── Integration: all-critical schedule ───────────────────────────────────

    #[test]
    fn test_all_critical_schedule_end_to_end() {
        // All floats == 0, max_float == 0 (pure critical path)
        let floats = [0u64, 0, 0, 0];
        let max_float = 0u64;

        // activity_risk guard
        assert_eq!(
            activity_risk(&floats, max_float),
            ActivityRiskResult::AllCritical
        );

        // classify all zeros
        for &f in &floats {
            assert_eq!(classify(f, max_float), CriticalityBand::Critical);
        }

        // criticality_risk of all-critical bands
        let bands: Vec<_> = floats.iter().map(|&f| classify(f, max_float)).collect();
        let cr = criticality_risk(&bands);
        assert!(
            (cr - 1.0).abs() < 1e-10,
            "all-critical criticality_risk must be 1.0, got {cr}"
        );
    }

    // ── fibonacci_risk ────────────────────────────────────────────────────────

    #[test]
    fn test_phi_is_the_golden_ratio() {
        assert!((PHI - (1.0 + 5.0_f64.sqrt()) / 2.0).abs() < 1e-15);
    }

    #[test]
    fn test_fibonacci_risk_bounds() {
        assert!((fibonacci_risk(&[CriticalityBand::Critical; 3]) - 1.0).abs() < 1e-12);
        let all_green = fibonacci_risk(&[CriticalityBand::Low; 3]);
        assert!((all_green - 1.0 / (PHI * PHI * PHI)).abs() < 1e-12);
        assert!((all_green - 0.236).abs() < 1e-3);
        assert!((fibonacci_risk(&[]) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn test_fibonacci_risk_known_distribution() {
        // One of each: (φ³ + φ² + φ + 1) / (4 φ³)
        let bands = [
            CriticalityBand::Critical,
            CriticalityBand::High,
            CriticalityBand::Medium,
            CriticalityBand::Low,
        ];
        let phi3 = PHI * PHI * PHI;
        let expected = (phi3 + PHI * PHI + PHI + 1.0) / (4.0 * phi3);
        assert!((fibonacci_risk(&bands) - expected).abs() < 1e-12);
    }

    // ── geometric_activity_risk ───────────────────────────────────────────────

    #[test]
    fn test_geometric_activity_risk_guards() {
        assert_eq!(
            geometric_activity_risk(&[], 10.0),
            ActivityRiskResult::AllCritical
        );
        assert_eq!(
            geometric_activity_risk(&[0.0, 0.0], 0.0),
            ActivityRiskResult::AllCritical
        );
    }

    #[test]
    fn test_geometric_activity_risk_all_zero_float_is_one() {
        assert_eq!(
            geometric_activity_risk(&[0.0, 0.0, 0.0], 8.0),
            ActivityRiskResult::Risk(1.0)
        );
    }

    #[test]
    fn test_geometric_activity_risk_known_value() {
        // floats [0, 3, 15], M = 15: ((1 * 4 * 16)^(1/3) - 1) / 15 = 3 / 15
        let ActivityRiskResult::Risk(r) = geometric_activity_risk(&[0.0, 3.0, 15.0], 15.0) else {
            panic!("expected Risk");
        };
        assert!((r - (1.0 - 3.0 / 15.0)).abs() < 1e-12, "got {r}");
    }

    #[test]
    fn test_geometric_damps_an_outlier_that_activity_risk_does_not() {
        // Nine activities with 2 h float and one with 200 h.
        let mut floats = vec![2.0; 9];
        floats.push(200.0);
        let ActivityRiskResult::Risk(arith) = activity_risk_f64(&floats, 200.0) else {
            panic!("expected Risk");
        };
        let ActivityRiskResult::Risk(geo) = geometric_activity_risk(&floats, 200.0) else {
            panic!("expected Risk");
        };
        // The outlier makes M huge, so both read high; the arithmetic mean is
        // pulled up by the outlier, the geometric mean much less.
        assert!(arith > 0.85, "activity risk {arith}");
        assert!(
            geo > arith,
            "geometric {geo} should exceed arithmetic {arith}"
        );
    }

    #[test]
    fn test_activity_risk_f64_matches_integer_version() {
        let ActivityRiskResult::Risk(a) = activity_risk_f64(&[0.0, 4.0, 8.0], 12.0) else {
            panic!("expected Risk");
        };
        let ActivityRiskResult::Risk(b) = activity_risk(&[0, 4, 8], 12) else {
            panic!("expected Risk");
        };
        assert!((a - b).abs() < 1e-12);
    }

    // ── BandThresholds / RiskTargets ──────────────────────────────────────────

    #[test]
    fn test_try_new_rejects_what_new_panics_on() {
        assert!(ValidatedThresholdSet::try_new(0.7, 0.3).is_err());
        assert!(ValidatedThresholdSet::try_new(0.5, 0.5).is_err());
        assert!(ValidatedThresholdSet::try_new(0.0, 0.5).is_err());
        assert!(ValidatedThresholdSet::try_new(0.2, 0.6).is_ok());
    }

    #[test]
    fn test_absolute_thresholds_classify_by_hours() {
        let t = BandThresholds::Absolute(AbsoluteThresholds::try_new(8.0, 24.0).unwrap());
        assert_eq!(classify_band(0, 10_000, &t), CriticalityBand::Critical);
        assert_eq!(classify_band(8 * 60, 10_000, &t), CriticalityBand::High);
        assert_eq!(
            classify_band(8 * 60 + 1, 10_000, &t),
            CriticalityBand::Medium
        );
        assert_eq!(classify_band(24 * 60, 10_000, &t), CriticalityBand::Medium);
        assert_eq!(classify_band(24 * 60 + 1, 10_000, &t), CriticalityBand::Low);
        // Relative max float plays no part.
        assert_eq!(classify_band(30 * 60, 0, &t), CriticalityBand::Low);
    }

    #[test]
    fn test_absolute_thresholds_validation() {
        assert!(AbsoluteThresholds::try_new(0.0, 4.0).is_err());
        assert!(AbsoluteThresholds::try_new(4.0, 4.0).is_err());
        assert!(AbsoluteThresholds::try_new(f64::NAN, 4.0).is_err());
    }

    #[test]
    fn test_default_band_thresholds_match_classify() {
        let t = BandThresholds::default();
        for f in 0..=12 {
            assert_eq!(classify_band(f, 12, &t), classify(f, 12));
        }
    }

    #[test]
    fn test_risk_targets_default_matches_band_flag() {
        let t = RiskTargets::default();
        for r in [0.0, 0.39, 0.4, 0.57, 0.75, 0.751, 1.0] {
            assert_eq!(t.flag(r), band_flag(r));
        }
    }

    #[test]
    fn test_risk_targets_validation() {
        assert!(RiskTargets::try_new(0.4, 0.5, 0.75).is_ok());
        assert!(RiskTargets::try_new(0.5, 0.5, 0.75).is_err());
        assert!(RiskTargets::try_new(0.0, 0.5, 0.75).is_err());
        assert!(RiskTargets::try_new(0.4, 0.8, 0.75).is_err());
        assert!(RiskTargets::try_new(0.4, 0.5, 1.0).is_err());
    }
}
