# Subagent overview, ACP, and the Brief footer

Status: research and design plan, 2026-12-07. Code read: intron-rs `17e6bdd`
(`research/agent-overview-acp`). OpenCode read:
`/home/sshine/Projects/nursery/intron/opencode` at `045e9e3a23`.
External protocol docs read on 2026-12-07; URLs are in the appendix.

This is a plan, not an implementation. No product code or user configuration was
changed.

The plan answers three separate questions:

1. What would a subagent overview look like, and how should Down at the end of
   the composer open it?
1. Does ACP (`agentcommunicationprotocol.dev`) fit intron's in-process
   `SubagentHost`, or is it only for external agents?
1. How should the `turn-brief` footer move above the composer and wrap to at
   most three lines?

## Summary

- **There is no subagent overview UI in intron today.** promptui's pinned
  revision does contain an `AgentOverview` widget, but intron never imports or
  renders it. The older plan mentioned it as a future milestone; it was not
  built. `crates/intron-ui/src/lib.rs` only turns subagent events into
  one-line transcript notes (`SubagentNotes`, lines 91-111 and 2705-2718).
- **Build a small, purpose-built Subagent panel in the composer slot** rather
  than using `AgentOverview` as a popup. `AgentOverview` is an above-transcript
  summary/full-screen tree with per-agent `MessageList`s; it has no composer
  placement, no model/effort columns, a numeric `id`, and a four-state status
  enum. Its cell-by-cell rendering also conflicts with intron's wide-glyph
  rules.
- **Open the panel on Down only at the absolute visual end of the composer.**
  promptui already reports that boundary as `InputOutcome::Ignored` for Down
  (`TextInputState::vertical`), so intercepting the raw key before the editor
  is safe. Skip shell mode, history browsing, selections, and any visible
  command/model/effort/agent popup.
- **Data must be merged from three sources:** the session index for identity
  and history, the live manager for queued/running state and start time, and
  `AgentEvent::Subagent` for terminal transitions. The manager currently knows
  only "child handle exists" and "join is not finished"; it does not record
  model, effort, queue-vs-run state, or start time.
- **ACP does not fit `SubagentHost`.** ACP is an HTTP/REST agent-to-agent
  protocol, not an in-process child contract. Mapping it to `SubagentHost`
  would create two session models, lose intron's tool inheritance and local
  transcript, and require a poller for remote runs. ACP was merged into A2A
  and its repository was archived on 2025-08-27. If external-agent
  interoperability becomes a goal, evaluate A2A v1.0 instead. A local
  JSONL/Unix-socket transport is the cheaper path for cross-intron sessions.
- **The Brief should move above the composer panel and wrap in the UI, not in
  the plugin.** The plugin emits one long `Brief: ...` line on purpose; the UI
  currently truncates every slot line to one row. Moving all `footer` slots
  above the panel is layout-safe, but the three-line cap needs a decision:
  per registered slot, or for the whole region.

## 1. Subagent overview

### 1.1 What exists today

| Capability | Current code | Gap for an overview |
|---|---|---|
| Child identity and parent link | `SessionInfo.parent_id`, `agent`, `description`, timestamps in `crates/intron-core/src/session_index.rs:10-32`; `SessionHeader` mirrors them in `crates/intron-core/src/session.rs:14-33` | Good enough for labels and a tree; no model, effort, or status |
| Child creation | `SessionIndex::create_child` (`session_index.rs:77-103`), `SessionHeader::child` (`session.rs:55-69`), called from `SubagentManager::spawn` (`crates/intron-server/src/subagent.rs:392-428`) | `title` is the description, so the row label is available |
| Live manager state | `ChildHandle` only has `parent_session_id`, abort flags, and a join handle (`subagent.rs:38-46`); `SubagentManager` has `children` and `delivery_locks` (`:94-102`) | No description, agent, model, effort, depth, start time, or queued/running distinction |
| Running count | `SubagentManager::running` counts every unfinished join (`subagent.rs:148-158`); exposed as `subagentsRunning` in `Worker::state_json` (`crates/intron-server/src/lib.rs:1014-1019`) | Counts queued children as running; no list |
| Lifecycle events | `AgentEvent::Subagent { session_id, parent_session_id, description, state }` (`crates/intron-core/src/event.rs:89-98`), sent at spawn (`subagent.rs:629-634`) and at terminal state (`:578-583`) | No timestamp, model, effort, or current tool; "started" is emitted before the concurrency permit |
| TUI reaction | `SubagentNotes` only remembers the last state per child and prints one note (`crates/intron-ui/src/lib.rs:91-111`, `:2705-2718`) | No persistent rows, no selection, no actions |
| Child transcript | Written through `on_message` / `on_run_end` (`subagent.rs:476-498`) | Child message/tool events are deliberately not sent to the parent's broadcast (`:500-503`), so a live "current tool" column is not available |
| Child prompt | `child_prompt` puts the task in the system prompt (`subagent.rs:745-769`); `child_messages` starts empty (`:432-436`) | A separate agent is fixing the empty user message; overview preview depends on that fix |
| Session switching | One `Worker` owns one session; `--session` selects it at boot (`crates/intron/src/main.rs:49-51`); `intron attach` talks to a socket (`:526+`) | The TUI has no in-process session switch or attach view |
| Shell commands | `shell_running` is one bool (`lib.rs:142`); output lives in transcript `ShellBlock`s (`lib.rs:175`, `crates/intron-ui/src/shell_block.rs:39-67`) | No shell list/registry to populate a Shell tab |
| Terminals | Nothing | No PTY or terminal subsystem exists |

The prior plan said to use promptui's `AgentOverview` (`docs/plans/rate-limits-and-subagents.md:83`, `:1084-1104`). That was a reasonable sketch, but the implemented async subagent contract changed:

- children are removed from the manager when they finish (`subagent.rs:542`), so the manager is not a history store;
- terminal state arrives only as `AgentEvent::Subagent`;
- child events are not forwarded, so per-child message lists must be loaded from
  the child session file, not streamed into the widget;
- there is still no session list or job service, which the old plan already
  noted (`docs/plans/rate-limits-and-subagents.md:768-772`).

### 1.2 Proposed data model

