# R14 — Next work after the first research pass

Status: provisional research-to-build sequence; G1 remains open. Updated 2026-12-07.

## In plain language

The most promising path is to keep Warp's native panes and conversation UI, reuse its
existing external-agent integration points, and add a workspace layer that tracks agents
and shares context. Subscription usage means the workspace probably needs more than one
execution engine. We should prove these boundaries before implementing the full dashboard.

## Latest progress

The unchanged macOS app built and restored two terminal panes after a clean restart.
Standalone Codex and Claude initialization passed. Pi ACP created a session and returned
the local fixture model. [E00](experiments/2026-12-06-runtime-preflight.md)
Two separate Pi adapters then streamed concurrently. One acknowledged cancellation while
the other completed its turn. See the [two-agent cancellation experiment](experiments/2026-12-06-pi-cancellation.md).

Two Warp terminal panes then handled independent pending writes. A second run through the
compiled bridge verified cancellation and approval. See the [pane approval experiment](experiments/2026-12-06-pi-pane-approval.md).

The macOS debug app then displayed two independent Pi write requests in native conversations.
Cancel, allow once, deny, and a late click passed. A subsequent headless check verified the same pinned context in two independent turns
and a new revision in Beta while Alpha retained the original. [Context acceptance run](experiments/2026-12-06-pi-project-context.md)
[Native acceptance run](experiments/2026-12-06-native-pi-approval.md) · [Current handoff](HANDOFF.md)

Two attended Pi panes now accept free-form tasks and follow-ups. A desktop user handed off
Beta mid-turn, continued in its new session, reopened the source and submitted another
task in Alpha. Relaunch restored both panes with the same Warp and Pi IDs. An instrumented desktop run then submitted
through each restored composer, opened the source after relaunch and confirmed one
execution of an interrupted write. The headless restart check also passed.
[Acceptance runs and reproduction steps](HANDOFF.md)

## Ordered tasks

1. **Maintain the terminal baseline.** The macOS build, split, and clean restart passed.
   Use [R02](02-build.md) for reproduction and storage measurements.
2. **Prove official subscription integration boundaries.** Follow R15. Start with
   no-inference protocol initialization using isolated configuration. Pass: supported
   adapter starts without changing the user's existing agent settings or requesting a model.
3. **Prove existing Pi/ACP reuse.** Use the versions from E00 with a separate adapter process per agent. Pass: local lifecycle,
   event rendering, model discovery and an explicit attended-approval contract are understood.
4. **Record G1 as a decision with evidence.** Compare native, existing adapters, direct RPC
   and SDK sidecar. Select runtime/session/tool ownership per supported route. Pass: one
   dashboard contract maps to every chosen runtime without pretending their tools are identical.
5. **Define the shared workspace and agent registry.** Agent ID, runtime, selected model,
   auth/billing source, status, parent, working directory/worktree, context revision, session
   reference and pane bindings. Pass: hiding a pane does not lose or silently cancel its agent.
6. **Build two native panes with real independent agents.** Reuse pane/conversation code.
   Add explicit model selection, lifecycle controls and context inspector. Pass: cancellation
   and input reach only the intended agent; applied context revisions are visible.
7. **Add a Handoff button to each agent pane.** One click builds a compact continuation
   prompt, clears the active view, and starts a new conversation and runtime session in
   the same pane. Keep its working directory, model, and billing route. The button is
   available while idle, streaming, awaiting approval, or interrupted. A cross-runtime
   handoff and a model switch remain separate controls.
8. **Add read-only delegated children.** User-created and agent-created runs use the same
   registry. Pass: parent/child identity, bounds, usage source and cancellation are correct.
9. **Complete persistence and editing isolation.** Test partial runs and conflicting edits
   before enabling concurrent writing children. Pass: no unexamined duplicate side effects.
10. **Later: a textable agent like Photon.** Follow R17 after the dashboard and recovery
    work. Text it for status, task submission, and coordination of existing agents.
    Provider choice remains open; Photon is the experience reference. Evaluate voice
    calls separately as an optional later extension.

Do not estimate a release date until the first three tasks resolve compatibility and build
unknowns. Later implementation tasks should use narrow tests/checks from AGENTS.md. These
are sequenced outcomes, not permission to enable unattended approval behavior or change
provider billing silently.

## Handoff button behavior and acceptance

