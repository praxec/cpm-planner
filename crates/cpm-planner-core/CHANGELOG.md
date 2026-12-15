# Changelog

All notable changes to `cpm-planner-core` are documented in the
[cpm-planner changelog](https://github.com/praxec/cpm-planner/blob/main/CHANGELOG.md):
both crates are released together and always share one version.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.10.0] - 2026-12-15

### Added

- `risk`: Fibonacci risk (`fibonacci_risk`, `fibonacci_weight`, `PHI`), geometric activity risk
  (`geometric_activity_risk`) and float-valued activity risk (`activity_risk_f64`); band cut-offs as
  relative or absolute hours (`BandThresholds`, `AbsoluteThresholds`, `classify_band`), fallible
  `ValidatedThresholdSet::try_new`, and configurable low/target/high bands (`RiskTargets`) (#171).

## [0.9.0] - 2026-12-14

### Added

- Precedence relationships `fs`, `ss`, `ff` and `sf` with leads and lags in the forward and backward
  passes, the levelled schedule and Monte Carlo (#160).
- Free, independent and interfering float alongside total float (#161).
- Calendar pauses inside a placed task count as calendar wait in the levelled schedule (#152).
- `time`: `UtcDateTime`, a jiff-backed instant that reads and writes the same RFC 3339 text as before (#168).

### Changed

- **Breaking:** time values use `UtcDateTime` and `jiff::SignedDuration` instead of chrono (#168).

## [0.8.0] - 2026-11-13

### Added

- First release. The pure scheduling kernel of cpm-planner, split out of the `cpm-planner` crate
  with no SQLite, tokio, rmcp, rig or other I/O dependency: the plan graph model and
  `PlannerError` (`plan`), `validate` (`validate_graph`), `algorithm`, `task`, `schedule`
  (`compute_cpm`), `estimator`, `calendar`, `resource_schedule`, `monte_carlo`, `drag`, `risk`,
  `network_health` and `earned_value`. Earlier history of these modules is in the cpm-planner
  changelog under 0.7.1 and before, when they were part of `cpm-planner`.

[0.9.0]: https://github.com/praxec/cpm-planner/releases/tag/v0.9.0
[0.8.0]: https://github.com/praxec/cpm-planner/releases/tag/v0.8.0
