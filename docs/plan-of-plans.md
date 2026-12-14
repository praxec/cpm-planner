# Plan of plans: child plan nodes and project lint

A large effort often runs as several plan lines at once. Without a link
between them, two lines can claim the same file, one line can mark work
"merged" that another line has not finished, and a placeholder in one line
can wait for work it cannot see. cpm-planner lets a parent line stand on
child lines through *child plan nodes*, and lints every line of a project
together.

## Child plan nodes

A deliverable whose `metadata.child_plan` names another plan line of the
same project is a child plan node:

```json
{"id": "workflow-catalog", "owned_files": ["docs/catalog.md"], "prerequisites": [],
 "metadata": {"child_plan": "workflow-catalog", "owner": "lead"}}
```

The node stands for the whole selected variant of that line.

### Status is derived

- A child node is never leased by `plan.acquire_cohort` (with `ids` it is
  reported in `blocked` with code `MANUAL`).
- `plan.mark_status` and `plan.accept` on it fail with `CHILD_PLAN_DERIVED`.
- It is complete exactly when its child line is: every deliverable of the
  line's selected variant is `Complete` (a nested child node counts when its
  own line is complete).

How: the status is computed when it is read and written when the parent
executes. `plan.status` on the parent reports the derived status. Every
`plan.acquire_cohort`, `plan.mark_status` and `plan.accept` on the parent
first completes the child nodes whose line is complete, in the same
transaction, so their dependents become ready. Completion is monotonic: a
child line that gains work after its node completed does not reopen it.
A child node of an unnamed plan (one with no line, so no project) is never
derived complete.

### Analysis reads through

`plan.lint`, `plan.schedule` and `plan.simulate` on a parent replace each
child node, for that call only, with what its child line still has to do
(the deliverables that are not `Complete`):

| Field | Value for the call |
|---|---|
| `owned_files` | the node's own claims plus every claim of the child's remaining deliverables (append claims stay append) |
| `estimate.optimistic` | CPM makespan of the remaining child with every three-point estimate at its optimistic point |
| `estimate.likely` | the child's levelled makespan with the call's capacities (`plan.schedule`, or `plan.simulate` with `schedule`); the CPM makespan otherwise |
| `estimate.pessimistic` | CPM makespan at the pessimistic points (never below likely) |

`duration_hours` and `estimated_effort_hours` are cleared on the node, so the
schedule uses `estimate.likely` and Monte Carlo samples the child's spread.
Child-internal edges never appear in the parent.

The child line is looked up in the store (its selected variant, with its
progress) in the parent's project: the stored plan's project, else the
discovered project root. When the store has no such line, the plan file
`.cpm-planner/plans/<line>/main.json` is read (no progress is known, so all
of it remains).

A child line that cannot be found is `CHILD_PLAN_UNRESOLVED` (warning) in
`plan.lint` and `INVALID_GRAPH` in `plan.schedule` and `plan.simulate`. A
child that cannot be scheduled (for example missing capacities) is
`CHILD_PLAN_INVALID` in lint and the same error in the analysis tools.

### The deliverable graph stays a DAG

Parent and child graphs are each acyclic, and child links between lines must
be too: a line that reaches itself through child links (including a child
naming its parent) is `CYCLE` (error). Iteration lives inside a deliverable,
or is unrolled as `fix-wave-N` then `integration-wave-N+1`.

### Edges across the boundary

An edge into or out of a child node should carry a contract, not a file
hand-over. `PARENT_EDGE_NOT_CONTRACT` (warning) reports any such edge that is
neither

- an `interface` edge (`kind: "interface"`) to a deliverable with
  `metadata.contract: true`, nor
- a fan-in into a gate (`metadata.kind: "gate"`) or integration
  (`metadata.kind: "integration"`) deliverable.

## Project lint

`plan.lint {project: true}` lints the selected variant of every plan line of
the project together; `{lines: ["a", "b"]}` lints only those lines (child
links still resolve to any line). `project_key` names the project (default:
the discovered root). Lines come from the store; a plan file
`.cpm-planner/plans/<line>/main.json` with no stored line is linted too, with
unknown progress. Project mode does not combine with `graph`, `plan_id` or
`path`; an unknown name in `lines` is invalid params.

The result is `{clean, findings, lines}`: `lines` holds each line's own
report (`line`, `variant`, `plan_id`, `lint`, with child nodes read through
as above), and `findings` the cross-line ones, with ids written
`<line>/<deliverable>`:

| Code | Severity | When |
|---|---|---|
| `CROSS_LINE_FILE_OVERLAP` | error | Two lines claim one file and at least one pair of claims cannot be held at once (exclusive, or the same append region). All-append overlaps are not reported. Complete deliverables, child nodes, and a line and its own (transitive) child line do not count. |
| `CROSS_LINE_DUPLICATE` | warning | The same id with the same `metadata.artifact` in two lines. |
| `CROSS_LINE_PLACEHOLDER` | warning | A `kind: "manual"` deliverable whose id, artifact or consumes text names another line. Link that line with a child node instead. |
| `CROSS_LINE_STATUS_CONTRADICTION` | warning | A `Complete` deliverable whose id or artifact names another line and the word "merged", while that line has a gate that is not `Complete`. |
| `CYCLE` | error | Child links loop across lines. |

A line is "named" when its name appears in the text as a whole token
(case-insensitive, not inside a longer alphanumeric word).
`clean` is true only when no line report and no cross-line finding has an
error or a warning.