Introduce a small, in-process snapshot type rather than widening the
`SubagentHost` trait with methods that external hosts cannot implement.

```rust
// intron-core/src/subagent.rs, or intron-server/src/subagent.rs if kept local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct SubagentInfo {
    pub session_id: String,
    pub parent_session_id: String,
    pub description: String,
    pub agent: String,
    pub model: String,
    pub effort: Option<String>,
    pub depth: u32,
    pub state: SubagentState,
    /// In-process only; index-only rows fall back to the ISO timestamps.
    pub started_at: Option<std::time::Instant>,
}
```

`SubagentManager` should keep the child metadata it already has at spawn time
and expose a snapshot:

```rust
impl SubagentManager {
    pub fn snapshot(&self) -> Vec<SubagentInfo>;
    pub fn cancel_subtree(&self, session_id: &str) -> usize;
}
```

`ChildHandle` gains `description`, `agent`, `model`, `effort`, `depth`, a
shared queue/running state, and a start instant. The background task sets the
state to `Running` immediately after `limiter.acquire` returns
(`subagent.rs:530-541`), so a child waiting for a permit is `Queued`, not
`Running`.

`Worker` gains the UI-facing accessors:

```rust
impl Worker {
    pub fn subagent_snapshot(&self) -> Vec<SubagentInfo>;
    pub fn session_children(&self, parent_id: &str) -> Vec<SessionInfo>;
    pub fn cancel_subagent(&self, session_id: &str) -> bool;
}
```

The session-index read must come from `Worker`'s locked `session_index`
(`crates/intron-server/src/lib.rs:76`), not a fresh `SessionIndex::load()`, so
the TUI cannot show a stale file while a child is being created. There is no
public accessor today.

#### Merge rule

For each row, key by `session_id`:

1. **Live** (`manager.snapshot()`): state is `Queued` or `Running`; use the
   manager's model/effort/depth/start time.
1. **Terminal in this TUI process**: the event tracker records `Completed`,
   `Failed`, or `Cancelled` and the arrival instant. This survives the manager
   removing the handle.
1. **Historical** (`session_children(root_id)`): row is `Unknown` unless the
   last `run_end` entry in the child session proves a terminal state. Read the
   child session only when the panel opens or the row is selected, not every
   frame.
1. **Nested**: the root manager receives events for every descendant with a
   `parent_session_id`; the index has the parent chain. Show a tree indented by
   depth, with the root session as the top row (optional; see questions).

Status mapping should be explicit and shared:

| Source | State |
|---|---|
| manager, no permit yet | `Queued` |
| manager, permit acquired | `Running` |
| `Subagent` event `started` | `Running` (manager snapshot wins if `Queued`) |
| `Subagent` event `completed` | `Completed` |
| `Subagent` event `cancelled` | `Cancelled` |
| `Subagent` event `error` | `Failed` |
| `run_end: done`, `hook`, `terminated`, `steering` | `Completed` |
| `run_end: limit`, `error`, `truncated` | `Failed` |
| `run_end: aborted` | `Cancelled` |
| no evidence | `Unknown` |

**Inconsistency to fix or document:** the manager's envelope mapping treats
every reason except `Error`, `Truncated`, and `Aborted` as `"completed"`
(`subagent.rs:570-574`), so a child that ran out of autonomy (`Limit`) is
reported as completed. The overview should use the `run_end` reason where it
has one, or the same mapping should be changed deliberately.

#### Model and effort

The child's effective model/effort is computed in
`child_model_and_effort` (`subagent.rs:725-743`), after the child session has
already been created. There is no field for it in `SessionInfo` or
`SessionHeader`, so historical rows cannot show it.

Two options:

- **Live only (smallest):** `ChildHandle` stores the resolved pair; rows from
  the index show `—`. No schema change.
- **Persistent (recommended if inactive rows matter):** compute the pair
  before `create_child`, store `model` and `effort` as optional fields on
  `SessionInfo` and `SessionHeader`, and write them when the child is created.
  Serde defaults keep old index files and transcripts readable. This is the
  same compatibility pattern already used for `parent_id`, `agent`, and
  `description`.

Do not add a `status` field to the index in the first slice. Status changes on
every run and would turn `SessionIndex::touch` into a hot write; terminal state
from `run_end` or the event tracker is enough for v1.

#### What is not available

- Current tool/activity: child `ToolExecutionStart/End` events go to the
  child's own mpsc channel, which is discarded (`subagent.rs:500-503`). Adding
  a live activity column means either a new child event channel or reading the
  child transcript on a timer. Do not fake it.
- Token counts: `RunOutcome` has no usage (`crates/intron-agent/src/lib.rs:37-42`);
  usage lives on individual messages. Defer tokens unless the outcome is
  extended.

### 1.3 Panel layout and rows

Use a purpose-built `SubagentPanel` in `intron-ui`, replacing the composer
panel while open. Keep the below-status row (spinner, path, session, context)
and the plugin slots; only the editable input and its statusline disappear.

```text
▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄
 Subagents                          2 running · 5 total        esc
 ● review parser          general · glm-5.3 · high      1m 24s  running
 ◐ write tests            general · inherit · medium       queued
 ✓ fix clippy             general · glm-5.3 · high           42s  done
 ↑↓ select   enter open   ^D cancel   ^A show inactive
▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀
```

- **Height:** one top edge, one header row, up to five content rows, one hint
  row, one bottom edge. Five is OpenCode's `maxHeight` for its subagent list
  (`subagents-tab.tsx:206`). Empty state is one row: `No active subagents`.
- **Rows:** status glyph, description (flex, truncate with `truncate_width`),
  agent label (muted), model, effort, elapsed, status word. The exact shrink
  order on narrow terminals: effort, then model, then agent, then status word;
  keep glyph, description, and elapsed. At `60x20`, only glyph, description,
  and elapsed should remain.
- **Sorting:** tree order by parent, with active (`Queued`/`Running`) before
  inactive siblings; within a group, newest start first. If the panel shows
  only direct children, drop the indent. Compare OpenCode's
  `sessionFamily` + `prefix` approach (`subagents-tab.tsx:43-70`).
