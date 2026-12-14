# Precedence relationships and float

Status: implemented for issues #160 (relationship types, leads and lags) and
#161 (float kinds, near-critical). The kernel lives in
[`algorithm.rs`](../crates/cpm-planner-core/src/algorithm.rs) (CPM passes),
[`schedule.rs`](../crates/cpm-planner-core/src/schedule.rs) (rows, float
kinds, near-critical),
[`resource_schedule.rs`](../crates/cpm-planner-core/src/resource_schedule.rs)
(levelling) and
[`monte_carlo.rs`](../crates/cpm-planner-core/src/monte_carlo.rs).

## 1. Edges

A prerequisite edge may name a relationship and a lag:

```json
{"id": "contract", "type": "ss", "lag_hours": 4, "consumes": "the stable draft"}
```

| `type` | Constraint (prerequisite `i`, dependent `j` of length `d_j`) | Earliest start of `j` |
|---|---|---|
| `fs` (default) | `S_j >= F_i + lag` | `F_i + lag` |
| `ss` | `S_j >= S_i + lag` | `S_i + lag` |
| `ff` | `F_j >= F_i + lag` | `F_i + lag - d_j` |
| `sf` | `F_j >= S_i + lag` | `S_i + lag - d_j` |

- `lag_hours` may be negative: a **lead** (`|lag_hours| <= 1000000`).
- Every earliest start is clamped at the plan start (0).
- One pair may carry several edges (for example `ss` + `ff` for
  documentation that tracks an implementation); every edge binds.
- A bare id or an edge without `type` is `fs`, so plans that use neither
  `type` nor a negative lag schedule exactly as before.

The deliverable graph stays a DAG over every relationship type.

## 2. CPM

Forward pass: `ES_j = max(0, max over edges of the earliest start above)`,
`EF_j = ES_j + d_j`.

Backward pass, for each successor edge of `i`:

| `type` | Bound on `i` |
|---|---|
| `fs` | `LF_i <= LS_j - lag` |
| `ff` | `LF_i <= LF_j - lag` |
| `ss` | `LS_i <= LS_j - lag` |
| `sf` | `LS_i <= LF_j - lag` |

`LF_i` is also at most the project finish. `LS_i = min(LF_i - d_i, start
bounds)`; when a start bound is the tighter one, `LF_i = LS_i + d_i`. Total
float is `LS - ES` and a deliverable is critical when it is 0. The critical
path follows *tight* edges: those whose earliest start equals the
dependent's `ES`.

The synthetic `__finish__` depends on every sink and also on every
deliverable none of whose successor edges is `fs` or `ff` with a
non-negative lag, because nothing else carries its finish to the project
end (a long prerequisite of a short `ss` dependent finishes last).

## 3. Levelling, calendars and Monte Carlo

Levelling (`plan.schedule`, `plan.simulate`, levelled baselines) places a
deliverable once all its prerequisites are placed, at the latest bound of
its edges computed from their placed start and finish, then waits for its
pools as before. A finish bound (`ff`, `sf`) becomes a start bound through
the deliverable's length: `bound - d` without a calendar; on a calendar the
latest start that still finishes at or after the bound (`retreat`; when the
bound falls while the deliverable's calendar is closed, the work finishes
just after the next open). Tails (the levelling priority), the driving
chain (`waited_on: "dependency"` follows the binding edge) and feeding
buffers use the same rules.

Monte Carlo samples lengths and runs the same forward and backward passes
each iteration, so `p50`/`p80`/`p95`, `deterministic_makespan` and the
criticality index honour every relationship. DRAG and the risk metrics read
the float of the CPM result and so honour them too. Earned value freezes
the CPM or levelled schedule computed this way.

## 4. Execution readiness

Lag is a scheduling quantity only; it never gates execution.

- A deliverable is **Ready** when every `fs` prerequisite is `Complete` and
  every `ss` prerequisite has started (`InProgress` or `Complete`). `ff` and
  `sf` prerequisites never gate starting, so a deliverable whose only
  prerequisites are `ff`/`sf` is Ready at submit.
- **Completing** a deliverable (`plan.mark_status complete`, with or
  without a lease, and `plan.accept`) is refused with
  `PREREQUISITES_INCOMPLETE` while an `ff` prerequisite is not `Complete`
  or an `sf` prerequisite has not started (and, as before, while an `fs`
  prerequisite is not `Complete`).

## 5. Float kinds (#161)

`plan.status` and `plan.simulate` rows (CPM, unlevelled) report:

| Field | Meaning |
|---|---|
| `float` | Total float `LS - ES`: slip that does not delay the project. |
| `free_float` | Slip that delays no successor's earliest dates: the smallest slack over successor edges (successor's constrained end minus lag minus this deliverable's constraining end), and the project finish minus `EF`. |
| `independent_float` | Free float left when every predecessor finishes as late as it may: the same slack measured from the earliest start the predecessors' latest dates allow; at least 0. |
| `interfering_float` | `float - free_float`: float shared with successors; using it takes float from them. |

`0 <= independent_float <= free_float <= float`.

`plan.schedule` (and the levelled schedule in `plan.simulate`) rows report
`free_float`: the slack in the levelled placement before the earliest
successor-edge bound, or before the levelled makespan. It does not re-check
resource contention. Levelled total and independent float are not reported,
because they depend on the levelling order.

Moving a deliverable to a slower or cheaper pool is safe only while the
added duration plus the expected queue delay in the target pool fits in its
**levelled free float**; total float is shared along a chain and can be
spent by several deliverables at once.

## 6. Near-critical (#161)

`plan.status` and `plan.schedule` return `near_critical: [{id,
total_float}]`: deliverables with `0 < total_float <= near_critical_hours`,
smallest float first, then id. `plan.schedule` takes an optional
`near_critical_hours` (finite, `>= 0`); the default, and the only threshold
`plan.status` uses, is 10% of the CPM makespan. The Monte Carlo criticality
index in `plan.simulate` complements it: a deliverable that is near-critical
and often critical under uncertainty deserves the same protection as one on
the critical path.
