# Lint codes

`plan.lint` checks a graph, a stored plan or a plan file without submitting
it. Every finding has a stable `code`, a `severity` (`error`, `warning` or
`info`), the deliverable `ids` involved and, for file findings, a `path`.
A report is `clean` when it has no `error` or `warning` finding.

The library entry points are `cpm_planner::lint::lint(graph)` (default
options) and `lint_with(graph, &LintOptions { root, strict })`. `plan.lint`
passes the server's project root, when it has one, and its `strict`
argument.

## Strict mode

`strict: true` on `plan.lint`, or `CPM_STRICT_LINT=1` in the environment,
raises the rules marked **strict** below. `CPM_STRICT_EDGES=1` raises only
`EDGE_NO_ARTIFACT_REF`. Both environment switches are read by the library
itself, so they apply to every caller of `lint`/`lint_with` in that process
(`plan.simulate`, `plan.optimize`, `plan.review` included).

## Edge coverage summary

By default `EDGE_NO_ARTIFACT_REF` produces no finding. `plan.lint` instead
returns a summary next to the report:

```json
"edge_ref_coverage": { "edges": 12, "with_artifact_ref": 3 }
```

`edges` counts prerequisite edges whose two ends are neither milestones nor
compiler-generated release nodes. The field is omitted when there are no such
edges. This keeps plans that are clean today free of findings (one `info`
finding per edge would flood every existing plan); under strict mode, or with
`CPM_STRICT_EDGES=1`, each edge without an `artifact_ref` becomes a warning.
The summary is computed by `cpm_planner::lint_rules::edge_ref_coverage`.

## Contract blast radius

For a plan with at least one `metadata.contract: true` deliverable, both
`plan.lint` and `plan.status` return a `contracts` summary (omitted
otherwise):

```json
"contracts": {
  "blast_radius": [{ "id": "api-contract", "reopened": 9 }],
  "dead_seams": 0,
  "one_sided": 1
}
```

`reopened` is the number of transitive dependents a change to the contract
would reopen (afferent coupling), largest first. `dead_seams` counts contracts
with no `interface` consumer; `one_sided` counts contracts with a tagged seam
(`metadata.seam_side`, keyed by `metadata.seam`) that lacks its producer or
consumer side. A high radius means the contract must be the most stable and
abstract one. Library: `cpm_planner::lint_rules::contract_summary`.

## Project root

Without a project root, `OWNED_FILE_UNROOTED` does not run, `OVERBROAD_CLAIM`
only judges claims that are visibly directories (trailing `/` or `/**`), and
`EDGE_ARTIFACT_UNRESOLVED` looks for an `artifact_ref.symbol` only in the
producer's `metadata.contract*` and `metadata.artifact` text.

## Codes

### Graph identity, values and structure

| Code | Severity | Fix |
|---|---|---|
| `TOO_MANY_DELIVERABLES` | error | Split the plan; the size limit is the same as submit's. |
| `RESERVED_ID` | error | Rename the deliverable; the start and finish ids are reserved. |
| `DUPLICATE_ID` | error | Give each deliverable a unique id. |
| `INVALID_VALUE` | error | Fix the value the message names (hours, estimate, lag, region). |
| `UNKNOWN_PREREQUISITE` | error | Point the edge at an existing id or remove it. |
| `CYCLE` | error | Break the loop the finding lists; the graph must be a DAG. |
| `UNORDERED_FILE_OVERLAP` | error | Order the two claimants, or make both claims append (or different regions). |
| `REDUNDANT_EDGE` | warning | Delete the edge; the prerequisite is already an ancestor. |
| `FEEDS_NO_MILESTONE` | warning | Make a milestone depend on it, or cut it. |
| `NO_MILESTONE` | info | Add a milestone for the acceptance point. |
| `NO_ARTIFACT` | info | Set `metadata.artifact` to what the deliverable produces. |

### Edges and `consumes`