- **Filter:** default `active` only, matching OpenCode's `subagents-filter`
  (`subagents-tab.tsx:40-42`, `:69`). `^A` toggles "show inactive". Counts in
  the header use the filtered list plus total; do not call
  `state_json["subagentsRunning"]`, which includes queued children.
- **Selection:** one highlighted row using `theme.element_bg`, accent text for
  the selected row. Mouse selection is optional; keyboard first.
- **No tokens or current tool in v1.** Both need data plumbing described
  above.

### 1.4 The Down gesture

Interpretation: pressing Down when the cursor is after the last character of
the composer text. This is not a glyph inserted into the text.

promptui already has the predicate and the boundary behaviour:

- `TextField::is_at_visual_end(&mut self, width)` returns true only on the last
  visual (wrapped) line and only when the cursor equals `end_position`
  (`~/.cargo/git/checkouts/promptui-*/e9741b1/crates/promptui-core/src/widgets/text_field.rs:566-568`).
- `TextInputState::vertical` returns `InputOutcome::Ignored` when Down is at
  that boundary (`.../text_input.rs:443-487`), so intercepting the key does not
  remove an existing editor action except a no-op.

Proposed condition, before `TextInputState::handle_with_clipboard`:

```rust
let opens_overview = key.code == KeyCode::Down
    && key.modifiers.is_empty()
    && !self.shell_mode
    && !self.input_state.is_browsing()
    && !self.input.has_selection()
    && self.input.is_at_visual_end(self.input_area.width);
```

Important routing details:

- Put the **open-panel** branch (`if overview_open { ... }`) after the quit
  modal but before `handle_overlay_key`. `handle_overlay_key` returns false for
  all Ctrl/Alt/Super chords (`lib.rs:1613-1627`), so `^D` and `^A` would
  otherwise never reach an open panel.
- Put the **Down-to-open** predicate after `handle_overlay_key`. A visible
  command popup, model/effort/agent picker, or argument completion must consume
  Down first; the current order in `handle_overlay_key`
  (`lib.rs:1629-1655`) does that. Opening the overview should still defensively
  close those overlays.
- Do not open while `input_state.is_browsing()`: Down is history-forward
  (`text_input.rs:443-453`) and must not be stolen.
- Do not open while a selection exists; Down should collapse/move the selection
  normally.
- Do not open in shell mode; a `!` command is not a prompt and Down at its end
  should stay a no-op.
- Empty composer: `is_at_visual_end` is true. Decide whether Down opens the
  empty-state panel or does nothing; see questions.
- Before the first draw `input_area.width` is 0. `is_at_visual_end(0)` is false
  in promptui (test at `text_field.rs:1900`), so Down will not open before the
  first frame. That is acceptable; no special case is needed.

Consuming the composer area:

- In `draw` (`lib.rs:705-833`), replace the `panel_height` constraint with
  `overview_height` when open. Keep the existing `[0] transcript`,
  `[1] panes`, `[3] below status`, footer and composer-slot chunks; only
  chunk 2 changes.
- Do not draw the input, cursor, composer gap, or composer statusline while
  open. Draw the panel's own header, rows, and hint line.
- The panel can grow upward over the transcript area via the layout (it pushes
  the transcript up), not as an overlay. This is the OpenCode behaviour: the
  panel takes the prompt's place and pushes the conversation.
- Clamp the panel height so at least three transcript rows remain. Ratatui's
  `Constraint::Min(3)` is already present (`lib.rs:732`); the overview height
  must be `min(desired, area.height.saturating_sub(3 + other_fixed_rows))`.
- Popups anchored at `panel_area.y` (`lib.rs:803-808`) will cover the panel
  bottom-up. Close the overview before opening any picker or command popup.

Key routing while open:

| Key | Action |
|---|---|
| `Esc` | Close the panel, restore the composer with its draft intact |
| `Up` / `Down` | Move selection; wrap or stop at ends (pick one; OpenCode wraps Down, closes on Up at first) |
| `Enter` | Open the selected child transcript preview (see 1.6) |
| `^D` | Cancel selected child, or its subtree (see 1.6) |
| `^A` | Toggle active/inactive filter |
| `PgUp` / `PgDn` | Scroll the list when it exceeds five rows |
| `^C` | Close the panel, do not abort the parent (OpenCode binds Ctrl+C to close its composer) |
| printable text | Close the panel and swallow the key; do not type into a hidden buffer |
| `q` | Optional close shortcut; do not add if it conflicts with future search |

The composer draft must survive opening and closing. Do not clear
`TextField`/`TextInputState`; only stop drawing it.

### 1.5 Does promptui's `AgentOverview` fit?

The pinned `promptui-core` revision
(`e9741b1fb1ab97516bc882f7be0c2c82fc60a441`, `Cargo.lock:4025-4027`) already
contains `widgets::agent_overview::AgentOverview`.

What it offers:

- `AgentEntry { id: u64, label, color, status, duration, input_tokens, output_tokens, activity, checked, depth }` (`agent_overview.rs:49-59`).
- `AgentStatus::{Active, Done, Error, Cancelled}` (imported from
  `agent_scope.rs`).
- `AgentOverview` with per-agent `MessageList` and `ScrollBox`
  (`agent_overview.rs:124-136`, `:158-170`).
- `OverviewMode::{Collapsed, Summary, Full}` and `cycle_mode`
  (`:231-243`); `required_height` (`:265-284`); `render_full_view`
  (`:286+`); `Focusable::handle_input` (`:552-600`).

Why it is not the composer panel:

- It is designed as an above-transcript summary or a full replacement of the
  message area. `required_height` returns 0 when there are fewer than two
  agents (`:265-267`), and `render` returns early in that case (`:610-614`).
  A panel that shows only children therefore needs a synthetic parent row or a
  wrapper.
- It has no fields for description vs agent, model, or effort. Stuffing them
  into `label`/`activity` loses the current activity and produces a misleading
  row.
- Its `id` is `u64`; intron session ids are strings. `checked_agents()` returns
  `Vec<u64>`, which we do not need and cannot map without a side table.
- It stores a `MessageList` and `ScrollBox` per agent and expects
  `push_agent_message`; intron does not broadcast child messages, so the widget
  would hold a second, stale transcript model.
