# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.10.0] - 2026-12-15

### Added

- The IDesign risk metrics on every scorecard (`plan.simulate`, `plan.compare`), and on
  `plan.optimize` when its request has `risk`. A new `risk` object carries criticality, Fibonacci,
  activity and geometric activity risk, the critical/red/yellow/green counts, the max float, and
  float outliers. A new `risk` argument on all three tools configures them:
  - relative or absolute-hour band cut-offs;
  - the low / target / high band, the divergence trigger and the outlier sigma;
  - the headline metric;
  - opt-in recommended `actions`. These are `decompress`, with the hours to move the finish out to
    reach the target and the activities to de-risk; `compress`; `metrics_diverge`, which reports
    Fibonacci risk as the tie-breaker; and `float_outlier`.

  See [docs/risk.md](docs/risk.md) (#171).
- `close-released-issues` workflow: when a `dev` -> `main` release pull request merges, it closes
  every open issue that the release's `dev` pull requests close (`Closes`/`Fixes`/`Resolves #N`),
  with a comment naming them. GitHub ignores closing keywords in pull requests that target `dev`.
  Rerun or dry-run it for one release with `workflow_dispatch` (#172).

### Changed

- The risk metrics leave out milestones and zero-duration deliverables. `criticality_risk` can
  therefore change for plans that have them. `risk_band` is `not_applicable` when no activity is
  counted, not only when the plan has no deliverables (#171).

### Breaking (library API)

- Library: `metrics::Scorecard` gains a public `risk: RiskSummary` field; `SimulateRequest`,
  `CompareRequest` and `OptimizeRequest` gain `risk: Option<RiskRequest>`; `OptimizeReport` gains
  `risk: Option<RiskSummary>`. Struct literals over these types need the new field (#171). The JSON
  wire format only adds fields.

## [0.9.0] - 2026-12-14

### Added

- Precedence relationships on edges (`type`: `fs` | `ss` | `ff` | `sf`) with lags and leads
  (negative `lag_hours`) in CPM, levelling (with calendars), Monte Carlo, earned value and
  readiness: an `ss` dependent is Ready once its prerequisite starts, and completing a deliverable
  with an unfinished `ff` (or unstarted `sf`) prerequisite is `PREREQUISITES_INCOMPLETE`. See
  [docs/precedence.md](docs/precedence.md) (#160).
- `free_float`, `independent_float` and `interfering_float` on `plan.status` and `plan.simulate`
  rows, levelled `free_float` on `plan.schedule` rows, and `near_critical` on `plan.status` and
  `plan.schedule` (threshold `near_critical_hours`, default 10% of the makespan) (#161).
- `plan.crash`: least-cost crashing across executor pools. Deliverables declare `metadata.modes`;
  the tool returns the time-cost curve, rejected steps and `plan.fork` edits (#162).
- `plan.optimize` proposal kinds `relationship_type` (fs to ss plus lag from
  `metadata.available_at`), `fan_in_union` (from `FAN_IN_CARAVAN`) and `pool_route` (a cheaper
  pool within free float); `false_dependency` and `parallel_cohort` also take
  `EDGE_ARTIFACT_UNRESOLVED`, `COPIED_PRODUCER_ARTIFACT` and `BRANCH_BASE_EDGE` (#155, #160, #161,
  #163).
- Plan-of-plans: a deliverable with `metadata.child_plan: "<line>"` stands for another plan line.
  Its status is derived (complete when the line's selected variant is), it is never leased,
  `plan.mark_status`/`plan.accept` on it are `CHILD_PLAN_DERIVED`, and `plan.lint`,
  `plan.schedule` and `plan.simulate` read the child's remaining files and three-point makespan
  through. `PARENT_EDGE_NOT_CONTRACT` flags boundary edges that are not interface-to-contract or
  gate/integration fan-ins; child links that loop across lines are `CYCLE`. See
  [docs/plan-of-plans.md](docs/plan-of-plans.md) (#154).
- `plan.lint {project: true}` / `{lines: [...]}` lints every line's selected variant together:
  `CROSS_LINE_FILE_OVERLAP` (an error when a claim is exclusive), `CROSS_LINE_DUPLICATE`,
  `CROSS_LINE_PLACEHOLDER` and `CROSS_LINE_STATUS_CONTRADICTION` (#154).
- `plan.refresh_evidence` records re-verified evidence for, or invalidates the evidence of, a
  Complete deliverable: append-only, safe to retry, guarded by `expected_latest`
  (`EVIDENCE_CONFLICT`). It reports the gates to re-run, and an invalidated candidate blocks its
  gates until a refresh (#143).
- `plan.accept` reports `changed`, `evidence_recorded`, the newest evidence identity before and
  after, and a `next_action`; accepting a Complete deliverable still stores nothing and says so
  (#143).
- `CPM_REVIEW_PROVIDER=typesafe` configuration for Jev on TypeSafe's own API
  (`TYPESAFE_JEV_API_KEY`, `TYPESAFE_API_KEY` or `CPM_TYPESAFE_KEY_FILE`; base
  `https://api.typesafe.ai/`, override `CPM_TYPESAFE_ENDPOINT`), never falling back to OpenRouter.
  Selecting the provider is not wired in yet (#149).
- Lint rules for the December modelling issues, described with every other code in
  [docs/lint.md](docs/lint.md): artifact references (`EDGE_ARTIFACT_UNRESOLVED`,
  `COPIED_PRODUCER_ARTIFACT`, `BRANCH_BASE_EDGE`, `ID_ALLOCATION_EDGE`, `EDGE_NO_ARTIFACT_REF` under
  strict, with an `edge_ref_coverage` summary) (#155); rooted, bounded claims (`WORK_WITHOUT_FILES`,
  `OWNED_FILE_UNROOTED`, `OWNED_FILE_TEMPLATE`, `OVERBROAD_CLAIM`) (#156); shared files
  (`FILE_HANDOVER_EDGE`, `MIXED_CLAIM_MODES`) (#157); manual items (`MERGE_MODELLED_AS_MANUAL`,
  `MANUAL_OWNED_BY_EXECUTOR`, `DUPLICATE_DECISION`) (#158); fan-in and seams (`FAN_IN_CARAVAN`, also
  reported by `plan.schedule` as `findings`, `CONTRACT_SEAM_UNPAIRED`, `CONTRACT_SEAM_UNCHECKED`,
  `SEAM_SIDES_ORDERED`) (#163); `SF_EDGE` (#160); and `CONTRACT_UNREVIEWED` (#164).
- `plan.lint` takes `strict` (also `CPM_STRICT_LINT=1`; `CPM_STRICT_EDGES=1` for edge references
  alone) and lints against the project root. Fix-cycle deliverables (`metadata.fix_cycle_of`) are
  exempt from `WAVE_TOO_SMALL` and `WORK_WAITS_ON_GATE` (#145).
- Contract blast radius in `plan.lint` and `plan.status` (`contracts`: each contract's reopened
  deliverables, dead seams and one-sided seams) (#164).

### Changed

- `LOCK_NOT_HELD` names the lease state (`no_lease`, `held_by_other`, `expired`) and the next call
  (#143).
- `EVIDENCE_REQUIRED` names the required identity fields and gives an example record,
  `EVIDENCE_STALE` compares the values, and `plan.explain` shows a gate's `required_scope` and
  `required_identity_fields`; [docs/evidence.md](docs/evidence.md) has a "Closing a gate" example
  (#144).
- Skills: design modules by volatility (not variability) with a protected core and
  anti-corruption-layer edges, the front end as a first-order module driven by UX design, and
  contract review as a deliverable; `examples/contracts-first-batch.json` shows that shape (#164).
- Skills: modeling poka-yoke for plan authors. `deliverable-cpm` names the **contracts-first batch**
  as the default template (both tiers, model routing by levelled float) with a lint-clean
  `examples/contracts-first-batch.json`, and adds "Vet before you lint", "Modules and child plans"
  and "Fan-out and fan-in" (contract split, seam checks, caravan-free fan-in). The graph must be a
  DAG (iteration unrolled as `fix-wave-N` → `integration-wave-N+1`); every `consumes` names an
  artifact the producer makes; work claims rooted, bounded files; shared files are append or region
  claims, never edges; capacity limits stay in `plan.schedule`; merges a standing approval covers
  are gates; optimize finds only defects the author already labelled. `cpm-plan`, `cpm-improve`
  and `cpm-revise` carry the short form (#151, #154, #155, #156, #157, #158).
- Skills: book-derived CPM rules. Prefer start-to-start or finish-to-finish plus a lag over
  finish-to-start when that is the true relationship (#160); route work to slower or cheaper pools
  by levelled **free** float minus queue delay and protect near-critical paths (#161); choose pools
  for a target date by least-cost crashing (#162); and review the logic with the implementer before
  `plan.sync`, justifying every edge by the artifact it consumes.

### Fixed

- `plan.optimize` and `plan.review` never generate a candidate that would make the deliverable
  graph cyclic; merges are restricted to pairs with no other path between them, and review reports
  a dropped proposal as `proposal_dropped: "cycle"` (#151).
- Path-taking tools accept an absolute path that resolves inside the project root; outside it,
  `INVALID_PATH` names the root and points to passing the plan inline with `graph` (#153).
- A calendar pause inside a placed task counts in `calendar_wait_hours`, and its driving-chain link
  reports `waited_on: "calendar"` (#152).
- The npm launcher extracts the Windows `.zip` with .NET `ZipFile.ExtractToDirectory` instead of
  `Expand-Archive`, which fails on current Windows PowerShell with "Cannot find an overload for
  ExtractToDirectory".

### Security

- The OpenRouter key is only sent to openrouter.ai: a `CPM_JEV_ENDPOINT` on another host is
  refused (#149).
- chrono (unmaintained, RUSTSEC-2026-0543) is replaced by jiff. Times keep their exact text in
  stores, plan responses and messages; the public time type is now `cpm_planner::time::UtcDateTime`
  and durations are `jiff::SignedDuration` (#168).

### Breaking (library API)

- Library: the public time type is `cpm_planner::time::UtcDateTime` (was `chrono::DateTime<Utc>`) and
  durations are `jiff::SignedDuration`; chrono is no longer a dependency (#168). Stored and wire text is
  unchanged.
- Library: `Prerequisite` gains a relationship `type` (`fs` | `ss` | `ff` | `sf`) and lead/lag; float
  results gain `free_float`, `independent_float` and `interfering_float`; the planner tool surface adds
  `plan.crash` and `plan.refresh_evidence` (thirty tools). Exhaustive matches and struct literals over
  these types need updating (#160, #161, #162, #143).

## [0.8.0] - 2026-11-13

### Added

- New crate `cpm-planner-core` (`crates/cpm-planner-core`): the pure scheduling kernel, with no
  SQLite, tokio, rmcp, rig or other I/O dependency, so a program that links its own SQLite (for
  example through sqlx, whose `libsqlite3-sys` pin conflicts with `rusqlite` 0.42) can use it. It
  holds the modules `algorithm`, `calendar`, `drag`, `earned_value`, `estimator`, `monte_carlo`,
  `network_health`, `resource_schedule`, `risk`, `schedule`, `task`, the new `validate`
  (`validate_graph`, moved out of `planner`) and the graph model of `plan` (`PlanGraph`,
  `Deliverable`, prerequisites, owned files, `DeliverableStatus`, ids, limits, `PlannerError`).
  `scripts/check-core-deps.sh` keeps its dependency graph free of those crates in CI.

### Changed

- The repository is a Cargo workspace of `cpm-planner-core` and `cpm-planner`, which share one
  version and publish to crates.io core first (`cargo publish --workspace`).
  `scripts/check-version-sync.sh` also checks the core's version and `cpm-planner`'s requirement
  on it.
- `cpm-planner` re-exports every moved module at its old path (`cpm_planner::schedule`,
  `cpm_planner::task`, `cpm_planner::earned_value`, …), and `cpm_planner::plan` re-exports the core
  graph model next to the execution types (requests, cohorts, locks, `PlanStatus`) that stay in
  `cpm-planner`. The types are the same in both crates, and existing code, the MCP server, CLI
  and npm launcher are unchanged.
- Dependencies updated to their latest releases (every one was already on its newest major):
  `rmcp` 3.10, `libc` 0.2.191 and `toml` 1.2 (dev) as minimum versions, and in `Cargo.lock`
  `cc` 1.11.2, `errno` 0.3.15, `mio` 1.2.5 and `rustls-webpki` 0.103.17. The toolchain stays on
  Rust 1.99.1, the current stable.

### Fixed

- The release workflow's npm check retries `npx @matthew-cochran/cpm@X.Y.Z --version` for about
  ten minutes with `--prefer-online`, instead of two. v0.7.1 was published correctly, but the
  registry took longer than two minutes to serve it, so the check failed the run.

## [0.7.1] - 2026-11-11

### Changed

- Dependencies updated: `rig-core`, `rig-reqwest` and `rig-typesafeai` 0.46, `rusqlite` 0.42
  (`libsqlite3-sys` 0.40), and every other crate to its latest compatible release.

### Fixed

- `serde_json`'s `preserve_order` feature is declared directly. It was only enabled through
  `rig-core` 0.45, so updating that crate would have silently sorted the keys of JSON maps the
  server builds, such as the printed MCP configuration snippets.

## [0.7.0] - 2026-11-10

### Added

- MCP tools `plan.overview`, `plan.explain` and `plan.optimize`, with CLI commands
  `cpm-planner overview`, `cpm-planner explain` (Markdown by default) and `cpm-planner optimize`
  (JSON). Every existing call returns what it did before when the new arguments are left out
  (#127, #128, #129).
- `plan.overview` (`cpm_planner::overview`, `docs/overview.md`): one snapshot at a single `as_of`
  joining `plan.status`, `plan.get` and `plan.ev`, with titles, milestone impact, a ready queue
  with float, owner and next milestone, blocked items with their incomplete prerequisite chain and
  blocker class (dependency, manual, external, gate), leases and attention items; `brief`/`full`
  detail, filters, a stable JSON v1 schema and compact Markdown, bounded for large plans (#128).
- `plan.explain` (`cpm_planner::explain`): why a deliverable is blocked and how to move its root
  blockers, what completing it unlocks, its slack to each milestone it feeds, and the plan's next
  work in classes (ready and critical, ready with slack, blocked by dependency, manual, external or
  gate, file-conflicting). File conflicts preview `plan.acquire_cohort` without leasing (#129).
- `plan.optimize` (`cpm_planner::optimize`, `docs/optimize.md`): offline, deterministic plan
  optimization with no model call. It proposes `plan.fork` edit lists (same-owner merges, false
  dependencies, parallel cohorts, gate consolidation, work bypassing a gate), each checked by lint,
  the schedule and simulate, with makespan, resource-wait, effort and risk deltas. Candidates that
  lose acceptance criteria, gates, contracts, ownership or milestones are rejected with reasons
  (#129).
- Evidence bound to its governed identity (`docs/evidence.md`, version 1; `cpm_planner::evidence`).
  `plan.mark_status` and `plan.accept` take a plain note or a record with a scope (`focused`,
  `gate`, `manual_approval`, `external_signoff`, `merge`, `publish`, `activation`) and an identity
  (tree, dependency lock, toolchain, test contract, environment). Records are stored with who
  recorded them, when, the plan revision and a digest of the deliverable's definition, and read as
  `current`, `stale` (naming each changed field, including `definition`), `unknown`, `unbound` or
  `none`. A record whose scope may not close the deliverable is refused
  (`EVIDENCE_SCOPE_MISMATCH`), a declared `metadata.evidence_scope` must be met
  (`EVIDENCE_REQUIRED`), a gate must close with evidence that matches its `metadata.candidate`
  (`EVIDENCE_STALE`), and malformed records are `INVALID_EVIDENCE` (#130).
- The overview shows each deliverable's evidence status, takes an `evidence_target`, and lists
  evidence counts and stale evidence, read in the same consistent snapshot through the new
  read-only `Planner::stored_evidence` (#128, #130).
- Lint findings for evidence scopes and continuity threads, each with its remediation:
  `EVIDENCE_SCOPE_INVALID` and `GATE_CANDIDATE_INVALID` (errors), and `GATE_SCOPE_MISSING`,
  `GATE_CANDIDATE_MISSING`, `SCOPE_FOLDED`, `THREAD_BROKEN` and `THREAD_INVALID` (warnings).
  `metadata.scope_folded: false` exempts text that only mentions an operation (#130, #133).
- Per-resource working calendars (`docs/calendars.md`): `calendar` is one calendar or a map with a
  `default` entry keyed by resource, and every calendar gains `day_start`. `plan.schedule`,
  `plan.simulate` and Monte Carlo take `calendar` and `start` and place each deliverable in its
  resource's windows, reporting `waited_on: "calendar"`, `start_at`/`finish_at`, `calendars`,
  `calendar_wait_hours` and `available_hours`. Baselines on a calendar map accrue PV only while
  each deliverable's calendar is open, and `plan.ev` reports planned `calendar_wait_hours` per row
  and for the driving chain (#131).
- Levelled earned-value baselines: `plan.baseline` takes `capacities`, `resource_key`,
  `project_buffer_pct` and `schedule` (`"cpm"` or `"levelled"`) and freezes the start and finish
  that `plan.schedule` gives for the same inputs, so PV follows what a fixed pool can do. The kind
  and inputs are recorded (schema v6, `baselines.schedule`), reported by `plan.ev` and the
  `plan.status` baseline summary, and reused by a re-baseline that leaves them out; `calendar:
  null` returns to wall-clock hours (#132).
- Thread affinity (`docs/threads.md`): a `metadata.thread` token groups deliverables one agent
  should do in order. The caller that completes a thread's deliverable is offered its next ready
  deliverable first; `plan.acquire_cohort` takes `thread` and `affinity_seconds` (defer to another
  caller's thread for that long, reported as `AFFINITY_HOLD`). Affinity never bypasses file
  conflicts, prerequisites, manual or gate exclusion, the lapse limit or the circuit breaker, and
  unthreaded plans lease in the same order. Handoffs persist in `thread_handoffs` (schema v7) and
  are ignored once a revision removes or re-threads their deliverable. `plan.status` lists
  `threads` when a plan has any (#133).
- `plan.review` reports its `provider` (`direct`, `command` or `disabled`) on every path, in its
  result and audit event, beside the model, request digest and usage. `docs/review-provider.md`
  has a tool-neutral "Writing an adapter" reference script and version 1 conformance fixtures
  under `docs/review-provider/fixtures/`, and fake-adapter tests cover every adapter outcome
  (#119).

### Changed

- Plans that use gates now lint with warnings until each gate declares `metadata.evidence_scope`
  and, for a regression gate, `metadata.candidate`, so `clean` can become false for them (#130).
- `MarkStatusRequest::evidence` and `AcceptRequest::evidence` are now
  `cpm_planner::evidence::Evidence`; `with_evidence` and `AcceptRequest::new` still take a `&str`
  or `String`, and plain strings behave as before. `plan.accept` also appends its evidence to the
  deliverable's evidence list, dropping the oldest entry at 100 instead of refusing (#130).
- `earned_value::Calendar` is now `calendar::Calendar`; a single calendar reads exactly as before
  apart from honouring `day_start` (#131).
- `cpm_planner::llm::ConfigError` gains `UnknownReviewProvider` for an unknown
  `CPM_REVIEW_PROVIDER` value (#119).
- Skills: `cpm-run` reads status with `plan.overview` and blockers with `plan.explain`, records
  evidence with scope and identity and leases by thread; `cpm-plan` sizes deliverables per thread,
  declares gate scopes and candidates and lists the new findings; `cpm-improve` runs
  `plan.optimize` before the optional `plan.review`; `cpm-ev` recommends a levelled baseline on
  per-resource calendars (agents 24/7, people on working hours); `deliverable-cpm` carries the
  method and its improvement-loop example is refreshed. `docs/README.md` links the new guides
  (#127, #130, #131, #132, #133).

### Fixed

- A command adapter that writes more than 16 MiB is now reported as `decode` and killed, instead of
  dying of SIGPIPE and reporting `upstream` (#119).
- Adapter `reason` and `model` tokens with a key-shaped run of characters are dropped, so a key
  echoed by an adapter cannot reach a review result (#119).
- The overview's blocker class now follows the driving chain's root, so work waiting on a manual
  approval is no longer labelled as a plain dependency (#128).

## [0.6.0] - 2026-11-09

### Added

- A gate deliverable type, `metadata.kind: "gate"`, for expensive fixed-cost operations such as full
  regression, CI, merge and release. Gates are never leased and close with `plan.accept`.
- `plan.lint` returns a computed `waves` report: each wave's gates, deliverables and hours,
  `work_per_gate_hour`, `gate_fraction`, ungated work, and each milestone's class (`wave` or
  `checkpoint`).
- Lint findings `UNDECLARED_GATE`, `UNGATED_WORK`, `WAVE_TOO_SMALL`, `GATE_TIME_DOMINATES`,
  `WAVE_BOUNDARY_UNJUSTIFIED`, `GATE_NO_DURATION`, `GATE_WITHOUT_MILESTONE`,
  `RESOURCE_CONSTRAINT_EDGE` and `WORK_WAITS_ON_GATE`.
- `plan.review` asks about `wave_merge` and `merge_candidate`, and `scope: "critical_path"` spends
  the review on false dependencies along the critical path. Reports include `critical_path`, so an
  agent can repeat the review until the path stabilises.
- `CPM_REVIEW_PROVIDER=direct|command|disabled` and `CPM_REVIEW_COMMAND`, so a versioned adapter
  process can answer `plan.review` without the key reaching this server (#119).
- `cpm-planner review doctor` reports review readiness by setting name, never by value (#119).

### Changed

- CPM skills plan one large wave by default: work deliverables run only targeted `metadata.verify`
  checks, and the full suite, CI, PR and release run at gates. Skills also add adaptive
  re-optimisation at natural pauses, physical-only dependencies, a critical-path vetting loop, and
  a rule to read earned value from `plan.ev` rather than calculate it.
- `plan.acquire_cohort` `max_count` is optional: it defaults to the number of `ids`, else 1 (#118).
- Plans whose text names a heavy operation in an ordinary deliverable, or whose edges name worker
  capacity, now lint with a warning, so `clean` can become false for them.

### Fixed

- The server starts and serves reads on a read-only database holding expired locks, skipping
  quarantine and the state receipt; writes still fail (#120).
- The `opening planner database` log line now holds only the database path, with the state mode on
  its own line, so supervisors no longer read `state_mode` as part of the path (#117).

### Security

- Upgrade bundled SQLite through `rusqlite` 0.41 and require `rmcp` 3.9 or newer to
  address RUSTSEC-2026-0459 and RUSTSEC-2026-0462 without advisory exceptions.

## [0.5.0] - 2026-10-27

### Added

- Native release delivery gates and bounded integration waves: fixed gate cost,
  integration effort, feedback-delay economics, immutable tree/lock/contract/
  environment identity, exact retained-evidence reuse, change-triggered
  zero-cost receipts, and auditable batched-versus-per-change metrics. The
  release compiler warns when repeated fixed gates dominate the driving chain
  ([#110](https://github.com/praxec/cpm-planner/issues/110)).

### Changed

- The planning and improvement skills now model software delivery as dependency-compatible
  integration waves with explicit fixed-cost CI/promotion gates, report gate cardinality, and reuse
  immutable evidence only under a complete governed identity. This avoids paying a full build/test
  cycle for every small deliverable while preserving independent proofs where policy requires them.
- CI and contributor guidance now use cargo-nextest for Rust test binaries, with rustdoc tests kept
  as a separate gate because nextest does not execute doctests. The default nextest profile does
  not fail fast, so a single run reports all failures.

## [0.4.4] - 2026-10-26

### Changed

- `plan.review` asks paired artifact-identity and independent-build questions for every reviewed prerequisite edge, prioritizes milestone/merge fan-out and generic or duplicated consumption claims, and reports exact edge coverage. Capped reviews now return `status: "partial"` and name every edge lacking a complete paired answer ([#94](https://github.com/praxec/cpm-planner/issues/94)).

### Added

- `plan.lint` warns about generic or repeatedly identical dependency consumption text (`LOW_INFORMATION_CONSUMES`) and milestone/manual fan-out sharing that text (`MILESTONE_FANOUT`), making suspect scheduling edges visible without rejecting the plan ([#95](https://github.com/praxec/cpm-planner/issues/95)).

- Bounded release-DAG compilation through offline `cpm-planner release compile|lint|diff` and MCP `plan.release.compile`/`plan.release.diff`: explicit protected promotions, parallel check joins, owner waits, proof retries/skips, retained receipts, central acceptance, resource classes, history-backed duration provenance, and policy drift reporting ([#100](https://github.com/praxec/cpm-planner/issues/100)).

- `plan.schedule` and scheduled `plan.simulate` now level multi-pool claims declared as `metadata.resources` (for example `{\"agent\":1,\"builder\":1}`), report the specifically saturated pool in each driving-chain resource wait, and model a `duration_hours` observation window with `metadata.wall_clock_only: true` as elapsed time that consumes no capacity ([#96](https://github.com/praxec/cpm-planner/issues/96)).

- A revised plan now protects active work from stale prerequisite or exact-revision-barrier contracts. A deliverable may declare `metadata.consumes_revision_from` for one of its direct prerequisites. Changing either that barrier or its prerequisite set refuses a live lease by default; `force: true` atomically releases it, re-derives its status, retains prior evidence/hours, and returns `diff.superseded_revision` separately from failures ([#97](https://github.com/praxec/cpm-planner/issues/97)).

### Fixed

- Durable-state opening refuses an existing empty database or missing previously known plans unless an explicit initialization/recovery mode acknowledges it. Recovery creates a timestamped SQLite backup including committed WAL pages; command results expose the resolved state location, outcome and backup path ([#99](https://github.com/praxec/cpm-planner/issues/99)).

## [0.4.3] - 2026-10-23

### Changed

- `plan.compare` reports ties: variants whose scores are equal (within 1e-9) share a rank (1, 1, 3), the new `tied_with_recommended` lists the variants tied with `recommended`, and a tied variant's rationale starts with "tied on score with <variant>". `recommended` is still one plan id, chosen as before ([#91](https://github.com/praxec/cpm-planner/issues/91)).

### Fixed

- `plan.ev` no longer reports an SPI in the hundreds of thousands right after a (re-)baseline. Planned value below 0.01 h (`MIN_MEASURABLE_PV_HOURS`) leaves `spi` undefined, with the reason in `undefined` ([#90](https://github.com/praxec/cpm-planner/issues/90)).

## [0.4.2] - 2026-10-22

### Changed

- `CPM_LLM_MODEL` now defaults to `deepseek/deepseek-v4.1-flash`, a commodity model, instead of `openai/gpt-5-mini`. A value naming a frontier vendor (`anthropic/`, `openai/` except `openai/gpt-oss*`, `google/`, `x-ai/`, `xai/`) is refused at startup with a typed error naming the model, before any call ([#85](https://github.com/praxec/cpm-planner/issues/85)).

## [0.4.1] - 2026-10-20

### Added

- The `deliverable-cpm` skill documents how to call the tools whether `cpm-planner` is a registered MCP server or reached through a host wrapper such as `junior tools call`, in a new "Calling the tools" section the other `cpm-*` skills link to (#82).

### Changed

- Agent skills trigger on planning work instead of on the MCP server being available: the `cpm-plan`, `cpm-improve`, `cpm-revise`, `cpm-run` and `cpm-ev` descriptions no longer require the server to be registered (#82).
- `rig-core`, `rig-typesafeai` and `rig-reqwest` are 0.45, and cpm-planner's Jev cost-decode workaround is gone now that rig reads OpenRouter's numeric `usage.cost` (#40).

### Fixed

- Jev results follow rig 0.45: `total_tokens` is derived from input plus output tokens, an object-shaped `usage.cost` is left unreported instead of failing the decode, and a repeated question id in a reply collapses to one answer rather than failing the decode (#40).

## [0.4.0] - 2026-10-18

### Added

- Plan selectors for the execution, read and earned-value tools (`plan.status`, `plan.get`, `plan.ev`, `plan.snapshot`, `plan.baseline`, `plan.acquire_cohort`, `plan.heartbeat`, `plan.mark_status`, `plan.accept` and `plan.force_release`): a call takes exactly one of `plan_id`, `plan` (a plan line name, resolved to its selected variant) or `active: true` (the project's single unarchived line whose selected variant is unarchived and not complete), with an optional `project` (default: the discovered root) for `plan`/`active`. No active line is `NO_ACTIVE_PLAN`; several are `AMBIGUOUS_ACTIVE_PLAN`, naming them; an unknown line, or a line with no selected variant, is `PLAN_NOT_FOUND`; supplying none, several, or `project` with `plan_id` is invalid params. `plan.list {active: true}` returns only the active lines and cannot be combined with `include_archived`. Recurring jobs and agents can look the plan up with `active` or `plan` instead of pinning a `plan_id`; `active` matches only an incomplete line, so a lease holder keeps the resolved `plan_id` for its heartbeats and marks (#77).
- Archived variants stay readable: `plan.status` and `plan.ev` report `archived` and `active_plan` (the project's single active line's name when the read variant is archived, so a caller with a stale `plan_id` learns where the live work is), while `plan.snapshot`, `plan.baseline` and execution still refuse with `ARCHIVE_REFUSED` (#77).

## [0.3.0] - 2026-10-16

### Added

- Execution always has an earned-value baseline. `CPM_BASELINE_MODE` (`auto`, the default, or `refuse`) is read at server start. In `auto`, the first execution-starting call on a plan with no baseline takes one from the current graph, inside the same store write, with reason `first_execution` and the usual `plan.ev.baselined` audit event; the call's response carries `baseline_taken: {baseline_number, as_of, reason}`. The execution-starting calls are `plan.acquire_cohort` that leases at least one deliverable, `plan.mark_status` to in-progress or complete (locked or lockless), and `plan.select` of a variant that already has progress. In `refuse`, those calls fail with `BASELINE_REQUIRED` and change nothing. `plan.status` now reports `baseline: {baseline_number, as_of} | null`, and `plan.revise`/`plan.select` never replace an existing baseline (#71).
- `plan.lint` on a stored `plan_id` adds a `NO_BASELINE` warning when the plan is executable and has recorded progress but no earned-value baseline, naming it `name/variant` when it has one; linting a graph or file never adds it (#71).
- `plan.baseline` accepts `backfill_from` (RFC 3339): it sets the baseline's `start` retroactively, marks the baseline `backfilled: true` (reported by `plan.ev` and in the `plan.ev.baselined` audit event), and lets a plan that already has progress take its first baseline. It must not be in the future or before the plan's creation time (`INVALID_VALUE`). The new `baselines.backfilled` column is added by schema migration v5; baselines written before v5 read as not backfilled (#71).

### Changed

- `plan.status` lists the `ready` set by ascending total float (smallest float first, then smallest latest start, then id), so the most critical ready work leads. `plan.acquire_cohort` is unchanged: it still leases by longest remaining tail, so the `ready` order no longer mirrors cohort order (#15).

### Tests

- Regression tests pin the CPM critical path to a prerequisite chain for a sibling fan-out and for two roots feeding one node, and check that the critical-path duration is the longest path rather than a sum of branches (#18).

### Security

- `rustls` 0.23.46 (RUSTSEC-2026-0346 to 0349) and a `cargo update` of 20 crates; `cargo deny` advisories and `cargo audit` are clean.

## [0.2.2] - 2026-10-11

### Fixed

- The release workflow's npm publish passed the tarball as `npm-dist/<file>.tgz`, which npm read as a GitHub `owner/repo` shorthand, so 0.2.1 was not published to npm. Publishing now goes through `scripts/npm-publish.sh`, which always passes a path, checks the tarball holds the release version, and is dry-run in CI on every PR.

## [0.2.1] - 2026-10-11

### Fixed

- `server.json` no longer sets `version` on the OCI package, which the MCP registry rejects; the version is the identifier tag. `scripts/check-version-sync.sh` enforces this.

### Changed

- The release container image is built from the checksum-verified Linux release binaries (`Dockerfile.release`) instead of compiling inside Docker, where the arm64 build under QEMU emulation timed out and left 0.2.0 without an image. The image and MCP registry steps live in `.github/workflows/image.yml`, which `release.yml` calls and which can be run by hand for an existing release.
- The release workflow publishes `@matthew-cochran/cpm` to npm with trusted publishing (GitHub OIDC, no npm token, provenance attached) after a maintainer approves the `npm` environment. It publishes the tarball attached to the release after verifying its digest. The README documents `npm install -g @matthew-cochran/cpm`.
- Agent and MCP-client setup moved from the README to `docs/AGENT-INSTALL.md`; the README keeps a short pointer.

## [0.2.0] - 2026-10-11

### Added

- `cpm-planner skills install --target <claude|codex|cursor|copilot|gemini|agents-md|all> (--project <dir> | --user) [--dry-run] [--force]` installs the embedded agent skills (`deliverable-cpm` and the `cpm-*` family) where each tool reads them, per `docs/agents/tool-matrix.md`. `gemini` also writes one `.gemini/commands/cpm-*.toml` command per skill; `agents-md` writes a managed `<!-- cpm-planner:begin -->`/`<!-- cpm-planner:end -->` block in `AGENTS.md`; `all` writes `.claude/skills` and `.agents/skills` only, to avoid duplicate listings.
- A `.cpm-planner-skills.json` manifest (sha256 of each file written) in every skills directory: files the user edited or did not come from cpm-planner are kept and reported as skipped unless `--force`; upgrades update only files that still match the old manifest. Each manifest also records the targets that installed into its directory, so `uninstall` of one target keeps a shared directory (`.agents/skills`) until the last target using it is removed. A run validates everything first (manifest paths, symlinks, whole-line `AGENTS.md` markers) and refuses with exit 1 before writing; it holds a `.cpm-planner-skills.lock` per directory. Writes are atomic, keep the `AGENTS.md` line-ending style, and refuse symlinks that lead out of the target directory. No MCP configuration is written; the registration command is printed instead.
- `cpm-planner skills uninstall` (removes only files that still match the manifest) and `cpm-planner skills list`.
- `cpm-planner --version` and `cpm-planner --help`. With no arguments the binary is still the MCP stdio server.
- npm launcher `@matthew-cochran/cpm` (`npm/`): `npx -y @matthew-cochran/cpm` downloads the release binary for the platform over HTTPS (redirects only to GitHub hosts), verifies it against `checksums.sha256`, caches it per version and runs it over stdio with arguments, exit code and signals passed through. `CPM_PLANNER_BINARY` uses a local binary instead; `CPM_PLANNER_DOWNLOAD_BASE` sets a mirror. No runtime dependencies. The release workflow attaches `matthew-cochran-cpm-<version>.tgz` to the GitHub release; publishing to npm is a manual step (`docs/releasing.md`).
- npm launcher cache and install-time pre-fetch: binaries are cached in `<root>/cpm-planner/<version>/`, where `<root>` is `CPM_PLANNER_CACHE_DIR` if set, else `%LOCALAPPDATA%` on Windows, else `$XDG_CACHE_HOME` or `~/.cache`. A `postinstall` script pre-fetches the binary so the first MCP start does not wait for a download; it never fails the install, and is skipped with `--ignore-scripts`, in CI, when `CPM_PLANNER_BINARY` is set, or with `CPM_PLANNER_SKIP_DOWNLOAD=1`.
- `scripts/check-version-sync.sh` also checks that `npm/package.json` has the `Cargo.toml` version.
- `docs/AGENT-INSTALL.md`: an end-to-end install guide for agents and people. A "which tool are you?" table leads to numbered steps per tool (Claude Code, Codex, Cursor, Copilot, Gemini CLI, Zed, Windsurf and other AGENTS.md readers, Claude Desktop): install the binary or use npx, register the MCP server (binary and npx forms), `skills install`, verify; plus uninstall and troubleshooting (GUI `PATH`, Windows quoting, a stale launcher cache, offline use with `CPM_PLANNER_BINARY`). The README's MCP registration sections show the npx form next to the binary form.
- `docs/architecture.md` (layers, module map, request flow, store schema, concurrency, security boundaries), `docs/releasing.md` (the maintainer release runbook), a docs index (`docs/README.md`) and crate-level rustdoc for docs.rs.
- `llms.txt` (llmstxt.org format) indexing the install guide, README sections, architecture, skills and CHANGELOG for LLMs.
- `AGENTS.md`: instructions for coding agents contributing to this repository (gates, branch model, conventions, skills, the opt-in live test).
- CI: a `skills install` smoke on Linux, macOS and Windows (project and user scope, idempotent rerun, `list`, `uninstall`).

### Changed

- Repository text files are normalized to LF (`.gitattributes`, `.editorconfig`), guarded by `tests/repo_hygiene.rs`.
- `execution-policy` is now a crates.io dependency (0.0.6, identical source to the previously pinned git revision), so the crate can be published.
- New community and supply-chain files: `CODE_OF_CONDUCT.md`, `SUPPORT.md`, issue forms, a PR template, `CODEOWNERS`, Dependabot, `cargo-deny` and CI jobs for docs, packaging and the npm launcher; `CONTRIBUTING.md` and `SECURITY.md` rewritten.
- Five focused agent skills (`cpm-plan`, `cpm-improve`, `cpm-run`, `cpm-ev`, `cpm-revise`) alongside the `deliverable-cpm` method reference.
- Dependencies: `rmcp` 3.5 (MCP SDK), `sha2` 0.11, `toml` 1.1; release and CI actions updated. No change to tool behaviour.

### Fixed

- Windows: the server no longer exits when `HOME` is unset (the Windows default). The default database path falls back to `USERPROFILE` and keeps the same layout on every OS, `~/.local/share/praxec/cpm-planner.db` (`%USERPROFILE%\.local\share\praxec\cpm-planner.db`), so data written under Git Bash's `HOME` stays where it is. `skills` uses the same lookup. Startup fails only when neither variable is set.
- `plan.review` no longer fails with `review_unavailable` (`decode: ... expected struct Cost`) against OpenRouter: Jev replies are decoded with a reply type whose `usage` accepts `cost` as a bare number (OpenRouter) or an object, ignores unknown fields, and drops malformed accounting instead of failing the judgment. Requests and answer validation are still rig-typesafeai's.

## [0.1.0] - 2026-10-10

**Release notes: roadmap EV (dogfood).** We tracked cpm-planner's own roadmap with its
earned-value tools on this release candidate, using a wall-clock baseline that starts
2026-10-09T15:00Z. At 2026-10-10T02:24Z the readings are SPI 1.26, CPI 1.61 and EAC 17.08 h
against a BAC of 27.5 h. Seven of the ten phases are accepted on merged PRs. The
remaining-work makespan is 6 h (point estimates, so Monte Carlo gives no spread; the stored
plan's P80 equals its 21 h deterministic makespan). Actual hours are commit-span
approximations. For the method, caveats and known limitations, see
[docs/ev/backlog-roadmap.md](docs/ev/backlog-roadmap.md).

### Added

- Library: `cpm_planner::schedule::compute_cpm` is public.
- `plan.sync` registers or updates one variant of a named plan line from a plan file (`.cpm-planner/plans/<name>/<variant>.json`) or an inline graph; files are tracked by content hash for drift.
- `plan.list` lists a project's plan lines and variants (archived hidden unless `include_archived`).
- `plan.export` writes a plan's head graph to its variant file or a confined path.
- `plan.revise` replaces a plan's graph in place with progress carry-over and returns the new revision and diff.
- `plan.fork` copies a named variant, applies structured edits, and registers a new draft variant.
- `plan.select` makes exactly one variant of a line the executable one, carrying progress over.
- `plan.archive` archives or unarchives a whole line or one variant; archived variants stay readable but refuse sync, selection and execution (`ARCHIVE_REFUSED`).
- `plan.compare` scores plans (by id or per line variant) on the scorecard with a Pareto front, weighted rank and recommended plan. Weights must be finite and `>= 0`.
- Portfolio SQLite schema v3 (`plan_lines`, `variants`, `revisions`); named plans dedup within `(project, name, variant)` and keep a stable `plan_id` across revisions.
- Plan-as-code files under `.cpm-planner/plans/<name>/<variant>.json`, resolved from `CPM_PROJECT_ROOT` or the nearest ancestor containing `.cpm-planner/` or `.git`; path arguments are confined and rejected with `INVALID_PATH`.
- `plan.lint` and `plan.simulate` accept a plan-file `path` as a third input alongside `graph` and `plan_id`; `plan.status` reports `definition_drift` when a tracked file no longer matches its synced hash.
- Stable `VARIANT_NOT_SELECTED`, `ARCHIVE_REFUSED` and `INVALID_PATH` error prefixes.
- `plan.compare` limits: at most 16 variants (`INVALID_GRAPH: compare accepts at most 16 variants`; schema `maxItems: 16`), distinct `plan_ids` (`plan_ids must be distinct`), and one Monte Carlo work budget shared across all variants; `plan.compare` takes an optional `project` for `plan`.
- `plan.export` `force: true` overwrites another variant's tracked file or unsynced local edits, which are otherwise refused (`INVALID_PATH`).
- Plan files over 8 MiB are refused (`INVALID_PATH: plan file exceeds 8 MiB`).
- `plan.lint` reports cycles (with the loop), redundant edges, edges without rationale, interface edges not targeting a contract, deliverables feeding no milestone, and unordered file overlaps — without creating a plan (#20).
- `plan.schedule` levels a plan against resource capacities (`metadata.owner` by default): makespan, per-deliverable start/finish, per-resource load, the driving chain (dependency vs resource waits), project and feeding buffers (#19).
- Plan scorecard (makespan, criticality risk and band, DRAG, diameter, cyclomatic complexity, merge bias, parallelism, peak load, lint counts) returned by `plan.simulate`.
- Optional three-point `estimate {optimistic, likely, pessimistic}` per deliverable and seeded Monte Carlo schedule risk (P50/P80/P95 makespan, criticality index, sensitivity).
- `plan.simulate` computes critical path, schedule, milestones, optional resource schedule and Monte Carlo, and the scorecard for a graph or stored plan without persisting anything (#23).
- Prebuilt, checksum-verified x64/ARM64 packages and installers; per-client MCP install instructions (Claude Code, Claude Desktop, Cursor, VS Code, Codex, Docker).
- `plan.acquire_cohort` accepts `ids` and `filter.metadata`; deliverables with `metadata.kind = "manual"` are never leased; requested ids that cannot be leased are reported in `blocked` with a code (#14).
- `plan.accept` for manager/owner acceptance without a lease (#24).
- `blocked` (codes MANUAL, NOT_READY, LOCKED, LAPSE_LIMIT, FILE_CONFLICT, MAX_COUNT), `blocked_count` and `needs_operator` on `plan.acquire_cohort` responses.
- `PREREQUISITES_INCOMPLETE` returned by `plan.accept` and by lockless `plan.mark_status` completion.
- `plan.force_release` `reset_counters: true` clears lapse/failure counters and revives circuit-broken deliverables (#17).
- `plan.status` returns `critical_ids` (every zero-float deliverable),
  `schedule` (per-deliverable es/ef/ls/lf/float/critical, in hours) and
  `ready` (ready, unlocked deliverables in cohort priority order) (#15).
- `plan.get` returns the submitted plan graph for a `plan_id`.
- Versioned SQLite schema (`PRAGMA user_version` = 2) with a `cpm_version`
  column; databases newer than the running binary are rejected.
- `ttl_seconds` on `plan.acquire_cohort` and `plan.heartbeat`, clamped to `CPM_MAX_TTL_SECS` (default 8h) (#13).
- Synthetic `__start__`/`__finish__` endpoints in every plan's CPM: `critical_path` always runs start → finish; `schedule` rows carry `synthetic`; `plan.status` reports `plan_complete`; `plan.completed` audit event. `__start__`/`__finish__` are reserved ids.
- Prerequisites may be objects `{id, consumes?, kind?: artifact|interface, lag_hours?}` (#21).
- `duration_hours` (calendar time) per deliverable and `lag_hours` per prerequisite edge drive the schedule; effort stays the cost basis (#27).
- `milestone: true` deliverables; `plan.status` reports per-milestone critical path and hours (#22).
- `owned_files` entries may be `{path, mode: "append"}`; append claims may be co-leased and are reported in the cohort's `shared_paths` (#28).
- `plan.baseline` freezes a plan's CPM schedule and budgets (effort × `metadata.cost_rate`) as a numbered earned-value baseline, with an optional working-time `calendar`; re-baselining requires a `reason`, keeps actuals and is audited as `plan.ev.baselined` (#16).
- `plan.ev` reports PV, EV, AC, SV, CV, SPI, CPI, EAC, ETC, VAC and TCPI against the latest baseline as of any instant; undefined ratios are `null` with a reason in `undefined`, never NaN (#16).
- `plan.snapshot` appends an EV snapshot and returns its summary with a JSON or Markdown (date, PV, EV, AC, SPI, CPI, EAC) export of the newest 100 snapshots by `as_of`; `SPI_BELOW_0_9` / `CPI_BELOW_0_9` alerts fire when the metric is below 0.9 on the two latest snapshots (by `as_of`) of the current baseline. Baselines and snapshots are per variant (#16).
- Stable `NOT_BASELINED` error prefix for `plan.ev` and `plan.snapshot` on a plan without a baseline.
- `plan.baseline` without `calendar` on a re-baseline keeps the previous baseline's calendar; the first baseline still counts wall-clock hours.
- `Deliverable.earning_rule` (`zero_hundred` default, `fifty_fifty`, `weighted`) selects how a deliverable earns value. It is part of the plan's identity (dedup and drift hash); an explicit `zero_hundred` is the same as leaving it out.
- `plan.mark_status` takes `earned_pct` (0–100, for `weighted`), `actual_effort_hours` and an `evidence` string (at most 2048 characters; at most 100 entries kept per deliverable). Invalid values are refused with the new stable `INVALID_ACTUALS` error prefix.
- Leased hours accumulate on every lease end — release, completion, failure, force-release, TTL reaping, forced removal by `plan.revise`, and the startup quarantine — and serve as AC when no actual hours were reported.
- `plan.select` carries the actuals (percent, hours, evidence) of the deliverables whose `Complete` status it carries over.
- `plan.ev` / `plan.snapshot` semantics: `as_of` is the PV status date; EV and AC reflect progress and actuals recorded up to the moment the call runs. A snapshot whose `as_of` is more than an hour before its `taken_at` is marked `backfilled: true` and ignored by trend alerts, as the new reading and as an earlier one.
- Removed scope in earned value: a baselined deliverable removed by `plan.revise` keeps the percent it had earned at removal (100 if `Complete`), and its `plan.ev` row reports status `removed`; adding the id back restarts its earned percent. AC sums every recorded hour of the plan (removed and unbaselined deliverables included, at rate 1 when the baseline has no row), so spend survives removal and re-baselining.
- SQLite schema v4 (`PRAGMA user_version` = 4): `baselines`, `ev_actuals` (with `removed_at_us` / `frozen_pct` for removed scope) and `ev_snapshots`.
- `plan.review` (optional, read-only): lint plus one batched call to Jev (`typesafe/jev-1.13`) on OpenRouter about likely false and missing dependencies, split and interface-split candidates and crash options, returning advisory findings and `plan.fork`-ready proposals each verified by simulate and ranked by `hours_saved / max(cost, 1)`. At most 64 questions (`max_questions`, default 64; out of range is `invalid_params`); lint errors return `invalid_graph` with no call; no key, an unusable LLM setting or a provider failure returns `review_unavailable` with a reason (and `failure_class` for a provider failure). Every call except one rejected for its params records a `plan.review` audit event (`status`, `code`, `failure_class`, `plan_id`, `question_count`, `jev_called`, `prompt_hash`, `model`, `endpoint`; never the key or prompt), including failed reviews (`status: "error"` with the error code, e.g. `PLAN_NOT_FOUND`, `INVALID_CAPACITIES`). At most 2 reviews that call the judge run at once (`MAX_CONCURRENT_REVIEWS`); further ones wait. The plan graph is sent to OpenRouter (#26).
- LLM settings `OPENROUTER_API_KEY`, `CPM_OPENROUTER_KEY_FILE` (ignored when world-readable or empty), `CPM_JEV_MODEL` (at most 128 chars of `[A-Za-z0-9._:/-]`, never containing the key), `CPM_JEV_ENDPOINT`, `CPM_LLM_TIMEOUT_SECS` and `CPM_LLM_MODEL`, read once at startup; an invalid one is logged once (naming the variable, never its value or the key-file path) and disables only `plan.review`. The key is redacted from `Debug`, errors, logs, audit records and tool output (#26).
- Dependencies: `rig-core` and `rig-typesafeai` (with `reqwest`), built with rustls only (no native TLS / OpenSSL), plus `url`: +78 crates in the normal dependency graph (113 → 191 unique, `cargo tree --locked -e normal`). `wiremock` for tests only (#26).

### Fixed

- A deliverable marked `in_progress` by a lockless `plan.mark_status` (owner or manual work) now survives a server restart: the startup sweep no longer resets it to ready/pending, adds a lapse, or drops its earned percent. Only an `in_progress` that came from a lease and has lost its lock row is quarantined. Lease provenance is stored in the new `deliverable_statuses.lockless` column (schema v4); `in_progress` rows of a database migrated from v3 count as lease-backed, so they are quarantined as before.
- `JevJudge` owns its HTTP client instead of rig's process-wide one, whose keep-alive connections could be handed to a judge on another tokio runtime and then stall until the timeout or fail at once as a `transport` error ("runtime dropped the dispatch task") (#37).
- `plan.submit` accepts a file owned by deliverables ordered by prerequisites; only unordered exclusive overlaps are rejected (#12).
- One lapse-limited deliverable no longer fails `plan.acquire_cohort` for the whole plan; it is reported in the new `blocked` list (#17).
- `plan.status` `critical_path` is now one real prerequisite chain (each id is a
  prerequisite of the next) and `critical_path_hours` is the project length
  (maximum earliest finish) — previously every zero-float task was chained and
  their efforts summed (#18).
- `optimal_duration_parallel` is the unconstrained makespan (maximum earliest
  finish); `speedup_factor` changes accordingly.
- Duplicate prerequisite ids no longer leave a deliverable unscheduled.
- Plans stored by older versions are recomputed automatically when the store
  opens.
- `CpmAlgorithm::calculate` resets earliest start/finish on re-run (stale values when called twice on the same tasks).
- `plan.schedule`, `plan.simulate` and the `resource_schedule` / `monte_carlo` library calls validate the graph exactly as `plan.submit` does, so a reserved or duplicate id or a cycle is `INVALID_GRAPH` instead of a hang or a wrong schedule; `CpmAlgorithm::calculate` now terminates on duplicate task ids (every task is reported unscheduled).
- `plan.lint` reports an invalid three-point estimate as `INVALID_VALUE`, with the same message as `plan.submit`, and no longer reports `NO_ARTIFACT` for milestones.
- Monte Carlo samples an estimate only when neither `duration_hours` nor `estimated_effort_hours` is set, matching the scheduled-length precedence.
- `plan.simulate` rejects unknown fields inside `schedule` and `monte_carlo`.
- Critical-path bottleneck `blocked_hours` is now summed deterministically (previously order-dependent float noise).

### Changed

- The lease reaper and the startup quarantine re-derive a released deliverable's status with the single rule used by revision (`Ready` when every prerequisite is `Complete`, else `Pending`).
- `definition_drift` compares the tracked file's graph with the head graph (re-formatting is not drift; an inline revise is drift until re-export or re-sync); an identical inline sync no longer resets the tracked file hash.
- `plan.sync {path}` rejects a `name`, `variant` or `project` that contradicts the path; project keys reject invisible Unicode format characters (bidi overrides, zero-width, BOM, separators).
- `plan.fork` refuses an archived line before writing the plan file and removes the file if registration fails; on filesystems without hard links the create-only write falls back to an exclusive (non-atomic) create.
- Undoing a carried `Complete` on select restores the deliverable's previous status (a `Failed` keeps its reason).
- Errors from the final validation of `plan.fork` edits start with `after applying <n> edits: `.
- `plan.submit` accepts optional `project`/`name`/`variant` (variant defaults to `main`); when `name` is given it registers a named variant (via `sync_plan`) instead of an unnamed plan.
- A plan may have at most 5000 deliverables (`INVALID_GRAPH: plan has <n> deliverables; maximum is 5000`); `plan.lint` reports a larger graph as one `TOO_MANY_DELIVERABLES` error.
- Every hour value (effort, duration, lag and estimate points) must be finite and between 0 and 1000000 (`... must be a finite number between 0 and 1000000`).
- Monte Carlo rejects runs where `iterations × (deliverables + prerequisite edges)` exceeds 200000000 (`INVALID_GRAPH: monte carlo budget exceeded ...`).
- `plan.schedule` / `plan.simulate` reject an out-of-range `project_buffer_pct` or `iterations` as invalid params before doing any work.
- The CPM kernel, lint, leveling and Monte Carlo no longer do quadratic string-set work or recursion: a 5000-deliverable chain is handled in well under a second.
- The scorecard's merge bias and cyclomatic complexity count distinct prerequisite ids; an empty plan scores criticality risk 0.
- `plan.acquire_cohort` and `ready` order by longest remaining tail (smallest latest start), then float, then id (#19).
- A lockless `plan.mark_status` to `ready` or `in_progress` now requires the deliverable's prerequisites to be complete (`PREREQUISITES_INCOMPLETE`), so dependency order can't be bypassed.
- Plan identity hashes changed (prerequisites, owned_files, duration_hours and milestone are normalised into the hash): re-submitting any graph stored by an earlier version creates a new plan.
- `critical_path` now includes the synthetic endpoints.
- Completing a deliverable without a lease now requires its prerequisites to be complete and is audited.
- `plan.acquire_cohort` no longer returns the `LAPSE_LIMIT` error; lapse-limited deliverables appear in `blocked[]` with code `LAPSE_LIMIT` and the response sets `needs_operator: true` (drivers matching on the error must read `blocked`).
- A milestone is zero-length unless you give it an estimate or `duration_hours`; it is still an ordinary deliverable someone must complete (or accept).
- `plan.acquire_cohort` prefers the least-float ready deliverables (then
  earliest start, then id).
- `plan.submit` rejects negative `estimated_effort_hours` with `INVALID_GRAPH`.

### Breaking (library API)

- The `Planner` trait gains required methods `sync_plan`, `list_plans`, `revision_graph`, `revise_plan`, `select_variant`, `archive`, `fork_plan`, `compare_plans` and `export_plan` (breaks other implementors); `PlannerError` gains `InvalidPath`, `InvalidCapacities`, `VariantNotSelected` and `ArchiveRefused` (breaks exhaustive matches); `Deliverable` gains the public field `estimate`.
- `Deliverable` gains the public field `earning_rule` and `MarkStatusRequest` the public fields `earned_pct`, `actual_effort_hours` and `evidence` (struct literals must set them); `PlannerError` gains `InvalidActuals` and `NotBaselined`; the `Planner` trait gains required methods `baseline`, `ev` and `snapshot` (breaks other implementors). New public module `earned_value` (`Baseline`, `BaselineRow`, `Calendar`, `Actuals`, `EvReport`, `EvRow`, `EvRowStatus`, `EvSummary`, `BaselineRequest`, `BaselineOutcome`, `SnapshotRequest`, `SnapshotOutcome`, `SnapshotSummary`, `SnapshotFormat`, `compute_ev`, `build_baseline`, `trend_alerts`, `render_snapshots_markdown`, …) and `plan::EarningRule`. Also new (#26): the `llm` module (`LlmConfig`, `ConfigError`, `JudgmentError` / `JudgmentErrorKind`, the `JudgmentModel` trait, `ApiKey`, `llm::jev::JevJudge`, `llm::openrouter::chat_client`); the `review` module (`review`, `ReviewRequest`, `ReviewReport`, `Judge`, findings, proposals and their constants); `PlanServer::with_judge` / `with_llm_config`; `BasicCpmPlanner::record_audit`; `TOOL_REVIEW` and `server::MAX_CONCURRENT_REVIEWS`.
- Library: `Deliverable.prerequisites` is `Vec<Prerequisite>`.
- Library: `Deliverable` gains public `duration_hours` and `milestone`; `Task` gains `lag_by_dependency` and its `effort_hours` means scheduled length; `PlanStatus` gains `plan_complete` and `milestones`; `ScheduleRow` gains `synthetic`; new public types `Prerequisite`, `PrerequisiteKind`, `OwnedFile`, `FileMode`, `MilestoneRow` and consts `START_ID`, `FINISH_ID`.
- Library: `Deliverable.owned_files` is `Vec<OwnedFile>`; `Cohort` gains `shared_paths`.
- Library: `Planner` gains required method `accept`; `Cohort` gains public field `blocked`; `PlannerError` gains `PrerequisitesIncomplete` (breaks exhaustive matches); new `DEFAULT_MAX_TTL` / `BasicCpmPlanner::with_max_ttl`.
- Library: `Planner` methods `acquire_cohort`, `mark_status`, `heartbeat`,
  `force_release` take request structs (`AcquireRequest`, `MarkStatusRequest`,
  `HeartbeatRequest`, `ForceReleaseRequest`).
- Library: the `Planner` trait gains the required method `get_plan`;
  `CriticalPathResult` gains the public field `critical_ids`.

## [0.0.2] - 2026-07-22

### Added

- Durable SQLite persistence for plans, statuses and leases, and a retry circuit breaker for repeatedly failing deliverables (#2).

### Fixed

- The circuit breaker counts only explicit failures; environmental lease lapses no longer burn breaker lives (#4).

## [0.0.1] - 2026-06-17

### Added

- Initial release.
- Critical Path Method (CPM) planner as a reusable kernel: earliest/latest
  start, slack, the critical path, and bottleneck tasks that gate completion.
- A stdio MCP server exposing the planner over the standard protocol.
- Lock-aware parallel execution coordination so multiple workers can run
  file-disjoint deliverables concurrently without colliding.
- Six-tool MCP surface: `plan.submit`, `plan.acquire_cohort`, `plan.heartbeat`,
  `plan.mark_status`, `plan.status`, and `plan.force_release`.

[Unreleased]: https://github.com/praxec/cpm-planner/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/praxec/cpm-planner/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/praxec/cpm-planner/compare/v0.7.1...v0.8.0
[0.7.1]: https://github.com/praxec/cpm-planner/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/praxec/cpm-planner/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/praxec/cpm-planner/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/praxec/cpm-planner/compare/v0.4.4...v0.5.0
[0.4.4]: https://github.com/praxec/cpm-planner/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/praxec/cpm-planner/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/praxec/cpm-planner/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/praxec/cpm-planner/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/praxec/cpm-planner/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/praxec/cpm-planner/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/praxec/cpm-planner/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/praxec/cpm-planner/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/praxec/cpm-planner/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/praxec/cpm-planner/compare/v0.0.2...v0.1.0
[0.0.2]: https://github.com/praxec/cpm-planner/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/praxec/cpm-planner/releases/tag/v0.0.1