| Code | Severity | Fix |
|---|---|---|
| `NO_RATIONALE` | warning | Say what the edge `consumes`; applies to `fs`, `ss`, `ff` and `sf` edges alike. |
| `INTERFACE_EDGE_NOT_CONTRACT` | warning | Mark the target `metadata.contract: true`, or drop `kind: interface`. |
| `LOW_INFORMATION_CONSUMES` | warning | Name the specific file, symbol or field. Also fires when the same text repeats on 3+ edges after removing the consumer id, `(consumed by …)` and `-> X` suffixes. |
| `RESOURCE_CONSTRAINT_EDGE` | warning | Delete the edge and set capacity in `plan.schedule`. Matches capacity phrases and the patterns `one <noun>( run)? at a time`, `writer at a time`, `<word> lane` (not after an article or preposition) and `slot`. |
| `MILESTONE_FANOUT` | warning | Point each dependent at the artifact it needs, not at the milestone or merge. |
| `SF_EDGE` | warning | Confirm the start-to-finish edge, or use `fs`, `ss` or `ff`. |
| `EDGE_ARTIFACT_UNRESOLVED` | warning | Make `artifact_ref.path` match a producer `owned_files` glob, `symbol` appear in its contract/artifact text or files, and `decision` name a manual prerequisite. |
| `EDGE_NO_ARTIFACT_REF` | none by default; warning under strict or `CPM_STRICT_EDGES=1` | Add an `artifact_ref` naming what the edge reads (see the coverage summary). |
| `COPIED_PRODUCER_ARTIFACT` | warning | Replace the copied producer artifact text (50+ characters) with the part this edge reads. |
| `BRANCH_BASE_EDGE` | warning | Drop "merged into the integration branch / dev holds / wave base / cut after / builds on the integrated chain" edges; build against the contract and fan in as one union. |
| `ID_ALLOCATION_EDGE` | warning | Allocate an id range per lane in the contract deliverable instead of "next free id / sequential id / pinned count". |

### Files

| Code | Severity | Fix |
|---|---|---|
| `WORK_WITHOUT_FILES` | warning; **strict**: error when `metadata.owner` is an executor pool | List the files the work writes. Gates, manual items, milestones, `metadata.child_plan` nodes and release nodes are exempt. |
| `OWNED_FILE_UNROOTED` | warning (needs a root) | Claim the path from the project root. |
| `OWNED_FILE_TEMPLATE` | warning | Replace the `<…>` placeholder with the real path. |
| `OVERBROAD_CLAIM` | warning | Claim the files, not an exclusive directory of depth 3 or less, or one covering more than `CPM_OVERBROAD_FILES` (default 50) files. |
| `FILE_HANDOVER_EDGE` | warning | Producer and consumer claim the same file and the edge names no symbol (`artifact_ref.symbol` or a `path` on that file): make both claims `mode: "append"` or region claims and drop the edge. |
| `MIXED_CLAIM_MODES` | warning | Make every claim on a shared file append (or a region claim). |

Executor pools are the owners `agent`, `junior`, `worker`, `frontier`,
`default`, `ci` and every `metadata.modes[].pool` in the plan; any other owner
is a person.

### Manual items and decisions

| Code | Severity | Fix |
|---|---|---|
| `MERGE_MODELLED_AS_MANUAL` | warning | A manual merge/promotion covered by `metadata.authorized_by` or a decision mentioning auto-merge, merge when green or pre-authorisation: make it `kind: gate`, `evidence_scope: merge`, owner `ci`, with an edge from the decision. |
| `MANUAL_OWNED_BY_EXECUTOR` | warning | Make it work or a gate, or give it a human owner. |
| `DUPLICATE_DECISION` | warning | Keep one of two decisions whose artifact words overlap by 60%+ and repoint dependents. |

### Waves and gates