- Its tree renderer writes cell-by-cell and truncates labels with
  `agent.label.len()` (byte length) before `chars().take(...)`
  (`agent_overview.rs:405-406`, `:828-829`). That is exactly the wide-glyph
  hazard AGENTS.md warns about.
- It owns its own focus/mode state, while intron's app has no focus stack and
  routes overlays manually.

**Verdict:** do not use `AgentOverview` as the composer popup. Build a small
`SubagentPanel` (list state + renderer, roughly 250-350 lines including tests)
and reuse `MessageList`/`ScrollBox` only for the preview. Revisit
`AgentOverview` if a future above-transcript tree view is wanted; it is a
reasonable widget for that different surface.

### 1.6 Actions: interrupt, preview, focus/attach

**Interrupt:** `^D` cancels the selected child when it is `Queued` or
`Running`. A child may have its own children; the parent abort path already
cancels a whole tree (`Worker::abort` -> `cancel_tree`,
`crates/intron-server/src/lib.rs:326-333`). For the overview, add
`SubagentManager::cancel_subtree(session_id)` that marks the selected child and
then its descendants, and expose it as `Worker::cancel_subagent`. A plain
`cancel(id)` only marks one handle (`subagent.rs:640-650`). Report a failed
cancel as a note, not a panic.

**Preview (recommended v1 "open"):** load
`Session::open(SessionIndex::path_for(&child_id))` and render the child's
`context_messages()` in a `MessageList` inside the panel, with
`ScrollBox` for scrolling. This is read-only and does not create a second
`Worker`. `Session::open` reads the append-only file
(`crates/intron-core/src/session.rs:234-260`); while the child is writing, a
partially flushed last line can make the open fail. Catch that and show
`transcript is being written; press r to retry` rather than losing the panel.

The preview depends on the child-message fix: today `child_prompt` puts the
task in the system prompt and `child_messages` is empty
(`subagent.rs:432-436`, `:745-769`), so a freshly spawned child transcript has
no user message. The separate fix should land first if preview is in the same
release.

**Full attach/switch:** not in v1. The TUI owns one `Worker` and one session at
a time; there is no in-process session switch. `session_focus`
(`crates/intron-tools/src/runtime.rs:334-360`) only changes the runtime's
project/session focus used by tools; it does not change what the TUI renders.
Starting a second `Worker` for a child would conflict with the parent manager's
open `Session` handle and the process-wide Scheme host. A future attach feature
is a separate design: read-only view first, then a single-writer handoff.

**Tabs:** do not add `Shell`/`Terminals` tabs in the first slice. Intron has no
shell registry (only a `shell_running` bool and transcript `ShellBlock`s) and no
PTY terminal subsystem. A Shell tab would be a list of past `!` blocks, not
live shells; a Terminals tab has no data source at all. OpenCode's
`Subagents | Shell | Scripts | Terminals` strip (`composer/index.tsx:83-117`,
`composer/tabs.ts:7`) imports infrastructure intron does not have. Reserve a
tab strip only if a real Shell tab is added later; with one tab, show just
`Subagents` like OpenCode's fallback header.

### 1.7 What must be built

| Layer | Change | Why |
|---|---|---|
| `intron-server` | `SubagentInfo` snapshot; metadata/state/start time in `ChildHandle`; `cancel_subtree`; `Worker::{subagent_snapshot, session_children, cancel_subagent}` | Overview needs live state and history; no public list today |
| `intron-core` | Optional `model`/`effort` on `SessionInfo` and `SessionHeader`; shared status mapping helper | Historical rows and consistent `Limit` handling |
| `intron-ui` | `SubagentPanel` state and renderer; Down predicate; overlay routing; preview loader | The actual UI |
| `intron-server/tests` | A new `subagents_overview.rs` binary (one Worker per binary) | Prove queued/running/terminal snapshots and cancel |
| `intron-ui` tests | Pure tests for the Down predicate, filtering, formatting, and row rendering | No second `Worker::new` in the UI test binary |

## 2. ACP assessment

### 2.1 What ACP is

The protocol at `agentcommunicationprotocol.dev` (IBM/BeeAI Agent Communication
Protocol) is an HTTP/REST interface for **agents**, not tools. The current
published spec is 0.2.0 (`/spec/agents-list`). Its core pieces:

- **Discovery:** `GET /agents` returns `AgentManifest` records: name,
  description, input/output MIME content types, metadata (tags, capabilities,
  domains, author, links, recommended models), and dynamic status. Offline
  discovery is proposed through `/.well-known/agent.yml` and container image
  labels; the docs explicitly say deployment/consumption instructions are not
  yet standardized (`core-concepts/agent-discovery.md`).
- **Runs:** `POST /runs` with `agent_name`, `input` messages, optional
  `session_id`, and `mode` (`sync`, `async`, `stream`). The run lifecycle is
  `created -> in-progress -> completed | failed | awaiting | cancelling -> cancelled` (`core-concepts/agent-run-lifecycle.md`). `GET /runs/{id}` polls,
  `POST /runs/{id}/cancel` cancels, `POST /runs/{id}` resumes an `awaiting` run.
- **Messages and artifacts:** a message has a role (`user`, `agent`, or
  `agent/{name}`) and ordered `parts`. A part has a MIME `content_type` and
  either `content`, `content_url`, or base64 encoding. A part with `name` is an
  **artifact**; citation and trajectory metadata are optional
  (`core-concepts/message-structure.md`).
- **Sessions:** stateful conversations use `session_id`; a session descriptor
  can contain `history` and `state` URLs for distributed sessions across
  servers (`core-concepts/stateful-agents.md`,
  `core-concepts/distributed-sessions.md`).
- **Security/deployment:** TLS, Basic/Bearer/JWT behind a reverse proxy;
  stateless HTTP scaling; OpenTelemetry; identity federation is future work
  (`core-concepts/production-grade.md`).
- **SDKs:** Python and TypeScript (`introduction/quickstart.md`, repo README).
  There is no Rust SDK for ACP.

**Status:** ACP was merged into A2A under the Linux Foundation. The BeeAI
announcement is dated 2025-08-25 and says the ACP team is winding down active
development and contributing to A2A
(`github.com/orgs/i-am-bee/discussions/5`). The `i-am-bee/acp` repository was
archived on 2025-08-27 and its README says "ACP is now part of A2A". The docs
remain online, but this is an archived specification.

