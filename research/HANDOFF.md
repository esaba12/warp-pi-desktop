# Warp Pi handoff · 2026-12-08

## Where to pick up

`agent start` is merged into `master` and pushed to `origin` at `55bd844f`. All Pi turns so far
used a loopback provider.

**Next:** a small live-provider test. Choose the account and billing route first; it may cost money.

Not covered:

- A crash between reserving a start or send receipt and scheduling the turn. It needs fault
  injection.
- No automated test covers the broker opening a new tab and returning to the previous one. It was
  checked by hand on the desktop.
- OS keyboard delivery after relaunch.

Running things here:

- `cargo-nextest` is not installed. `cargo test -p warp --lib --features gui -- attended
  local_control` runs the targeted app tests.
- For a desktop run, set `WARP_DATA_PROFILE` and enable **Settings → Scripting** by hand in that
  profile; it is off by default. After a rebuild the app may expose no control instance until
  you revisit that window.
- The Scripting page's **Install** button fails on the bare debug binary, which has no bundled
  wrapper. Call `target/debug/warp-oss --warpctrl` instead.
- The approval buttons are **Allow once**, **Deny** and **Cancel turn**.

The local `agent-start` and `agent-stop-resume` branches, and their copies on `fork`, remain.

**Click New Pi task in each attended pane, type in Warp’s native composer, and press
Enter.** Once Pi finishes, type a follow-up in the same composer. Handoff opens a fresh
Pi session and Warp conversation in the same pane. Type `continue` there to resume
the task. **Open source** reopens the preceding conversation for inspection.

## Agent CLI handoff

