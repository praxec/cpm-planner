# Risk metrics and risk actions

`plan.simulate`, `plan.compare` and `plan.optimize` report the IDesign schedule-risk metrics.
`plan.simulate` and `plan.compare` put them in each scorecard's `risk` object. `plan.optimize`
reports them as `risk` when the request has a `risk` argument. They are computed from CPM total
float and are deterministic and offline.

## What is counted

N counts the activities with a non-zero scheduled duration. Milestones (`milestone: true`, or
`metadata.milestone: true`), zero-duration deliverables and the synthetic `__start__` /
`__finish__` tasks are left out. F<sub>i</sub> is an activity's total float in hours, rounded to
the minute, and M is the largest F<sub>i</sub>.

Each activity falls into one band:

| band | rule |
|------|------|
| critical | zero float |
| red | `0 < F <= red cut-off` |
| yellow | `F <= yellow cut-off` |
| green | above the yellow cut-off |

The band cut-offs come from `risk.bands` (see [Configuration](#configuration)). C, R, Y and G
count the activities in each band.

## The metrics

| field | formula | range |
|-------|---------|-------|
| `criticality` | (4C + 3R + 2Y + G) / 4N | 0.25 to 1.0 |
| `fibonacci` | (φ³C + φ²R + φY + G) / φ³N, with φ the golden ratio | about 0.236 to 1.0 |
| `activity` | 1 − ΣF<sub>i</sub> / (M·N) | 0 to 1.0 |
| `geometric_activity` | 1 − ((Π(F<sub>i</sub> + 1))<sup>1/N</sup> − 1) / M | 0 to 1.0 |

- **Criticality and Fibonacci** depend on the band cut-offs. Fibonacci weights the bands more
  steeply, so use it as a tie-breaker.
- **Activity** needs no calibration, but one very large float skews it.
- **Geometric activity** damps that skew. It is also sensitive to units: the `+ 1` offset is one
  hour.
- **When every counted activity is critical** (M = 0), every metric is 1.0.
- **When nothing is counted**, every metric is 0 and `risk_band` is `not_applicable`.
- **Reported metrics are rounded** to 6 decimals.

`risk` also reports:

- `counts`: `critical`, `red`, `yellow`, `green` and `n`.
- `max_float_hours`.
- The `bands`, `thresholds` and `headline` that were used.
- `risk_band`: the headline metric against the target band (`in_target`, `high_risk`,
  `over_decompressed` or `not_applicable`).
- `outliers`: each activity whose float is above mean + `outlier_sigma` × stddev (population
  stddev).

The scorecard keeps `criticality_risk`, which is `risk.criticality` before rounding. It also keeps
`risk_band`, the band of `criticality_risk` under the configured target band.

## Configuration

Every field of the `risk` argument is optional. The defaults reproduce the historical
`risk_band`. A value out of range is `INVALID_VALUE:`.

```json
{
  "risk": {
    "bands": { "mode": "absolute", "red_max_hours": 8, "yellow_max_hours": 24 },
    "thresholds": { "low": 0.4, "target": 0.5, "high": 0.75, "divergence": 0.2, "outlier_sigma": 2 },
    "headline": "criticality",
    "actions": true
  }
}
```

| field | default | rule |
|-------|---------|------|
| `bands` | `{mode: "relative", high_end: 1/3, medium_end: 2/3}` | `relative` uses ratios of M, with `0 < high_end < medium_end < 1`. `absolute` uses hours, with `0 < red_max_hours < yellow_max_hours`. |
| `thresholds.low` / `target` / `high` | 0.4 / 0.5 / 0.75 | `0 < low < target < high < 1` |
| `thresholds.divergence` | 0.2 | in (0, 1] |
| `thresholds.outlier_sigma` | 2 | finite, > 0 |
| `headline` | `criticality` | `criticality`, `fibonacci`, `activity` or `geometric_activity` |
| `actions` | `false` | when true, `risk.actions` lists the recommended actions |

## Risk actions

Actions are recommendations computed from the floats. They are never edits applied to the plan.
Each one carries `kind`, a `reason` with the numbers that triggered it, and a `suggestion`. It
may also carry `ids`, `decompress_hours` or `compress_hours`, and `projected` (the four metrics
after the change).

| kind | when | what it reports |
|------|------|-----------------|
| `decompress` | headline above `high` | The smallest whole-minute D that brings the headline to `target` or below, where D is float added to every activity (the committed finish moves out by D). Also the red activities to de-risk (least float first), then the critical ones. |
| `compress` | headline below `low` | The smallest D that, taken off every float (each float floors at 0), brings the headline up to `target`. |
| `metrics_diverge` | `\|activity − criticality\| > divergence` | Fibonacci risk, as the tie-breaker. |
| `float_outlier` | any outlier | The outlier ids, geometric activity risk, and activity risk with every float capped at the outlier threshold. |

The decompression search stops at 100 000 hours. When the target can't be reached with the
chosen bands, `decompress_hours` is absent and the reason says so. Criticality risk never falls
below 0.25, and Fibonacci risk never falls below about 0.236.