**Name collision:** "ACP" also names a different Agent Client Protocol used by
editors. This plan means the IBM/BeeAI protocol at the URL given, not the editor
protocol.

### 2.2 Does it fit intron?

| Use | Fit | Reasoning |
|---|---|---|
| (a) In-process child agents (`SubagentHost`) | **No** | `SubagentHost` is a local spawn/cancel contract returning an intron session id (`crates/intron-core/src/subagent.rs:33-64`). ACP runs are remote HTTP resources with their own run ids, sessions, and auth. Mapping `spawn` to `POST /runs` would create a local child session with no local agent, no inherited tool registry, and no child transcript; the result would need a poller or webhook to call `deliver_background`. `cancel` maps to a remote cancel request, not an atomic the in-process agent loop checks. Depth/concurrency and permissions would be local fiction. |
| (b) External/remote agents | **Adapter only** | ACP is the right shape for delegating a whole task to another vendor's agent. But it should be a `remote_agent` tool (or a separate delegation feature), not a `SubagentHost`. It must surface that the remote agent has its own tools, no intron permission policy, no local transcript, and only text/artifact output. |
| (c) Cross-intron-instance communication | **No, overkill** | intron already speaks JSONL over a Unix socket: `intron serve` and `intron attach` (`crates/intron-server/src/serve.rs:85-175`, `crates/intron/src/main.rs:526+`). It supports `ping`, `get_state`, `get_messages`, `get_entries`, `get_models`, `list_sessions`, `prompt`, `steer`, `follow_up`, `abort`, `set_model`, and `eval`. A local socket plus filesystem permissions is cheaper and preserves local session semantics. ACP would add HTTP, auth, and a second session model for no local benefit. |

A concrete mismatch: ACP's `RunCreateRequest` has no standard fields for
intron's `cwd`, `project_id`, `depth`, model, or effort
(`spec/run-create.md`). Those would become non-standard metadata. Its output is
a list of messages/artifacts, not a stream of intron `AgentEvent`s with tool
calls. An `awaiting` run also needs a resume UI and state machine that intron
does not have. An adapter can translate after the fact, but it cannot preserve
the live tool/transcript experience intron has with local children.

### 2.3 MCP vs ACP vs A2A

| Protocol | Connects | Wire | What intron would use it for |
|---|---|---|---|
| MCP | A model/agent to tools and resources | JSON-RPC (stdio/HTTP) | External tools/resources; complements the in-process `ToolRegistry`. Not agent delegation. |
| ACP (IBM/BeeAI) | Agent to agent | REST/HTTP + SSE, messages/artifacts, runs, sessions | Archived; not recommended for new work. |
| A2A v1.0 | Independent agents | JSON-RPC, gRPC, or HTTP+JSON/REST; Agent Card, Task, Artifact | The current standard to evaluate for external agents. Has a Rust SDK (`a2a-rs`) and task/artifact semantics. |

MCP is not an alternative to ACP/A2A; it is the tool layer inside one agent.
ACP/A2A are for handing a task to another agent. intron's `subagent` is the
third thing: a local child agent with the same process, tools, and session
format.

### 2.4 Recommendation

Do **not** implement ACP in intron now.

- It does not fit the in-process `SubagentHost`.
- It is archived and merged into A2A; new code should target A2A if external
  interoperability is the goal.
- Cross-intron communication already has a cheaper transport in the Unix
  socket.
- The UI problem in this plan (seeing and interrupting local children) is
  solved entirely by the local manager/session index; ACP adds nothing to it.

If the maintainer wants to "test ACP" for learning or evaluation, keep it
outside product code:

1. Run the official Python echo agent with `uv`/`acp-sdk` from the quickstart.
1. Exercise `GET /agents`, `POST /runs` in `sync`, `async`, and `stream` modes,
   `GET /runs/{id}`, cancel, a session continuation, and one named artifact.
1. Record what maps cleanly and what does not. Do not add an ACP dependency to
   intron.

If external agents become a product goal, evaluate A2A v1.0 first and design a
`remote_agent` tool with explicit auth, cancellation, artifact handling, and a
clear warning that the remote agent does not use intron's tools or permission
policy. A future `SubagentHost` adapter could be considered only if the child
session remains a faithful mirror of the remote run; do not fake a local agent.

## 3. Brief footer layout

### 3.1 Current behaviour

`turn-brief.scm` registers the `footer` slot and returns one long line:

```scheme
(register-slot! "footer" "turn-brief" (lambda () ... "Brief: " brief))
```

The plugin caps the text at 400 characters and flattens newlines/tabs to spaces
(`brief-line` and `single-line` in
`~/.config/intron/plugins/turn-brief.scm`). The UI then:

- flattens every footer slot into one `Vec<String>` in the sampler
  (`crates/intron-ui/src/lib.rs:593-606`);
- computes height as `lines.len().min(6)` (`:837-839`);
- renders one row per line, prefixed with a space and truncated to the area
  width (`:841-856`).

So the brief is one row below the composer, clipped. This is independent of the
plugin's 400-character cap.

Current vertical order (`lib.rs:731-742`):

```text
transcript
panes
composer panel (input + statusline)
below status row (spinner/path/session/context)
footer slots          <-- Brief is here, one clipped row
composer slots
```

There is also a documentation drift: `docs/plugins.md:63` says `footer` is
"below the transcript" and `composer` is "above the prompt", and line 84 caps
both at six lines. In the implementation both are below the composer panel.
`examples/plugins/session-location.scm` even says "above the composer" while
registering `composer`. Fixing that drift is separate from the Brief, but it
affects the naming decision.

### 3.2 Options

**Option A: move the `footer` region above the composer panel.**

```text
transcript
panes
footer slots          <-- moved; Brief wraps here
composer panel
below status row
composer slots
```

- Pros: no plugin change; all footer plugins benefit; the Brief is directly
  above the input; the `footer` name still means "below the transcript"; the
  total fixed height is unchanged, only the order moves.
- Cons: `sessions-overview` (five rows) and any other footer plugin also move
  and can push the composer down; popups anchored at the panel top will cover
  the footer; the region name is now slightly misleading.

