# `agent start` acceptance plan

Status: planned 2026-12-08, branch `agent-stop-resume`. Results are recorded below as each
stage runs. Merge and push are out of scope until the results have been reviewed.

All stages use the loopback provider and isolated Pi homes. No live provider or login.

## Stage 1: existing checks

| Check | Pass |
| --- | --- |
| `nextest -p local_control -p warp_cli` | All pass |
| `nextest -p warp` filtered to attended and local_control | All pass |
| `pi-acp-restart.cjs` | Includes follow-up after stop |
| `pi-acp-context.cjs` | Handoff behavior unchanged by the idle-session change |

## Stage 2: headless coverage for `agent start`

Today only receipt lookup and parameter validation are tested. Add cases that run
`local_start` against the real adapter.

| Case | Pass |
| --- | --- |
| Start in an explicit directory | Returns conversation and turn IDs; one provider request from that directory |
| Retry the same request | Same IDs; request count unchanged |
| Same request ID, different message or directory | `TargetStateConflict` |
| Restart, then retry | Same IDs; no provider request; status is queryable |

## Stage 3: desktop run through the real broker

Isolated `WARP_DATA_PROFILE`, `pi-acp-restart-provider.cjs`, Scripting enabled in that profile
only. Drive everything through `warp-oss --warpctrl --output-format json`.

1. `agent start --cwd <fixture>/alpha`. Record IDs; `requests.jsonl` has one alpha line.
2. Retry. Same IDs, still one line. `status` reaches `completed`; `read` shows the reply.
3. `agent start --cwd <fixture>/beta "Read fixture file"` (second beta request, because the
   first beta request streams forever by design). `status` reports `needs_input`, `read`
   describes the approval, and the pane shows it.
4. Quit and relaunch. `list` shows the original IDs, retry returns them, request count unchanged.

## Stage 4: failure paths to probe

Each comes from reading `local_start` and the broker's `start`. They are hypotheses until run.

| Probe | Concern |
| --- | --- |
| `--cwd` that does not exist | Not checked before the request ID is reserved |
| Directory the adapter rejects | A retry may report success for a turn that never ran; `status` must say so |
| Start with only a used terminal pane open | A new tab must be Pi-capable immediately |
| Start while an unused user terminal is idle | The start takes over that pane instead of opening a tab |
| Two starts back to back | Each gets its own pane |

A crash between reserving the receipt and scheduling the turn stays untested; it needs fault
injection.

## Exit

Fix defects found, with a regression test each. Then Clippy on the three packages,
`./script/format`, update `HANDOFF.md` and `14-build-plan.md`, commit locally, and report.

## Results · 2026-12-08

| Stage | Result |
| --- | --- |
| 1 | Passed with `cargo test` (nextest is not installed): 298 and 42 in the two crates, 42 in the app with 2 ignored. Both headless scripts passed. |
| 2 | Passed. One provider request for the start; retry kept the IDs before and after restart; a different message conflicted. The directory conflict is covered by the unit test only. |
| 3 | Passed through the broker. Retries kept the IDs with one request each; `needs_input` was reported; after a relaunch all three conversations returned and nothing was replayed. |
| 4 | All probes run. Two back-to-back starts got separate new tabs, and a start with no unused pane opened one. |

- **Fixed:** a missing `--cwd` returned success and used up the request ID. It is now rejected with
  `InvalidParams` before anything is reserved.
- **Open:** when the adapter fails to launch, `status` reports `interrupted` with
  `tool_outcome_unknown: true` although the prompt was never sent. A retry returns the same IDs.
- **Open, reproduced:** the first start took over an existing terminal tab instead of opening one.
  Every start also moved focus to its pane.

Clippy passed on `local_control`, `warp_cli` and `warp`.

## Fixes for the open defects

- A turn that ends before the prompt reaches Pi now reports `failed_to_start`.
- A start now opens its own tab and returns to the previously active one.

The app tests (42 passed, 2 ignored), both headless scripts and Clippy on `warp` passed.

Desktop recheck, after the test app exposed a control instance again: three starts opened three
tabs and the previously active tab stayed active. The failed launch reported `failed_to_start`, and
a start in a background tab reached `needs_input`.

The user then answered **Allow once** on the background tab's approval; the turn completed with the
fixture's read result. The install error was from Settings → Scripting's **Install** button, which
needs the wrapper inside a packaged `.app`; the bare debug binary has none.
