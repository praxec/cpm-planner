---
name: cpm-improve
description: Use when shortening, cheapening or de-risking a synced cpm-planner plan (plan.* tools); when asked to crash or fast-track a schedule, shorten it past a known bottleneck, try a split or contract-first as a variant, compare plan variants, run Monte Carlo (P80, sensitivity), find structural waste (false dependencies, mergeable deliverables, redundant gates), or get an AI plan review (Jev via OpenRouter). Covers plan.optimize first, optional plan.review, plan.fork with edits, plan.simulate and plan.compare (with calendars), explaining the trade-off in numbers, plan.select and plan.archive.
---

# cpm-improve: fork, measure, compare, select

Design several variants, measure each, explain the trade-off, and select one. Never edit the
selected variant to try an idea. The full method and move table are in
[the deliverable-cpm skill](../deliverable-cpm/SKILL.md) (section 6), with a worked run in
[improvement-loop.md](../deliverable-cpm/examples/improvement-loop.md).
Summarises deliverable-cpm; if they ever disagree, the server's behaviour wins.

Calling the tools: see [Calling the tools](../deliverable-cpm/SKILL.md#calling-the-tools)
(registered MCP server or a host wrapper such as `junior tools call`).

## When to use

- After `cpm-plan`: the plan lints clean, is synced, and you have a `plan_id`.
- During execution, on the remaining work, when `cpm-ev` alerts fire.
- Not for: applying an approved definition change to the selected variant → use cpm-revise.

## 1. Optimize first (offline, free)

```text
plan.optimize {"path": ".cpm-planner/plans/<name>/main.json", "capacities": {"agent": 1, "owner": 1}}
```

- Takes one of `graph`, `plan_id` or `path`; optional `capacities`, `resource_key`,
  `project_buffer_pct`, `max_proposals` (default 32). Deterministic, no model or network call,
  never writes.
- `proposals` (`merge`, `false_dependency`, `parallel_cohort`, `gate_consolidation`, `gate_bypass`,
  `relationship_type`, `fan_in_union`, `pool_route`; never a cyclic one) are `plan.fork` edit lists already checked by lint, the schedule and simulate, with `deltas`
  (negative is better), `score`, `rationale`, `preserved` and `trade_offs`. Read every
  `trade_offs` entry. `rejected` lists candidates with their `reasons`.
- Approvals, gates, milestones, contracts, acceptance criteria and owned files are always kept.
- Optimize only finds defects the author already labelled (lint codes, shared `owned_files`), so
  "no proposals" proves nothing: [vet first](../deliverable-cpm/SKILL.md#vet-before-you-lint).
  Never accept a move that closes a loop; the graph stays a DAG.

## 2. Review (optional AI step)

`plan.review {path, capacities}` (one of `graph`, `plan_id`, `path`; `max_questions` 1..64) asks
Jev for judgments the graph cannot make alone. It needs `OPENROUTER_API_KEY` (or
`CPM_OPENROUTER_KEY_FILE`, or `CPM_REVIEW_PROVIDER=command`); without one it returns
`review_unavailable` plus lint: carry on. The graph is sent to OpenRouter; skip it for plans you may
not share. `findings` are advisory probabilities; `proposals` are simulation-checked edit lists. An
`add_capacity` crash proposal only has `set_duration`: append `set_effort {id, hours: <effort + cost>}`.
Then loop `plan.review {plan_id, scope: "critical_path"}`, checking each `false_dependency` against
the artifact handed over, until a pass changes nothing, a chain repeats, or 5 passes.

## 3. Reason: one move per variant

| Move | Edits |
|---|---|
| Add capacity to the bottleneck | `set_metadata` `owner`, or more capacity in `schedule` |
| Move work to a cheaper pool | `set_metadata` `owner`, plus `set_effort` for review time; only when the levelled `free_float` (plan.schedule rows) covers the added time plus the pool's queue delay, never on a `near_critical` path |
| Choose pools for a target date | give work `metadata.modes` `[{pool, duration_hours\|estimate, cost}]`, run `plan.crash {target_hours, capacities}`, read `curve`, fork with its `edits` |
| Overlap a hand-over | `set_edge` to `type: "ss"` plus `lag_hours` when part of the artifact is usable early (`metadata.available_at` lets optimize propose it) |
| Crash a critical deliverable | `set_duration`, plus `set_effort` for the added cost |
| Split along file or contract seams | `remove_edge` its dependents, `remove_deliverable`, `add_deliverable` the parts, `add_edge` the dependents back |
| Contract first | `add_deliverable` with `metadata.contract`; for each consumer, `remove_edge` its dependents, `remove_deliverable`, `add_deliverable` with an `interface` edge, `add_edge` the dependents back |
| Fast-track | `remove_edge`, only if nothing was actually consumed |
| Shared file to claims | replace a file hand-over edge with `{path, mode: "append"}` claims, or move the rows into the contract |
| Regroup by module | one deliverable (or `metadata.child_plan` node) per module, cross-module edges `interface` edges to the contract; shorten a child line itself, not its node |
| Split a seam | producer and consumer lanes in parallel against the contract, plus one seam check ([fan-out and fan-in](../deliverable-cpm/SKILL.md#fan-out-and-fan-in)) |
| De-caravan the fan-in | an integration whose effort grows with lane count becomes an order-free union plus one gate |
| Merge waves | Remove the earlier wave's gates, repoint dependents, let the later gate prove both; keep targeted checks |
| Reuse immutable evidence | Remove a repeated gate only when a prior evidence artifact has the same governed identity (complete tree/image, dependency lock/toolchain, test-contract version and environment); make the consumer depend on that evidence |

Use optimize proposals, the levelled `driving_chain`, `load` and Monte Carlo `sensitivity`.

**Audit delivery gates.** Read `waves` from `plan.lint`: target the fewest waves real boundaries
allow and the highest `work_per_gate_hour`; fork a merged variant when no `boundary_reason` survives.
Count added integration effort, not only gate savings. Never reuse evidence across a changed tree,
lockfile, toolchain, test contract or environment: a commit SHA alone proves nothing.

## 4. Fork

```text
plan.fork {"plan_id": "<main plan_id>", "variant": "ui-worker",
           "edits": [{"op": "set_metadata", "id": "export-ui", "key": "owner", "value": "worker"}]}
```

Edit ops (tagged by `op`, unknown fields rejected):
- `remove_edge {from, to}`; `add_edge {from, to, consumes}` (no `kind`: for an interface
  edge, `remove_deliverable` then `add_deliverable` with the object prerequisite);
- `remove_deliverable` is refused while other deliverables depend on it: `remove_edge`
  each dependent first, then `add_edge` them back after the `add_deliverable`;
- `set_effort {id, hours}`; `set_duration {id, hours}` (`null` clears);
  `set_estimate {id, estimate}` (`{optimistic, likely, pessimistic}` or `null`);
- `set_metadata {id, key, value}`; `remove_deliverable {id}`;
  `add_deliverable {deliverable}`.

The fork is written to `.cpm-planner/plans/<name>/<variant>.json` as a draft, not
selected. An archived line is refused with `ARCHIVE_REFUSED`.

## 5. Measure

```text
plan.simulate {"plan_id": "<fork plan_id>", "schedule": {"capacities": {...}}, "monte_carlo": {},
               "calendar": {"default": {...}, "owner": {...}}, "start": "2026-11-16T08:00:00Z"}
plan.compare  {"plan": "<name>", "schedule": {"capacities": {...}}, "monte_carlo": {}}
```

- `plan.simulate` takes one of `graph`, `plan_id` or `path`; `schedule` is `{capacities,
  resource_key?, project_buffer_pct?}`; `monte_carlo` is `{iterations? (1..50000, default 2000),
  seed?}`; `risk` sets IDesign risk bands, thresholds and actions (docs/risk.md). Read-only.
- `calendar` and `start` (as on `plan.schedule`) apply to the levelled schedule and Monte Carlo,
  so P50/P80 are wall-clock hours that include nights and weekends of people's steps.
- `plan.compare` takes `plan` (a line name, every live variant, at most 16) or `plan_ids`
  (2..16), optional `project`, `schedule`, `monte_carlo`, `risk` and `weights`
  `{makespan, p80, criticality_risk, total_effort, peak_load}` (finite, >= 0).
- `capacities` must cover every pool of every variant, or `INVALID_CAPACITIES`.
- Read `pareto_optimal`, `rank` and `rationale` on each `variants[]` entry, and the
  top-level `recommended`. A non-empty `tied_with_recommended` means the scores tie:
  the recommendation is a tie-break, so choose on the trade-off, not the rank.

## 6. Explain, then select

Before selecting, tell the user in numbers what each candidate gains (makespan, P80), what
it costs (effort, peak load, `scorecard.risk`) and which assumption it depends on (for example,
that a worker pool exists). Rejected variants are results too. Let the user choose when the
trade-off is not clear-cut.

```text
plan.select  {"plan_id": "<chosen plan_id>"}
plan.archive {"name": "<name>", "variant": "<rejected variant>"}
plan.list    {}
```

- Only the selected variant can execute. `plan.select` carries over Complete statuses of
  identically defined deliverables, with their actuals. `force: true` releases locks held
  on the previous variant; only use it when those holders are gone.
- `plan.archive` defaults to `archived: true`; pass `archived: false` to unarchive. Without
  `variant` it archives the whole line.
- A newly selected variant needs its own baseline: go to `cpm-ev` straight away.

## Stop when

- every candidate is measured with the same capacities and Monte Carlo settings;
- the trade-off has been explained and the user agrees with the choice;
- one variant is selected, the rejected ones are archived.

## Pitfalls

- P80 comes from Monte Carlo on the unlevelled network, so it ignores resource waits.
- Monte Carlo on point estimates collapses to the deterministic makespan with no warning.
  `set_effort` or `set_duration` on a deliverable with an `estimate` stops it being sampled,
  so part of a "better" P80 can be lost uncertainty, not a shorter schedule.
- `plan.simulate` on a `plan_id` ignores completion. For a remaining-work forecast, fork
  with completed work at effort 0, or simulate an inline graph of the unfinished work.
- Planner refusals come back as JSON-RPC `-32603` internal errors; read the code in the
  message.