The authenticated macOS desktop broker passed `agent list`, `read`, `send`, `status`,
and exact-ID `stop` on restored Pi conversations. Retrying a send returned the saved
receipt without another provider request. Stopping an old turn left a newer turn running.
Completed and cancelled outcomes remained queryable after relaunch. A write interrupted
by killing Warp reported `unknown` after relaunch, with one execution and zero replays.
[Setup and commands](14-build-plan.md#first-agent-facing-workflow)

`agent start` creates a conversation in an explicit working directory and returns the
conversation and first turn IDs. It passes headlessly and through the desktop broker. It opens
its own tab without leaving the current one. [Results](experiments/2026-12-08-agent-start-acceptance.md)

## Verify without taking over a tab

Run from the repository root. The pinned packages are installed under `.note/runtime-probe`
in this checkout. The fixture uses test windows in memory, real Pi adapters, and a loopback
provider. It does not need mouse clicks, keystrokes, or a provider login.

```sh
source ~/.cargo/env
CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0 \
  .note/runtime-probe/node_modules/node/bin/node research/scripts/pi-acp-context.cjs
```

The twelve-request run covers composer submissions in two panes, a typed follow-up in the
handoff destination, reopening the source, four handoffs, a failed launch, duplicate clicks,
same-session follow-ups, idle recovery, an interrupted write, and fresh-launch isolation.
On a long fixture, the first handoff reduced the serialized provider messages from
63,277 bytes to 3,703 bytes while preserving the goal, earlier private evidence,
current instructions, and unknown write outcome.
[Headless handoff results](experiments/2026-12-06-pi-project-context.md#compact-handoff)

## Desktop composer acceptance · December 7

In a separate signed-out macOS OSS test window, two split panes used independent Pi
fixture directories and one loopback provider. The provider saw exactly five requests.

| Action | Observed result |
| --- | --- |
| Type distinct tasks in Alpha and Beta | Each provider route received its own task once. Alpha displayed its reply while Beta displayed a streaming checkpoint. |
| Click Handoff while Beta is streaming | Beta’s provider received a fresh opening query containing its source conversation ID, original task and streaming checkpoint. |
| Type `continue` in the destination | The third Beta request contained two user messages. The destination displayed `continue` followed by `beta reply 3`. |
| Click Open source | The original Beta task and its streaming checkpoint reappeared. |
| Type a follow-up in Alpha | Alpha displayed its second reply alongside the reopened Beta source. |

The headless check also asserted the Warp conversation ID, Pi session ID and adapter
process ID before and after the destination follow-up. The desktop check covered typed
text and Enter during the lifetime of the test window.

## Restart recovery

Run the cross-process check from the repository root:

```sh
source ~/.cargo/env
CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0 \
  .note/runtime-probe/node_modules/node/bin/node research/scripts/pi-acp-restart.cjs
```

The first process finishes two independent sessions, including a handoff, then exits
while a third session is waiting to return a tool result for a write it already performed.
A second Warp test process restores the panes and submits `continue` through Alpha’s
composer and Beta’s session command. It compares the Warp and Pi IDs, opens the handoff
source, and verifies one execution of the interrupted write. The test then starts another
turn in Beta and verifies that a stop for the older turn leaves it running. A stop for the
newer turn cancels it. A third process reads both saved outcomes and retries the earlier
send without causing another provider request. The provider saw four requests before
the first restart and three deliberate requests after it.

In the isolated macOS desktop run, the baseline reopened both transcripts without their
Pi controls. After the fix, quitting Warp and launching it again restored Alpha and Beta’s
handoff destination with their original Warp and Pi IDs. The loopback provider stayed
at three requests across relaunch. Both panes showed **Pi session restored**, and Beta
showed **Open source**. The Mac locked before either physical Return keystroke submitted
a follow-up in that run.

A later macOS run copied the seeded fixture database and transcripts into a fresh profile.
A temporary instrumented debug build used the editor's user-text replacement and Enter
handler and the native Open source action. It launched actual Warp desktop processes.
No screen capture, mouse event or OS keystroke was needed.

| Desktop observation | Result |
| --- | --- |
| Restore | Both panes retained their Warp and Pi IDs. The provider received zero new requests. |
| Submit `continue` in each pane | Two requests. Each contained its own original task or handoff and one follow-up. Both sessions completed under their original IDs. |
| Interrupt Beta after the write | The fixture recorded the marker and held the tool result. The runner killed Warp and relaunched it. Beta reported an unknown outcome, the counter stayed at one and the provider received no replay. |
| Open source after relaunch | Beta selected the original source conversation ID without a provider request. |

Opening the source changes the active conversation. In a separate run, the next launch
displayed the parent while the recovery record pointed to its handoff destination.
The probe skipped the write when those IDs differed. The passing sequence exercised
the write in the destination before opening the source. A client should target the
conversation explicitly. These checks measure desktop action routing and persistence.
OS keyboard delivery after relaunch is still unverified.

To repeat the desktop check, run the provider with an empty temporary directory:

```sh
fixture_dir="$(mktemp -d)"
.note/runtime-probe/node_modules/node/bin/node research/scripts/pi-acp-restart-provider.cjs "$fixture_dir"
```

Use the printed adapter path for `WARP_PI_FIXTURE_ADAPTER` and the same isolated
`WARP_DATA_PROFILE` on each app launch. In split panes, change directories to the
fixture’s `alpha` and `beta` subdirectories, click **New Pi task** and type distinct
tasks. Hand off Beta at the streaming checkpoint. Quit and reopen Warp, then submit
`continue` in each pane. The provider writes each request to `requests.jsonl`. To check
an interrupted write, submit `Interrupt fixture write` in a Beta task and restart with
**Fixture write completed** still pending. Check `beta/write-count.txt` after reopening.

## What already works

| Surface | Verified result |
| --- | --- |
| Warp OSS on macOS arm64 | The unchanged app built. Two terminal panes ran independent commands, and a clean restart restored a command block in each pane. [Build and profile instructions](02-build.md) |
| Standalone runtimes | Codex and Claude initialized. Pi 1.8.0 with pi-acp 0.0.35 on Node 22.19.0 initialized and created a local fixture session. Provider billing and live inference remain unverified. [Runtime preflight](experiments/2026-12-06-runtime-preflight.md) |
| Concurrent Pi turns | Both agents streamed loopback replies. Alpha acknowledged cancellation and Beta finished in three consecutive runs. Use one pi-acp process per active agent with this adapter version. [Cancellation experiment](experiments/2026-12-06-pi-cancellation.md) |
| Attended write in Warp terminals | Each pane’s research client displayed its own pending request. Cancel and deny left Alpha’s temporary marker absent. Approving Beta wrote the expected contents. A separate two-session run verified cancel and allow through the compiled Warp ACP bridge. [Pane approval experiment](experiments/2026-12-06-pi-pane-approval.md) |

Native **Allow once**, **Deny**, and **Cancel turn** also passed in the macOS desktop app.
[Native approval acceptance run](experiments/2026-12-06-native-pi-approval.md)

## Current experiment boundaries

Recovery requires session restoration in Warp, the same data profile, and the Pi adapter’s
saved transcript. On the first follow-up after restart, Warp loads the original Pi session
and checks the replayed user messages before sending the new prompt. If a turn was
interrupted, the pane reports the unknown outcome. Inspect the workspace before handing
off that task. Conversations created before the recovery records were introduced still
have their Warp history, but lack the Pi session binding.

The button runs in the attended Pi debug fixture. It uses bounded excerpts from Warp
history and needs no additional inference call. Actual billed usage and cross-runtime
handoffs remain open. The desktop run exercised both Handoff and Open source in a split pane.
[Handoff behavior and acceptance](14-build-plan.md#handoff-button-behavior-and-acceptance) ·
[Native test](../app/src/ai/agent_sdk/driver/harness/acp/attended_tests.rs) ·
[Provider request checks](scripts/pi-acp-context.cjs)

The attended entry point gets its working directory from the visible terminal, binds its
AI controller to a new conversation, and opens the conversation view. It starts the
opt-in adapter directly over stdio. The unattended ACP runner uses a terminal driver,
a bridge, and server conversation registration. The hidden-child launcher still handles
delegated terminal processes. [Desktop implementation](../app/src/ai/agent_sdk/driver/harness/acp/attended.rs)

## Working agreements and later scope

- Keep docs current as work lands. Commit after every command that changes project
  files, push completed work to `origin/master` in `esaba12/warp-pi-desktop`, and verify the working tree.
  The `fork` remote points to `esaba12/warp-pi` for upstream pull requests. `upstream` points to `warpdotdev/warp`.
  Follow the repository’s targeted validation order. [Repository instructions](../AGENTS.md)
- Leave Codex signed in. The earlier logout request was withdrawn. Use the local
  fixture for this milestone. A live provider or billing route requires an explicit choice.
- The first dashboard target is two manually created agents with independent conversations
  and a shared, versioned project context. Native context delivery, session recovery,
  provider handoff and delegated children have separate acceptance criteria. Runtime
  selection remains open. [Workspace defaults](decisions/002-workspace-contract.md)
  · [Runtime decision](decisions/001-runtime.md) · [Roadmap](14-build-plan.md)