**Option B: add a new region (`above` or `brief`) and keep `footer` where it
is.**

- Pros: only the Brief moves; `sessions-overview` keeps its current place; the
  three-line cap can be specific to the new region; no semantic change to
  `footer`.
- Cons: requires a one-line change to `turn-brief.scm` (from `"footer"` to
  `"above"`), which this research task deliberately does not make; adds a third
  slot region to document and test; the user's config must change once.

**Option C: put the Brief inside the composer panel, immediately above the
input.**

- Pros: visually part of the composer; no new region; works with the existing
  footer registration if the app special-cases it.
- Cons: changes `composer_panel_height` and the input area; a variable-height
  brief makes the panel jump; popups anchored at the panel top cover it; it
  mixes a transcript summary into the editable surface. Not recommended.

### 3.3 Recommendation

- If the maintainer is willing to move all footer slots: **Option A**. It is
  layout-safe and requires no plugin edit. Keep the `footer` name for
  compatibility, and document that it is now "above the composer" rather than
  "below the composer". If a rename is wanted, accept `above-composer` as an
  alias while keeping `footer`.
- If only `turn-brief` should move: **Option B**. Add an `above` region with a
  three-row cap and change only the Brief registration. This avoids surprising
  `sessions-overview` users.

A hybrid is possible but not recommended: move `footer` above the panel and
add a separate capped `brief` region later. That creates two nearly identical
regions.

### 3.4 Exact layout and wrapping

For Option A, the change is a reorder in `draw` and a width-aware height:

```rust
let footer_rows = slot_rows(&self.footer_lines, area.width, SLOT_ROWS_PER_SLOT);
let footer_height = u16::try_from(footer_rows.len()).unwrap_or(u16::MAX).min(6);
let chunks = Layout::vertical([
    Constraint::Min(3),                 // transcript
    Constraint::Length(pane_height),    // Scheme panes
    Constraint::Length(footer_height),  // moved footer
    Constraint::Length(panel_height),   // composer
    Constraint::Length(1),              // below status
    Constraint::Length(composer_height),// composer slots
])
.split(area);
```

Render `footer_rows` into `chunks[2]`, the panel into `chunks[3]`, the below
status into `chunks[4]`, and the composer slots into `chunks[5]`. The panel's
`input_area`, `composer_status_area`, and `composer_gap_area` are derived from
`chunks[3]` exactly as today (`lib.rs:744-762`).

Wrapping helper (pure, so height and render cannot disagree):

```rust
const SLOT_ROWS_PER_SLOT: usize = 3;
const SLOT_ROWS_TOTAL: usize = 6;

/// Wrap each registered slot to the region width and cap it. A clipped final
/// row always ends in an ellipsis. The caller renders each row with one
/// leading space.
fn slot_rows(slots: &[(String, Vec<String>)], width: u16, cap: usize) -> Vec<String> {
    let inner = width.saturating_sub(2).max(1);
    let mut rows = Vec::new();
    for (_, lines) in slots {
        let mut wrapped_rows = Vec::new();
        for line in lines {
            for wrapped in wrap_line_strs(line, inner) {
                wrapped_rows.push(wrapped.to_string());
            }
        }
        let total = wrapped_rows.len();
        let keep = total.min(cap);
        for (index, mut row) in wrapped_rows.into_iter().take(keep).enumerate() {
            if index + 1 == keep && keep < total {
                // Reserve one cell for the ellipsis; truncate_width only adds
                // one when the row itself is wider than the budget.
                row = truncate_width(&row, inner.saturating_sub(1) as usize);
                if !row.ends_with('…') {
                    row.push('…');
                }
            }
            rows.push(row);
        }
    }
    rows.truncate(SLOT_ROWS_TOTAL);
    rows
}
```

The current `SchemeSnapshot.footer` is a flat `Vec<String>` (`lib.rs:3600`),
so this signature requires keeping each slot's `(name, lines)` pair. If that
change is too large for the first slice, use a whole-region variant that takes
`&[String]` and caps the flattened rows instead.

Use promptui's `wrap_line_strs` (already used by `activity.rs` and
`shell_block.rs`) so CJK/emoji width is handled by the same algorithm as the
rest of the UI. Render each row with `Paragraph` at `x + 1` and
`width - 2`; do not call `truncate_width` again on the row.

Cap semantics:

- **Per-slot (recommended if Option A):** three wrapped rows per registered
  slot, total still six. This requires keeping `(name, lines)` per slot instead
  of flattening in `SchemeSnapshot.footer` (`lib.rs:605`). `slot_rows` then
  takes `&[(String, Vec<String>)]`.
- **Whole region (simplest):** three wrapped rows total for the moved footer.
  The Brief works; `sessions-overview` loses two of its five rows.
- **No cap change:** wrap but keep the existing six-row region cap. The Brief
  can occupy up to six lines, not the requested three.

The requirement says "at most 3 lines"; that is a per-Brief cap, so per-slot is
the faithful reading. Confirm whether other footer slots share it.

### 3.5 Risks and edge cases

- **Popups cover the Brief.** Model/effort/agent pickers and command popups
  grow upward from `panel_area.y` (`lib.rs:803-823`). With the footer above the
  panel, they will cover the Brief. Acceptable; do not re-anchor popups unless
  the Brief must stay visible during selection.
- **Narrow terminals.** Three wrapped rows at 60 columns can show only a few
  words; still more than today's one clipped row. Use display-width wrapping,
  not character count.
- **Wide glyphs.** The existing `truncate_width` is display-width aware
  (`lib.rs:3340-3359`); use it for the ellipsis row instead of slicing bytes.
- **Dynamic height.** The composer shifts down when the brief appears at
  `run-end` and back up when it clears on `run-start`. This is already true of
  the footer's existence; wrapping makes it up to three rows. Do not reserve
  empty rows permanently.
- **Region cap.** The existing six-row cap is for the whole flattened region.
  Per-slot caps need the slot boundaries preserved. Do not silently cap
  `sessions-overview` to three unless the maintainer chooses whole-region.
- **Documentation drift.** If only `footer` moves, `composer` slots remain
  below the panel while `docs/plugins.md` says they are above. Either move
  `composer` too (a larger visual change) or fix the docs in the same change.
