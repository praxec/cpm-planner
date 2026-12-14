# Open issues, December 2026: frozen design

Status: **frozen** for the parallel lanes. Changes need the integrator.

Covers #143, #144, #145, #149, #151, #152, #153, #154, #155, #156, #157, #158,
#160, #161, #162 and #163. The contract commit on the integration branch
(`fix/open-issues-2026-12`) already contains the schema types in section 1;
lanes build on it and must not change them.

Global rules for every lane:

- **The deliverable graph is always a DAG** (owner, #151). Parent and child
  plans too (#154). No proposal source may generate an edit set that creates a
  cycle; in tests that is an assertion failure, not a "rejected" finding.
- **New lint rules default to `warning`** (or `info` where the issue says so),
  so a clean plan today stays clean. `CPM_STRICT_LINT=1` (env) or
  `strict: true` (`plan.lint` argument) raises every rule listed as
  "strict: warning" below from info to warning, and every rule listed as
  "strict: error" from warning to error. The only new rule that is an error
  by default is `CROSS_LINE_FILE_OVERLAP` with an exclusive claim, as #154
  specifies, and it fires only in the new project mode.
- Every behaviour change has a test with a declarative name and one assertion.
- Lanes do **not** edit `CHANGELOG.md`, `README.md`, `llms.txt` or
  `skills/**`. Report the changelog line and any skill wording in the hand-off;
  the integrator writes them once.
- Heavy commands share one `CARGO_TARGET_DIR` and run one lane at a time
  (`flock` on a shared lock, then `heavy dotnet <cmd>`, at most two heavy
  processes machine-wide). Run only focused tests
  (`cargo nextest run --test <file>` or `-E 'test(name)'`) plus
  `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt`.
  The full suite runs once, at fan-in.

## 1. Schema (contract commit, done)

### Edges (`Prerequisite::Edge`, core `plan.rs`)

| Field | Wire | Meaning |
|---|---|---|
| `relation` | `"type": "fs" \| "ss" \| "ff" \| "sf"` | Precedence relationship; absent = `fs`. |
| `lag_hours` | number | Lag of the relationship; **may be negative (a lead)**, `|lag| <= MAX_HOURS`. |
| `artifact_ref` | `{"path"?, "symbol"?, "decision"?}` | Structured reference to the consumed artifact (#155). Unknown keys refused. |

Helpers: `Prerequisite::relation()`, `Prerequisite::artifact_ref()`,
`Relation::earliest_start(pred_start, pred_finish, lag, duration)`,
`Relation::from_start()`, `Relation::to_finish()`.

Constraint per relationship, for prerequisite `i` and dependent `j` of length
`d_j`:

| Type | Constraint | Earliest start of `j` |
|---|---|---|
| `fs` | `S_j >= F_i + lag` | `F_i + lag` |
| `ss` | `S_j >= S_i + lag` | `S_i + lag` |
| `ff` | `F_j >= F_i + lag` | `F_i + lag - d_j` |
| `sf` | `F_j >= S_i + lag` | `S_i + lag - d_j` |

Every start is clamped at the project start (0).

The plan hash (`canonical_deliverable`) includes `type` and `artifact_ref` only
when set, so existing plans keep their hashes.

### File claims (`OwnedFile::Claim`)

`{"path", "mode": "append", "region": "<text>"}` is a **region claim** (#157).
Design choice (smallest): a region is an append claim with a name, not a new
mode. Append claims on one path co-lease; two claims naming the **same**
region must be ordered, like exclusive claims (`OwnedFile::co_claimable`,
used by submit validation, lint and optimize). A region with any other mode,
or blank or longer than 256 characters, is `INVALID_VALUE` / `INVALID_GRAPH`.
Locks are unchanged: an ordered pair is never leased at the same time.

### Edits

`{"op": "set_edge", "from", "to", "type"?, "lag_hours"?}` sets an existing
edge's relationship and lag (used by optimize's `relationship_type` proposal
and by `plan.crash`'s output is not affected).

### Deliverable metadata keys (no struct change)

| Key | Issue | Meaning |
|---|---|---|
| `metadata.fix_cycle_of` | #145 | Gate id whose failure list this fix-cycle deliverable consumes. |
| `metadata.available_at` | #160 | Fraction `0..1` of the producer's duration after which its artifact exists (for SS proposals). |
| `metadata.modes` | #162 | `[{"pool", "duration_hours"? , "estimate"?, "cost"}]` alternative executor modes. |
| `metadata.cost_unit` | #162 | Optional label of the cost unit (graph-wide via any deliverable; default `"units"`). |
| `metadata.child_plan` | #154 | Line name of a child plan this node stands for. |
| `metadata.seam`, `metadata.seam_side` | #163 | Seam key and `"producer" \| "consumer"`. |
| `metadata.seam_check` | #163 | Seam key(s) a seam-check deliverable verifies (string or array). |
| `metadata.per_lane_hours` | #163 | Integration effort grows per lane. |
| `metadata.authorized_by` | #158 | `"<line>/<deliverable>"` standing approval covering a merge/publish/activation step. |

## 2. Lanes and file ownership

A lane owns the files listed; "append" means it may add a clearly separated
block (new function, new match arm, new tool) but not rewrite shared code.
`src/server.rs` and `src/lib.rs` are append-only for every lane: add new
tools/arguments in their own blocks; the integrator resolves merge conflicts.

### Lane K: precedence kernel, float, calendar wait (#160, #161, #152)

Owns: `crates/cpm-planner-core/src/{algorithm,schedule,resource_schedule,monte_carlo,task,calendar,graph,drag,risk}.rs`,
`crates/cpm-planner-core/src/plan.rs` (ScheduleRow only),
`src/planner.rs` (readiness and the completion check only), `src/simulate.rs`,
`docs/calendars.md`, new `docs/precedence.md`, tests
`tests/{algorithm,resource_schedule,monte_carlo,calendars,simulate}.rs` and new
`tests/precedence.rs`, `tests/float.rs`.

- CPM forward/backward pass, levelling (with and without calendars), Monte
  Carlo, DRAG and EV schedules honour all four relationships and leads.
- **Execution readiness** (planner): a dependent is Ready when every `fs`
  prerequisite is Complete and every `ss` prerequisite has started
  (InProgress or Complete). `ff`/`sf` do not gate starting. Completing a
  dependent (`mark_status complete`, `accept`) is refused with
  `PREREQUISITES_INCOMPLETE` while an `ff` prerequisite is not Complete or an
  `sf` prerequisite has not started. Lag is a scheduling quantity only; it
  never gates readiness (unchanged behaviour for `fs`).
- **Float (#161)**: `ScheduleRow` gains `free_float`, `independent_float`,
  `interfering_float` (`#[serde(default)]`). Standard definitions with the
  relation-aware successor bounds: free = min over successors of the slack
  before the successor's earliest start/finish bound (to the project finish
  for terminal rows); interfering = total − free; independent =
  max(0, free − (LS-of-self − ES-of-self) shifted to predecessors' latest
  finish), i.e. `max(0, min_succ(ES bound) − max_pred(LF bound) − d)`.
  Levelled: `ScheduledRow` gains `free_float: Option<f32>`: slack in the
  levelled placement before the earliest successor bound (or the levelled
  makespan for terminal rows). Levelled total/independent float are not
  reported (design choice: levelled float depends on the levelling order).
- **Near-critical (#161)**: `plan.status` and `plan.schedule` gain
  `near_critical: [{"id", "total_float"}]`, rows with
  `0 < total_float <= near_critical_hours`, where `near_critical_hours` is an
  optional argument of `plan.schedule` (default: 10% of the CPM makespan).
  The Monte Carlo criticality index already exists in `plan.simulate`.
- **#152**: a placed task whose calendar span contains closed windows reports
  that pause in `calendar_wait_hours` (start wait + in-task pause) and, when
  the pause is the largest delay, `waited_on: "calendar"` with
  `waited_on_calendar` in the driving chain.

### Lane L: lint rules (#145, #155, #156, #157, #158, #163 lint, #160 lint)

Owns: `src/lint.rs`, `src/waves.rs`, new `src/lint_rules.rs` (all new rules
live here; `lint.rs` only calls them), tests `tests/lint.rs`, `tests/waves.rs`,
new `tests/lint_rules.rs`, append to `src/server.rs` (`plan.lint` `strict`
argument and project-root plumbing), new `docs/lint.md`.

Entry points:

```rust
pub struct LintOptions<'a> { pub root: Option<&'a Path>, pub strict: bool }
pub fn lint_with(graph: &PlanGraph, opts: &LintOptions) -> LintReport;  // lint() = lint_with(default)
pub fn caravan_schedule_findings(graph: &PlanGraph, sched: &ResourceSchedule) -> Vec<LintFinding>;
```

`plan.lint` passes the project root when the server has one, and `strict`.
`plan.schedule` returns `findings` from `caravan_schedule_findings`.

| Code | Severity (strict) | Rule |
|---|---|---|
| (#145) | | Deliverables with `metadata.fix_cycle_of: <gate>` (or `boundary_reason` containing `fix cycle`) exempt their wave from `WAVE_TOO_SMALL` and themselves from `WORK_WAITS_ON_GATE`. `fix_cycle_of` must name a gate prerequisite, else `FIX_CYCLE_INVALID` (warning). |
| `SF_EDGE` | warning | An `sf` edge: confirm it is intended. |
| (#160) | | `ss`/`ff`/`sf` edges are held to the same `consumes` rules as `fs`. |
| `EDGE_ARTIFACT_UNRESOLVED` | warning | `artifact_ref.path` matches none of the producer's `owned_files` (glob: `*`, `**`, `?`); `symbol` found neither in the producer's `metadata.contract*`/`artifact` text nor (with a root) in its owned files; `decision` not a prerequisite of kind `manual`. |
| `EDGE_NO_ARTIFACT_REF` | info (warning under `CPM_STRICT_EDGES=1` or strict) | A non-milestone edge with no `artifact_ref`. |
| `COPIED_PRODUCER_ARTIFACT` | warning | `consumes` contains 50+ consecutive characters of the producer's `metadata.artifact`. |
| `BRANCH_BASE_EDGE` | warning | `consumes` matches `merged into the integration branch|dev holds|wave base|cut after|builds on the integrated chain` (case-insensitive). |
| `REPEATED_CONSUMES` (existing) | | Now on text normalised by removing the consumer id and `(consumed by …)` / `-> X` suffixes. |
| `RESOURCE_CONSTRAINT_EDGE` (existing) | | Also pattern-based: `one <noun>( run)? at a time`, `writer at a time`, `<word> lane`, `slot`. |
| `WORK_WITHOUT_FILES` | warning (error when `metadata.owner` is an executor pool, see below) | Non-gate, non-manual, non-milestone, non-child-plan deliverable with no `owned_files`. |
| `OWNED_FILE_UNROOTED` | warning | With a root: the first path segment is not an existing entry of the root. |
| `OWNED_FILE_TEMPLATE` | warning | A claim contains `<…>`. |
| `OVERBROAD_CLAIM` | warning | An exclusive claim of a directory (trailing `/`, `/**`, or an existing directory) of depth ≤ 3, or (with a root) covering more than `CPM_OVERBROAD_FILES` (default 50) existing files. |
| `FILE_HANDOVER_EDGE` | warning | Producer and consumer claim the same path and `consumes`/`artifact_ref.symbol` names nothing from it (no `artifact_ref.path` on that path, no symbol). Suggest `mode: append` or a region claim. |
| `MIXED_CLAIM_MODES` | warning | One exclusive and one append claim on the same path in one plan. |
| `ID_ALLOCATION_EDGE` | warning | `consumes` or `metadata.artifact` says `next free id|sequential id|pinned count`. |
| `MERGE_MODELLED_AS_MANUAL` | warning | A `kind: manual` item whose artifact/id says merge/promotion and a decision deliverable in the plan (complete or not) mentions `auto-merge|merge when green|merge-when-green|pre-authori[sz]ed`. Suggest `kind: gate`, `evidence_scope: merge`, owner `ci`, an edge from the decision. |
| `MANUAL_OWNED_BY_EXECUTOR` | warning | `kind: manual` with `metadata.owner` an executor pool. |
| `DUPLICATE_DECISION` | warning | Two decision items (manual, id/artifact containing `decision`) with Jaccard word overlap ≥ 0.6 of their artifact text. |
| `FAN_IN_CARAVAN` | warning | #163 points 1, 2 and 4 from the graph; point 3 from `caravan_schedule_findings`. Thresholds: k ≥ 3, M = 4 direct work prerequisites. |
| `CONTRACT_SEAM_UNPAIRED` | warning | A `metadata.contract: true` deliverable with `interface` dependents not tagged on both sides (`seam_side`), or one side missing. |
| `CONTRACT_SEAM_UNCHECKED` | info (strict: warning) | No deliverable reaches both a producer and a consumer of the seam (or declares `seam_check`) before the integration candidate. |
| `SEAM_SIDES_ORDERED` | info | A seam's producer and consumer are ordered by an edge between them. |

Executor pools: `metadata.owner` in `agent`, `junior`, `worker`, `frontier`,
`default`, `ci`, or any key of `metadata.modes[].pool`. Human owners are
`owner`, `human`, `manager`, or anything else.

### Lane O: optimize and crash (#151, #155/#163/#160/#161 proposals, #162)

Owns: `src/optimize.rs`, new `src/crash.rs`, `src/review.rs` (proposal guard
only), append to `src/server.rs` (`plan.crash`), append to `src/lib.rs`,
`docs/optimize.md`, new `docs/crash.md`, tests `tests/optimize.rs`,
`tests/server_optimize.rs`, new `tests/crash.rs`, `tests/server_crash.rs`.

- **#151**: one `fn introduces_cycle(graph, edits) -> bool` guard in
  optimize; every generator (`merge`, `false_dependency`, `parallel_cohort`,
  the new kinds) filters with it *before* emitting, and merge pairs are
  restricted to pairs with no path other than the direct edge being merged.
  `debug_assert!` that no evaluated candidate's edits produce a cycle; a test
  asserts the reproduction shape (A→X→B plus a shared file) yields no merge
  candidate at all. `plan.review` proposals pass the same guard and a cyclic
  one is dropped with `proposal_dropped: "cycle"` in its diagnostics.
- **New proposal kinds** (`OptimizeKind`): `false_dependency` also from
  `EDGE_ARTIFACT_UNRESOLVED`, `COPIED_PRODUCER_ARTIFACT`, `BRANCH_BASE_EDGE`;
  `parallel_cohort` also from `BRANCH_BASE_EDGE`; `relationship_type` (#160):
  an `fs` edge whose producer has `metadata.available_at = f` becomes
  `ss` with `lag = f * producer length` (`set_edge`); `fan_in_union` (#163):
  from `FAN_IN_CARAVAN` chains, remove the chain edges and point each lane at
  the integration candidate; `pool_route` (#161): move a deliverable to a mode
  (`metadata.modes`) whose pool is cheaper and slower when its levelled free
  float ≥ the added duration; the existing makespan re-check rejects it when
  the target pool's queue delay would lengthen the levelled schedule.
  Candidates are evaluated one at a time against the re-levelled schedule.
  The pool of a deliverable is its resource key (`metadata.owner` by default);
  routing edits are `set_metadata owner` + `set_duration`/`set_estimate`.
- **#162 `plan.crash`**: `{plan_id|plan|graph|path, target_hours |
  target_finish (RFC 3339, needs start), capacities?, calendars?, start?,
  resource_key?, near_critical_hours?}`. Deliverables with `metadata.modes`
  start in their slowest (cheapest) mode; repeat: among critical and
  near-critical deliverables with a faster mode, apply the step with the
  least cost slope (Δcost / Δduration), re-level, keep it only if the
  levelled makespan shrinks (a crash that saturates a pool is rejected and
  reported), until the target is met or no step helps. Never changes
  `manual`, `gate`, `contract: true`, milestone or child-plan deliverables.
  Returns `{target_hours, met, makespan, cost, cost_unit, assignment: [{id,
  pool, duration_hours, cost}], curve: [{makespan, cost, assignment_changes}],
  rejected: [{id, pool, reason}], edits: [GraphEdit]}`; `edits` feed
  `plan.fork` unchanged.

### Lane E: evidence lifecycle (#143, #144)

Owns: `src/evidence.rs`, `src/planner.rs` (accept/mark/evidence paths only),
`src/ports.rs`, `src/plan.rs` (request/response types), core `plan.rs`
(`PlannerError` only), `src/ev_store.rs`, append to `src/server.rs`
(`plan.refresh_evidence`, accept response), `docs/evidence.md`, tests
`tests/evidence.rs`, `tests/server_evidence.rs`, new
`tests/evidence_refresh.rs`.

- **#144**: `EVIDENCE_REQUIRED` names the accepted scope(s), the required
  identity fields for that scope, and a one-line example record; the
  `plan.mark_status`/`plan.accept` schema descriptions show the record shape;
  `plan.explain` `blocked_gate` reports `required_scope` and
  `required_identity_fields`. docs/evidence.md gets a "Closing a gate"
  worked example. (Skill text: reported to the integrator.)
- **#143**: new tool `plan.refresh_evidence {plan_id|plan, id, caller_id,
  action: "refresh"|"invalidate", evidence? (record, required for refresh),
  reason, expected_latest? (identity digest the caller last saw)}` on a
  Complete deliverable. Append-only: the stored record carries `via:
  "refresh"` or `"invalidate"`, `previous_identity` (digest of the prior
  newest record identity) and `reason`. Refresh with the same identity as the
  newest record is a no-op (`changed: false`, nothing stored). A mismatched
  `expected_latest` is `EVIDENCE_CONFLICT` naming the current digest. An
  invalidation makes the deliverable's newest evidence `invalidated`: gates
  whose `metadata.candidate` it is refuse to close (`EVIDENCE_STALE` with
  `changed: ["invalidated"]`) until a refresh records new evidence. Response:
  `{changed, evidence_recorded, previous_identity, latest_identity, status,
  stale_consumers: [ids], next_action}`.
- `plan.accept` on an already-Complete deliverable with evidence whose
  identity differs from the stored newest returns `changed: false,
  evidence_recorded: false` and `next_action` naming `plan.refresh_evidence`
  (it still stores nothing).
- `LOCK_NOT_HELD` on `mark_status` distinguishes `no_lease`,
  `held_by_other` (with holder) and `expired`, and for a Complete deliverable
  names `plan.refresh_evidence` (or `plan.revise` when the definition really
  changed) as the next action.

### Lane P: paths and review provider (#153, #149)

Owns: `src/project.rs`, `src/llm/{mod,jev}.rs`, `src/review.rs` (provider
selection only), `docs/review-provider.md`, tests `tests/project.rs`,
`tests/llm.rs`, `tests/review_adapter.rs`, `tests/review.rs`, append to
`src/server.rs` (error text only).

- **#153**: an absolute `path` that canonicalises inside the project root is
  accepted (converted to the root-relative form and validated as before).
  Outside the root: `INVALID_PATH: '<path>' is outside the project root
  '<root>'; paths are relative to that root; pass the plan inline with
  "graph" to lint or optimize a file outside it`.
- **#149**: `CPM_REVIEW_PROVIDER=typesafe|openrouter` (default `openrouter`).
  `typesafe`: key from `TYPESAFE_JEV_API_KEY`, else `TYPESAFE_API_KEY`,
  else the file `CPM_TYPESAFE_KEY_FILE`; base `https://api.typesafe.ai/`
  (override `CPM_TYPESAFE_ENDPOINT`); no key → `review_unavailable` with a
  reason naming those variables, never a fallback to OpenRouter.
  `CPM_JEV_ENDPOINT` with a non-OpenRouter host never receives the OpenRouter
  key (refused with a config error naming `CPM_REVIEW_PROVIDER`). Tests use
  the existing wiremock fake; the live TypeSafe call is not verified here, so
  #149 is "Refs" unless the wire format is confirmed.

### Lane H: plan-of-plans (#154)

Owns: new `src/child_plans.rs`, new `src/project_lint.rs`, append to
`src/server.rs` (`plan.lint {project: true | lines: [...]}`, child expansion
in `plan.schedule`/`plan.simulate`/`plan.lint`), `src/planner.rs` (refusal on
child nodes only), `src/portfolio.rs` (read helpers only), new
`docs/plan-of-plans.md`, new tests `tests/child_plans.rs`,
`tests/project_lint.rs`.

- A deliverable with `metadata.child_plan: "<line>"` is a child node. Its
  status is derived: Complete exactly when the child line's selected variant
  has every deliverable Complete (its terminal milestone accepted). It cannot
  be `mark_status`ed or `accept`ed: `CHILD_PLAN_DERIVED`.
- `child_plans::expand(graph, loader)`: for analysis, a child node's
  `owned_files` become the union of the child's (append claims stay append),
  and its scheduled length and Monte Carlo spread come from the child's
  remaining graph: `estimate = {optimistic: CPM makespan with optimistic
  lengths, likely: levelled makespan (CPM if no capacities), pessimistic:
  CPM makespan with pessimistic lengths}`. Child-internal edges never appear.
  The loader reads the selected variant of a line from the store, else the
  plan file `.cpm-planner/plans/<line>/<variant>.json` with the line's
  `selected` variant, else `main.json`.
- Parent lint: `PARENT_EDGE_NOT_CONTRACT` (warning) for an edge into or out of
  a child node that is neither an `interface` edge to a `contract: true`
  deliverable nor a fan-in edge into a gate/integration deliverable.
- Project lint (`plan.lint {project: true}` or `{lines: [...]}`) over every
  selected variant: `CROSS_LINE_FILE_OVERLAP` (error when any claim is
  exclusive, else not reported), `CROSS_LINE_DUPLICATE` (warning: same id and
  same artifact text in two lines), `CROSS_LINE_PLACEHOLDER` (warning: a
  deliverable whose id/artifact/consumes names another line and is manual),
  `CROSS_LINE_STATUS_CONTRADICTION` (warning: a Complete deliverable whose
  artifact names another line as merged while that line has a pending gate).
  Child links are DAG-checked across lines (`CYCLE` across lines is an error).

## 3. Integrator (after fan-in)

CHANGELOG, README, llms.txt, skills (`cpm-plan`, `cpm-run`, `cpm-improve`,
`deliverable-cpm`) within the 150-line limit, version-agnostic docs, the full
gate, the PR. PRs #147, #150 and #159 are merged into the integration branch
and superseded by its PR.