| Code | Severity | Fix |
|---|---|---|
| `UNDECLARED_GATE` | warning | Move the heavy operation into a `kind: gate` deliverable, or set `metadata.heavy: false`. |
| `GATE_NO_DURATION` | warning | Give the gate `duration_hours` or an estimate. |
| `GATE_WITHOUT_MILESTONE` | warning | Add the milestone the gate proves. |
| `WORK_WAITS_ON_GATE` | info | Consume the code or contract instead of the gate's receipt. Fix-cycle deliverables (`metadata.fix_cycle_of: <gate>`, or a `boundary_reason` containing `fix cycle`) are exempt for that gate. |
| `UNGATED_WORK` | warning | Make a gate consume the work, or cut it. |
| `GATE_TIME_DOMINATES` | warning | Merge waves so more work shares each gate run. |
| `WAVE_TOO_SMALL` | warning | Merge the wave with a neighbour. Waves holding a fix-cycle deliverable (or whose gate's `boundary_reason` says `fix cycle`) are exempt. |
| `WAVE_BOUNDARY_UNJUSTIFIED` | warning | Merge the wave into the next, or state `metadata.boundary_reason` on its gate. |
| `FIX_CYCLE_INVALID` | warning | Point `metadata.fix_cycle_of` at a gate that is a direct prerequisite. |

### Evidence scopes

| Code | Severity | Fix |
|---|---|---|
| `EVIDENCE_SCOPE_INVALID` | error | Use a scope the deliverable's kind may declare (see [evidence.md](evidence.md)). |
| `GATE_SCOPE_MISSING` | warning | Declare `metadata.evidence_scope` on the gate. |
| `GATE_CANDIDATE_MISSING` | warning | Set `metadata.candidate` to the direct prerequisite holding the integrated candidate. |
| `GATE_CANDIDATE_INVALID` | error | Point `metadata.candidate` at a direct prerequisite. |
| `SCOPE_FOLDED` | warning | Split the folded approval/merge/publish/activation into its own deliverable, or set `metadata.scope_folded: false`. |

### Threads

| Code | Severity | Fix |
|---|---|---|
| `THREAD_INVALID` | warning | Use a valid thread token or remove `metadata.thread`. |
| `THREAD_BROKEN` | warning | Keep a thread on one dependency chain with no other thread inside it. |

### Fan-in and contract seams

| Code | Severity | Fix |
|---|---|---|
| `FAN_IN_CARAVAN` | warning | Fan in as one order-free union plus one gate; give shared rows to the contract or append claims; for big batches integrate per module, then module heads. Fires on 3+ work deliverables chained by branch-base wording, on a gate candidate with more than 4 lanes whose effort grows with them (`metadata.per_lane_hours`, or above `CPM_CARAVAN_BASE_HOURS` + `CPM_CARAVAN_LANE_HOURS` × lanes, default 4 + 0.5), and on a lane that builds on an integration its sibling lane still feeds. `plan.schedule` reports the serial-integrator case (3+ consecutive merge steps on a capacity-1 pool in the levelled driving chain) in its `findings`. |
| `CONTRACT_SEAM_UNPAIRED` | warning | Tag each `interface` dependent of a contract `metadata.seam_side: "producer"` or `"consumer"` (keyed by `metadata.seam`) so each seam has both sides. Seam tagging is opt-in: a contract with no tagged dependent is reported only under **strict**. |
| `CONTRACT_SEAM_UNCHECKED` | info; **strict**: warning | Add a small seam-check deliverable after both sides (before the integration candidate), or declare `metadata.seam_check: "<seam>"`. |
| `SEAM_SIDES_ORDERED` | info | Let the seam's producer and consumer build against the frozen contract in parallel. |
| `CONTRACT_UNREVIEWED` | warning; **strict**: error | A `contract: true` deliverable with 3 or more `interface` consumers (`CPM_CONTRACT_REVIEW_CONSUMERS` overrides) needs a review before lanes fan out on it: a **direct prerequisite** whose id or `metadata.kind` contains `review` (case-insensitive) or that sets `metadata.review: true`, or `metadata.acceptance` on the contract mentioning `review`/`reviewed`/`reviews`. |

### Added by the server

| Code | Severity | Fix |
|---|---|---|
| `NO_BASELINE` | warning | `plan.lint` by `plan_id` on a plan with progress but no baseline: call `plan.baseline`. |
