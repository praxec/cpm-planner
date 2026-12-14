# Least-cost crashing across executor pools

Agentic plans have several executor pools with different speed and cost: a cheap, slow commodity
worker, a default model, an expensive frontier model, and people. Choosing a pool per deliverable
is the classic time-cost trade-off. `plan.crash` solves it by crashing the cheapest cost slope
first, re-levelling after every step, and returns the result as `plan.fork` edits.

It runs offline, makes no model or network call, never changes a plan, and returns the same
result for the same graph and request.

## Modes

A deliverable declares its alternative executor modes in `metadata.modes`:

```json
{"id": "parser", "owned_files": ["src/parse.rs"], "prerequisites": [],
 "duration_hours": 8.0,
 "metadata": {"owner": "worker", "modes": [
   {"pool": "worker",   "duration_hours": 8.0, "cost": 1.0},
   {"pool": "frontier", "duration_hours": 3.0, "cost": 6.0},
   {"pool": "human",    "estimate": {"optimistic": 1, "likely": 2, "pessimistic": 4}, "cost": 20.0}
 ]}}
```

| Field | Meaning |
|---|---|
| `pool` | The resource that does the work: the value the resource key (`metadata.owner` by default) takes in this mode. |
| `duration_hours` | Scheduled length in this mode. |
| `estimate` | Three-point estimate in this mode; its `likely` is the length when `duration_hours` is absent. |
| `cost` | Cost in this mode, finite and `>= 0`. |

A mode with neither `duration_hours` nor `estimate` keeps the deliverable's current length. The
cost unit is the first `metadata.cost_unit` string in the graph (`"tokens"`, `"usd"`, `"hours"`
…), default `"units"`. Malformed modes are `INVALID_VALUE`.

`manual`/`external`, `gate`, `contract: true`, milestone and child-plan (`metadata.child_plan`)
deliverables are never changed, whatever modes they declare. A deliverable that claims pools
through `metadata.resources` keeps those claims; only the resource key changes.

## Algorithm

1. Every crashable deliverable with modes starts in its cheapest mode (ties: the slowest). That is
   the least-cost point, the first point of the curve.
2. While the makespan is above the target: take the critical and near-critical deliverables
   (CPM total float at most `near_critical_hours`, default 10% of the CPM makespan, plus the
   levelled driving chain when capacities are given) that have a faster mode than their current
   one. Try their faster modes in order of least cost slope, `(cost of mode − cost now) /
   (hours now − hours in mode)`, ties by id and mode order.
3. Apply the step, re-level and keep it only when the makespan shrinks. The first step that does
   is kept and becomes a curve point; every step tried before it lands in `rejected`. A step whose
   pool has no capacity, or that saturates its pool so the levelled schedule does not shrink, is
   rejected and reported.
4. Stop when the target is met or no step shortens the schedule.

Without capacities the makespan is the CPM one and pools are not levelled.

## `plan.crash`

Request: exactly one of `graph`, `plan_id`, `plan` (a line name, its selected variant; with
optional `project`) or `path`, and exactly one target.

| Field | Meaning |
|---|---|
| `target_hours` | Makespan to reach, hours. On calendars: wall-clock hours from `start`. |
| `target_finish` | RFC 3339 finish to reach; requires `start`. Converted to hours after `start`. |
| `capacities`, `resource_key`, `project_buffer_pct` | Level every step, as `plan.schedule` does. |
| `calendars` (alias `calendar`), `start` | Place every levelled step on working calendars, as `plan.schedule`'s `calendar`; requires `capacities`. |
| `near_critical_hours` | Total float up to which a deliverable may be crashed (default 10% of the CPM makespan). |

Response:

```json
{
  "target_hours": 6.0,
  "met": true,
  "makespan": 6.0,
  "cost": 6.0,
  "cost_unit": "usd",
  "assignment": [{"id": "build", "pool": "frontier", "duration_hours": 4.0, "cost": 5.0},
                 {"id": "docs", "pool": "worker", "duration_hours": 6.0, "cost": 1.0}],
  "curve": [{"makespan": 8.0, "cost": 2.0, "assignment_changes": []},
            {"makespan": 6.0, "cost": 6.0,
             "assignment_changes": [{"id": "build", "pool": "frontier",
                                     "duration_hours": 4.0, "cost": 5.0}]}],
  "rejected": [],
  "edits": [{"op": "set_metadata", "id": "build", "key": "owner", "value": "frontier"},
            {"op": "set_duration", "id": "build", "hours": 4.0}]
}
```

`assignment` lists the final mode of every crashable deliverable with modes. `curve` is the
time-cost curve: the least-cost point, then one point per kept step with the change it made.
`rejected` holds each step tried and not kept, with its latest reason. `edits` turn the input
graph into the final assignment: apply them with `plan.fork { plan_id, variant, edits }`, check the
variant with `plan.simulate` or `plan.compare`, then `plan.select` it.

Errors: a graph that does not simulate is `INVALID_GRAPH`, as from `plan.simulate`; a pool of the
least-cost assignment with no capacity is `INVALID_CAPACITIES`; a missing or doubled target, a
`target_finish` without `start`, or `calendars` without `capacities` is `invalid_params`.

## Library API

```rust
pub fn crash(graph: &PlanGraph, req: &CrashRequest, calendar: Option<&ScheduleCalendar>)
    -> Result<CrashReport, PlannerError>;
pub fn modes_of(d: &Deliverable) -> Result<Option<Vec<Mode>>, String>;
pub fn mode_edits(d: &Deliverable, mode: &Mode, key: &str) -> Vec<GraphEdit>;
```

`plan.optimize` reads the same modes for its `pool_route` proposal: a single move to a cheaper
pool when the deliverable's free float covers the added hours (see [optimize.md](optimize.md)).