- **Plugin contract.** `register-slot!` accepts only `"footer"` and
  `"composer"` (`crates/intron-scheme/src/plugin.rs:476-500`). A new region
  needs a bridge change, docs, and a test; an alias needs a compatibility
  rule.

## 4. Phased implementation plan

### Phase 0: data plumbing (no visible UI)

- Add `SubagentInfo`/`SubagentState` and the manager snapshot; store
  description, agent, model, effort, depth, state, and start time in
  `ChildHandle`.
- Set `Running` after `limiter.acquire`; keep `Queued` before it.
- Add `Worker::{subagent_snapshot, session_children, cancel_subagent}`.
- Add optional `model`/`effort` to `SessionInfo` and `SessionHeader` if
  historical columns are in scope; otherwise document the `—` fallback.
- Add `SessionIndex::children(parent_id)` and a shared depth helper (the
  manager's `depth_of` at `subagent.rs:326-340` is private).
- Tests: a new `intron-server/tests/subagents_overview.rs` (one Worker per
  binary) proves queued, running, completed, failed, cancelled, metadata, and
  nested parent ids. `intron-core/tests/session_index.rs` proves the child
  filter and old-index compatibility.

### Phase 1: panel and Down gesture

- Add `SubagentPanel` state (`rows`, `selected`, `filter_active`,
  `preview: Option<...>`) to `App`.
- Add the open-panel branch before `handle_overlay_key` and the Down-to-open
  predicate after it, as described in 1.4.
- Replace the composer panel chunk with the overview chunk; draw header, rows,
  hints, and empty state.
- Add `^A`, `^D`, `Esc`, `Enter` handling (Enter can be a stub until Phase 2).
- Close all other overlays when opening; close the overview when opening one.
- Tests: pure `down_opens_overview` predicate for end/mid-text/wrapped/
  multi-line/selection/history/shell; row filter; status formatting; panel
  height clamp; key routing with a fake panel state. Do not boot a second
  `Worker` in the UI test binary.

### Phase 2: preview

- Load the selected child with `Session::open` on Enter; render in a
  `MessageList`/`ScrollBox`; `Esc` returns to the list; `r` retries a
  partially-written file.
- Gate the feature on the child-message fix. If the fix is not in the same
  release, show the preview but label it "transcript may not include the task".
- Tests: a fixture child session with user/assistant/tool messages; a
  malformed/partial last line returns the retry state, not a panic; preview
  scrolls without touching the parent transcript.

### Phase 3: inactive/history

- Merge index-only children into the panel; compute depth from the parent
  chain; read the last `run_end` entry for status.
- Default to active only; `^A` shows inactive. Sort active first, then
  `updated_at` descending.
- Cap the tracker (e.g. 64 rows) and trim oldest inactive rows.
- Tests: restart with only an index, an unfinished child (`Unknown`), a
  completed child (`run_end: done`), an aborted child (`run_end: aborted`),
  and a `limit` child (see the status inconsistency above).

### Phase 4: optional tabs/Shell

Only if the maintainer wants them:

- Add a shell registry (command, status, duration, block index) because
  `ShellBlock` fields are private and not indexed today
  (`crates/intron-ui/src/shell_block.rs:39-67`).
- A Shell tab lists `!` commands; `Enter` scrolls the transcript to the block.
- Do not add a Terminals tab until a PTY subsystem exists. Do not claim the
  OpenCode tab set is portable.

### Phase 5: ACP/A2A decision (no product code)

- If learning ACP: run the Python echo-agent spike described in 2.4 and write
  a short note with the observed mappings.
- If external agents are a goal: evaluate A2A v1.0 and the Rust SDK, then
  design a `remote_agent` tool. Do not start from `SubagentHost`.

### Test matrix

| Area | Test | Where |
|---|---|---|
| Manager snapshot | queued vs running; model/effort; depth; parent id | `intron-server/tests/subagents_overview.rs` |
| Terminal events | completed/failed/cancelled; manager removes handle; tracker keeps row | new server test + `intron-ui` unit |
| Cancel | `^D` on selected running child; subtree; queued child | `intron-server/tests/subagents_cancel.rs` extension |
| Index history | old index loads; children filter; model/effort defaults | `intron-core/tests/session_index.rs` |
| Down gesture | end, mid-text, wrapped, multi-line, history, selection, shell | `intron-ui` unit |
| Panel keys | Esc, Up/Down, Enter, ^D, ^A, ^C, printable | `intron-ui` unit |
| Layout | panel height clamp; footer ordering; wrap/ellipsis/wide glyph | `intron-ui` unit |
| Preview | fixture session; partial line; scroll | `intron-ui` unit |
| Visual | open panel at 120x40, 80x24, 60x20 | `just shot` / `just capture` |

### Visual checks

Use the `agentic-tui-capture-nix` skill. Capture with the mock provider and a
script that spawns at least one fast child, one slow child, and one failing
child, so the panel shows `running`, `queued`, `done`, and `failed`. Open the
PNGs and inspect:

- the panel replaces the composer without losing the transcript or the below
  status row;
- a long description truncates with `…`, not a clipped wide glyph;
- the selected row is distinguishable without relying on colour alone;
- the hint row is not clipped at 60 columns;
- the footer/Brief sits above the panel and does not overlap the top edge;
- the cursor is not drawn in a hidden composer.

Do not rely on a behaviour test alone; AGENTS.md is explicit that a passing
behaviour test can coexist with a broken screen.

## 5. Questions for the maintainer

1. **Scope of the tree:** direct children only, or the full descendant tree
   (default `subagentDepth` is 1)? Should the current session appear as the
   root row?
1. **Tabs:** is a single Subagents panel enough for v1, or do you want a
   `Shell` tab now? A `Terminals` tab has no PTY backend to list.
1. **Enter:** is a read-only child-transcript preview enough, or do you expect
   a real attach/session switch? Full attach needs a session-switching design
   the TUI does not have.
1. **Down boundary:** should Down open on an empty composer and on a composer
   with no children (empty state), or only when there is text and at least one
   child?
1. **Interrupt:** should `^D` cancel only the selected child or its whole
   subtree (matching parent abort)?
1. **History:** is the session index plus `run_end` enough for inactive rows,
   or may we persist `status`/`model`/`effort` on `SessionInfo`? Do you want
   pre-restart children shown at all?
1. **Brief scope:** move all `footer` slots above the composer, or only
   `turn-brief`? Rename the region or keep `footer` as an alias? Is the
   three-line cap per slot or for the whole region, and does it apply to
   `sessions-overview` too?
1. **ACP goal:** what does "test ACP" mean here: learn the protocol, consume an
   external ACP agent, expose intron as an agent, or cross-intron messaging?
   Given ACP is archived and merged into A2A, is an A2A v1.0 spike acceptable
   instead?

## Appendix: sources read

### intron-rs `17e6bdd`

- `crates/intron-core/src/subagent.rs:33-64` — `SubagentHost` contract.
- `crates/intron-core/src/session_index.rs:10-32`, `:77-103`, `:121-127` —
  `SessionInfo`, `create_child`, `list`.
- `crates/intron-core/src/session.rs:14-33`, `:55-69`, `:234-260`,
  `:346-360` — header/child fields, `Session::open`, context entries.
- `crates/intron-core/src/event.rs:89-98` — `AgentEvent::Subagent`.
- `crates/intron-core/src/agent.rs:5-42` — `RunEndReason`.
- `crates/intron-server/src/subagent.rs:38-46`, `:94-102`, `:124-158`,
  `:326-340`, `:354-638`, `:640-650`, `:725-779` — manager, handles,
  spawn/cancel, depth, model/effort, child prompt, envelope.
- `crates/intron-server/src/lib.rs:76`, `:302-312`, `:326-333`,
  `:997-1050` — session index lock, subscribe, abort tree, `state_json`.
- `crates/intron-server/src/serve.rs:85-175` — JSONL command surface.
- `crates/intron-tools/src/runtime.rs:21-63`, `:334-360` — runtime focus.
- `crates/intron-ui/src/lib.rs:91-111`, `:705-856`, `:1318-1475`,
  `:1602-1655`, `:2344-2375`, `:2705-2718`, `:3340-3359`,
  `:3371-3486` — notes, layout, keys, overlays, shell, subagent events,
  truncation, panes/status.
- `crates/intron-ui/src/shell_block.rs:39-67` — shell block storage.
- `crates/intron/src/main.rs:49-51`, `:526+` — session selection and attach.
- `crates/intron-scheme/src/plugin.rs:326-354`, `:476-500` — slot sampling and
  registration.
- `docs/plugins.md:63`, `:84` — slot documentation (currently drifted).
- `docs/plans/rate-limits-and-subagents.md:83`, `:768-772`, `:1084-1104` —
  prior overview intent.
- `Cargo.lock:4025-4027` — pinned promptui revision.

### promptui checkout (`e9741b1`)

`~/.cargo/git/checkouts/promptui-5bb897703c0df6ba/e9741b1/crates/promptui-core/src/`:

- `widgets/agent_overview.rs:49-59`, `:124-170`, `:231-284`, `:286+`,
  `:405-406`, `:552-600`, `:610-614`, `:828-829` — `AgentEntry`,
  `AgentOverview`, modes, height, render, focus, label truncation.
- `widgets/text_field.rs:566-568`, `:1900` — `is_at_visual_end`.
- `text_input.rs:443-487` — Down/Up boundary and history.
- `input.rs:91-141` — key mapping (Ctrl+A is `Input::CtrlA`; Ctrl+D is
  `Input::Unknown`).
- `widgets/popup.rs:64-84`, `:515+` — popup placement/rendering (list-only, not
  a panel).

### OpenCode checkout

`/home/sshine/Projects/nursery/intron/opencode/packages/tui/src/`:

- `routes/session/composer/subagents-tab.tsx:17-26`, `:43-70`, `:123-202`,
  `:204-263` — entries, active filter, keys, interrupt, layout.
- `routes/session/composer/tabs.ts:7`, `:36-43` — tab order and busy tab.
- `routes/session/composer/index.tsx:83-137` — tab strip and hints.
- `config/keybind.ts:139-141`, `:252-266` — `session.child.first` and composer
  actions.
- `component/prompt/index.tsx:1161-1180` — Down falls through to the subagent
  picker when the prompt is at its visual end.
- `feature-plugins/prompt/footer.tsx:76-82` — footer opens the subagent picker.

### External docs (accessed 2026-12-07)

- `https://agentcommunicationprotocol.dev/` — overview, update banner.
- `https://agentcommunicationprotocol.dev/spec/agents-list.md` — `/agents`,
  `AgentManifest`, version 0.2.0.
- `https://agentcommunicationprotocol.dev/spec/run-create.md` — `/runs`,
  `RunCreateRequest`, `Run`, events, message parts, artifacts.
- `https://agentcommunicationprotocol.dev/core-concepts/agent-run-lifecycle.md`
  — run states, sync/async/stream, cancel, await/resume.
- `https://agentcommunicationprotocol.dev/core-concepts/agent-manifest.md` —
  manifest fields and content types.
- `https://agentcommunicationprotocol.dev/core-concepts/agent-discovery.md` —
  online/offline/embedded discovery; deployment details not standardized.
- `https://agentcommunicationprotocol.dev/core-concepts/message-structure.md` —
  roles, parts, artifacts, content delivery.
- `https://agentcommunicationprotocol.dev/core-concepts/stateful-agents.md` —
  sessions and history.
- `https://agentcommunicationprotocol.dev/core-concepts/distributed-sessions.md`
  — session descriptors, history/state URLs.
- `https://agentcommunicationprotocol.dev/core-concepts/production-grade.md` —
  TLS/auth/OpenTelemetry/identity federation.
- `https://agentcommunicationprotocol.dev/integrations/mcp-adapter.md` — ACP
  agents exposed to MCP clients.
- `https://agentcommunicationprotocol.dev/about/mcp-and-a2a.md` — MCP vs ACP
  vs A2A.
- `https://github.com/orgs/i-am-bee/discussions/5` — ACP merges with A2A,
  2025-08-25.
- `https://github.com/i-am-bee/acp` — repository archived 2025-08-27.
- `https://a2a-protocol.org/latest/specification/` — A2A v1.0 data model,
  bindings, Agent Card, Task/Artifact, Rust SDK link.