The attended Pi implementation passed the four-state headless check on macOS arm64.
[Observed results and input comparison](experiments/2026-12-06-pi-project-context.md#compact-handoff)

- Capture the source conversation and a cutoff when the user clicks. Stop an active turn,
  expire pending approvals, and record the last confirmed tool outcomes. If a tool may
  already have acted, include what the next agent should inspect before taking action.
- Build a bounded first prompt from the goal, current instructions and revision, decisions,
  progress, outstanding work, and relevant file or commit references. Link back to the
  source for long logs and prior messages. Keep the exact generated prompt inspectable.
- Open the fresh session and submit that prompt once. Switch the pane to the new conversation
  after submission is accepted, preserving the source transcript for reference. If setup
  fails, keep the source visible. Deduplicate repeated clicks and handle an uncertain
  delivery by checking the destination before retrying.
- Verify headlessly from each state. Check new session and conversation IDs, exactly one
  opening prompt, continued access to the source, and isolation from the sibling pane.
  For a long fixture conversation, compare first-request input tokens with a same-session
  follow-up using the same model and instructions. Check the actual provider payload for
  the required facts and absence of the bulk transcript. Record input estimates separately
  if the fixture provider supplies no token usage.

## First agent-facing workflow

The installed Blob CLI exposes a session independently of the window showing it.
`blob session send <id> <message>` targets a session by ID or prefix. A caller can
read the ordered transcript in pages with `session read --cursor`, stop a turn,
or fork through a selected turn into a separate worktree. These observations come
from the installed CLI's command help. They describe its interface, not a live run.

The first workflow operates on existing attended Pi conversations through Warp’s
authenticated local-control broker. Create the initial conversation with
**New Pi task**. Subsequent CLI calls address it by ID. Tool approvals remain in
the attended desktop flow.

| Implemented command | Result |
| --- | --- |
| `agent list` | Lists pane-bound Pi conversations with their Warp IDs, working directories, and current session states. |
| `agent read` | Returns session status, any pending input description, the handoff source ID, and a page of transcript text with a continuation offset. |
| `agent send` | Records a follow-up by conversation ID and client request UUID. Retrying the same UUID and message returns the original receipt. |
| `agent status` | Reports the live or saved outcome for a CLI-submitted turn. |
| `agent stop` | Requests cancellation of the exact live turn. A completed or cancelled turn returns its saved outcome. |
[Control server](../app/src/local_control/mod.rs) · [Action catalog](../crates/local_control/src/catalog.rs)

The first CLI slice runs in the Unix debug build with `WARP_DATA_PROFILE`,
`WARP_PI_FIXTURE_ADAPTER` and **Settings → Scripting → warpctrl CLI** enabled:

```sh
target/debug/warp-oss --warpctrl --output-format json agent list
target/debug/warp-oss --warpctrl --output-format json agent read "$conversation_id"
target/debug/warp-oss --warpctrl --output-format json agent send "$conversation_id" --request-id "$request_id" 'continue'
target/debug/warp-oss --warpctrl --output-format json agent status "$conversation_id" "$request_id"
target/debug/warp-oss --warpctrl --output-format json agent stop "$conversation_id" "$request_id"
```

Use a UUID for the request ID and retain it for retries. The receipt records the
request before scheduling the turn. If Warp exits in that interval, retrying
returns the same receipt and preserves the uncertain outcome. Poll `agent read`
with the returned transcript offset to observe conversation status and text.
The destination must be selected in its own pane. The CLI resolves it by ID
even when another pane has keyboard focus. Status and stop use the turn ID from
the send receipt. Stop requests cancellation. Poll status for the final outcome.
A turn whose receipt has no final outcome after a restart reports `unknown`.
A cancellation with an unfinished tool reports `interrupted` and flags the
tool outcome as unknown.

In an isolated macOS desktop profile, the built CLI discovered both sessions through
the authenticated broker and read Beta's transcript. Sending to Beta and retrying
before and after restarting Warp returned the same receipt. The loopback provider
recorded one Beta request and zero Alpha requests. A second desktop run left a
newer Beta turn streaming after a stop for the older ID. Stopping the exact turn
cancelled it, and both outcomes remained queryable after restart. The runner then
killed Warp after Alpha’s fixture write took effect. The receipt reported
`unknown` on relaunch, with one write and zero replays. A crash between reserving
the receipt and scheduling the turn remains untested.

## Next milestone: agent start

Implemented and passing headlessly and on the desktop. Both defects found in that run are fixed.
[Plan and results](experiments/2026-12-08-agent-start-acceptance.md)

Add `warpctrl agent start` to the Unix debug fixture so an external client can
create an attended Pi conversation and submit its first prompt without screen control.
The existing desktop process and authenticated broker own the conversation and its
turn. Reuse the native Pi launch path so the conversation opens in Warp with its usual
transcript and approval controls.

The loopback acceptance run should verify the full workflow.

1. Start a task in an explicit working directory with a client request UUID.
   Return the Warp conversation ID and first turn ID. Retry the same request
   and verify one initial provider call and the same IDs.
2. Inspect the first turn with `agent status` and read its transcript with
   `agent read`. If the fixture requests an approval, verify that the CLI
   reports pending input and the desktop pane presents the approval.
3. Restart the isolated desktop profile. Discover the original conversation ID,
   reopen its transcript in Warp, and verify that relaunch does not replay the
   first prompt.

Use this fixture workflow before a bounded live-provider test with an explicitly
selected account.

## Decisions still open

- Validate the adopted context update/inheritance defaults against real adapter behavior.
- Supported subscription routes for the user's actual plans.
- Existing Pi/ACP integration versus direct RPC/SDK fallback.
- How much native tool execution to retain for each official agent runtime.
- Measure whether the initial two-running-agent limit should change.
- Distribution identity and runtime installation/update strategy.
