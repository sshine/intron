# Subagent overview, ACP, and transcript history

Status: revised research and design plan, 2026-12-07. Implemented in
`feat/subagent-overview`: direct-children list, preview, persisted child
model/effort, and a real session handoff with a session stack. The ACP
assessment and the transcript-history design remain design-only here. Code
read: intron-rs `17e6bdd` (`research/agent-overview-acp`). OpenCode read:
`/home/sshine/Projects/nursery/intron/opencode` at `045e9e3a23`.
External protocol docs read on 2026-12-07; URLs are in the appendix.

This plan predates the implementation. Where it says a full switch is "not in
v1", the maintainer decision overrides it; the landed switch is a
`Worker::attach_session` handoff, not `session_focus`.

Maintainer decisions folded into this revision:

- The overview is a minimal single direct-children list. No `Shell` or
  `Terminals` tabs, and the current session is not a root row.
- Down opens at the visual end even on an empty composer or with no children;
  the empty state is explicit. `^D` interrupts the child and its subtree.
- Overview actions are interrupt, preview, full session switch, and show
  inactive. Preview comes first; full switch is a second stage and is tested
  successively. Broken historical children are left untouched.
- Full switch is same-cwd/same-project and uses the child's persisted
  model/effort when present, otherwise inherits. The return gesture is
  `Alt+Left`/`/parent` over a `{ session, selection }` stack.
- The in-process `SubagentHost` stays. ACP is not a replacement. ACP is
  archived and merged into A2A; evaluate A2A only if external or cross-host
  agents become a goal.
- The Brief is not a footer above the composer. It becomes a persisted
  transcript history element that scrolls with the messages. The wiring is
  generic for plugins that append history objects; it is not specialized to
  `turn-brief`. `history/append!` is `Init`/`Plugin` only.
- Message-plus-note replay is required; notes-only is not enough. Persist
  optional model/effort on sessions, derive status from `run_end`, and show
  `—` only when truly unknown.

The plan answers three separate questions:

1. What would a subagent overview look like, and how should Down at the end of
   the composer open it?
1. Does ACP (`agentcommunicationprotocol.dev`) fit intron's in-process
   `SubagentHost`, or is it only for external agents?
1. How should the Brief become a persisted transcript history entry that
   wraps to at most three rows and replays on resume, with generic plugin
   wiring?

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
- **ACP stays out of `SubagentHost`.** The maintainer accepted the research:
  ACP is an HTTP/REST agent-to-agent protocol, archived and merged into A2A.
  The in-process `SubagentHost` is the right contract for intron's children.
  Evaluate A2A v1.0 only if external or cross-host agents become a goal; a
  local JSONL/Unix-socket transport is cheaper for cross-intron sessions.
- **The Brief becomes a transcript history entry.** Append a generic `note`
  entry to the session JSONL, render it through a placeholder block and a
  custom `HistoryBlock` (the same ordering pattern as activities and shell
  blocks), and replay it with the rest of the transcript. The plugin bridge
  appends generic title/body objects; it does not know about `turn-brief`.
  The current `footer` slot remains for other plugins and the user's config is
  not edited.

## 1. Subagent overview

### 1.1 What exists today

| Capability | Current code | Gap for an overview |
|---|---|---|
| Child identity and parent link | `SessionInfo.parent_id`, `agent`, `description`, timestamps in `crates/intron-core/src/session_index.rs:10-32`; `SessionHeader` mirrors them in `crates/intron-core/src/session.rs:14-33` | Good enough for labels and a flat direct-children list; no model, effort, or status |
| Child creation | `SessionIndex::create_child` (`session_index.rs:77-103`), `SessionHeader::child` (`session.rs:55-69`), called from `SubagentManager::spawn` (`crates/intron-server/src/subagent.rs:392-428`) | `title` is the description, so the row label is available |
| Live manager state | `ChildHandle` only has `parent_session_id`, abort flags, and a join handle (`subagent.rs:38-46`); `SubagentManager` has `children` and `delivery_locks` (`:94-102`) | No description, agent, model, effort, depth, start time, or queued/running distinction |
| Running count | `SubagentManager::running` counts every unfinished join (`subagent.rs:148-158`); exposed as `subagentsRunning` in `Worker::state_json` (`crates/intron-server/src/lib.rs:1014-1019`) | Counts queued children as running; no list |
| Lifecycle events | `AgentEvent::Subagent { session_id, parent_session_id, description, state }` (`crates/intron-core/src/event.rs:89-98`), sent at spawn (`subagent.rs:629-634`) and at terminal state (`:578-583`) | No timestamp, model, effort, or current tool; "started" is emitted before the concurrency permit |
| TUI reaction | `SubagentNotes` only remembers the last state per child and prints one note (`crates/intron-ui/src/lib.rs:91-111`, `:2705-2718`) | No persistent rows, no selection, no actions |
| Child transcript | Written through `on_message` / `on_run_end` (`subagent.rs:476-498`) | Child message/tool events are deliberately not sent to the parent's broadcast (`:500-503`), so a live "current tool" column is not available |
| Child prompt | At this worktree's `17e6bdd`, `child_prompt` still puts the task in the system prompt (`subagent.rs:745-769`) and `child_messages` starts empty (`:432-436`) | AGENTS.md now specifies the task is the child's first user message (a resumed child gets the follow-up as a new user message), because a provider rejects a context with no user/assistant message. The separate fix is expected to land; preview and replay assume it, so verify the fix is present before relying on a fresh child transcript |
| Session switching | One `Worker` owns one session; `--session` selects it at boot (`crates/intron/src/main.rs:49-51`); `intron attach` talks to a socket (`:526+`) | The TUI has no in-process session switch or attach view |
| Shell commands | `shell_running` is one bool (`lib.rs:142`); output lives in transcript `ShellBlock`s (`lib.rs:175`, `crates/intron-ui/src/shell_block.rs:39-67`) | No shell list/registry; this is why there is no Shell tab |
| Terminals | Nothing | No PTY or terminal subsystem exists |

The prior plan said to use promptui's `AgentOverview` (`docs/plans/rate-limits-and-subagents.md:83`, `:1084-1104`). That was a reasonable sketch, but the implemented async subagent contract changed:

- children are removed from the manager when they finish (`subagent.rs:542`), so the manager is not a history store;
- terminal state arrives only as `AgentEvent::Subagent`;
- child events are not forwarded, so per-child message lists must be loaded from
  the child session file, not streamed into the widget;
- there is still no session list or job service, which the old plan already
  noted (`docs/plans/rate-limits-and-subagents.md:768-772`).

The maintainer's decision is a minimal single list, not the old plan's
tabbed/full-screen `AgentOverview` surface. `Shell` and `Terminals` tabs are
explicitly out of scope: intron has no shell registry or PTY terminal
subsystem, so those tabs would import infrastructure that does not exist.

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
1. **Direct only**: the panel lists children whose `parent_session_id` is the
   current session. Deeper descendants still reach the manager's event stream
   and snapshot, but they are not rows in this panel, and the current session
   is not a root row. The tracker may keep them keyed by id; the view filters
   them out.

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

#### Model, effort, and status

The child's effective model/effort is computed in
`child_model_and_effort` (`subagent.rs:725-743`), after the child session has
already been created. There is no field for it in `SessionInfo` or
`SessionHeader`, so historical rows cannot show it.

The decision is persistent:

- Compute the pair before `create_child` where possible.
- Add optional `model` and `effort` fields to `SessionInfo` and
  `SessionHeader`, and write them when a session is created or when its
  selection changes. `model` is the full `<provider>/<model>` id; `effort` is
  the effective level or `None`.
- Serde defaults keep old index files and transcripts readable. This is the
  same compatibility pattern already used for `parent_id`, `agent`, and
  `description`.
- A row shows `—` only when both live and persisted evidence are missing. Do
  not guess a model from the current global setting.
- Status is not persisted as a separate index field. It is derived from
  `run_end` as in the table above; a missing/unreadable transcript is
  `Unknown`, not a fabricated `Completed`. This keeps `SessionIndex::touch`
  from becoming a hot status write.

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
panel while open. It is one list: no tab strip, no `Shell`, no `Terminals`.
Keep the below-status row (spinner, path, session, context) and the plugin
slots; only the editable input and its statusline disappear.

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
- **Sorting:** direct children only, with active (`Queued`/`Running`) before
  inactive; within a group, newest start first. No tree indent and no current
  session root row. Deeper descendants are not rows. Compare OpenCode's
  `sessionFamily` only as prior art, not as the intron scope.
- **Filter:** default `active` only, matching OpenCode's `subagents-filter`
  (`subagents-tab.tsx:40-42`, `:69`). `^A` toggles "show inactive". Counts in
  the header use the filtered list plus total; do not call
  `state_json["subagentsRunning"]`, which includes queued children.
- **Selection:** one highlighted row using `theme.element_bg`, accent text for
  the selected row. Mouse selection is optional; keyboard first.
- **Actions:** `^D` interrupt the selected child and its subtree, `Enter`
  preview, `^A` show inactive. Full session switch is a second-stage action
  inside the preview (`s`), not a separate list key, so the preview path is
  exercised first.
- **Broken historical children are left untouched.** A row whose session file
  is missing or unreadable is shown as `Unknown`; preview and switch are
  disabled. Do not repair, rewrite, or synthesize a missing transcript.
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
- Empty composer: `is_at_visual_end` is true, so Down opens the panel. This is
  the same boundary gesture as a non-empty composer, and the panel shows its
  `No active subagents` empty state. Do not add a content-length condition.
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
| `Esc` | In the list, close the panel and restore the composer draft. In the preview, return to the list |
| `Up` / `Down` | Move selection; wrap or stop at ends (pick one; OpenCode wraps Down, closes on Up at first) |
| `Enter` | Open the selected child transcript preview (see 1.6) |
| `s` (preview) | Full-switch the TUI to the idle child session (second stage; see 1.7) |
| `^D` | Cancel selected child and its subtree (see 1.6) |
| `^A` | Toggle active/inactive filter |
| `PgUp` / `PgDn` | Scroll the list or preview when it exceeds the panel |
| `^C` | Close the panel or return from preview, do not abort the parent (OpenCode binds Ctrl+C to close its composer) |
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

### 1.6 Actions: interrupt and preview

**Interrupt:** `^D` cancels the selected child when it is `Queued` or
`Running`. A child may have its own children; the parent abort path already
cancels a whole tree (`Worker::abort` -> `cancel_tree`,
`crates/intron-server/src/lib.rs:326-333`). For the overview, add
`SubagentManager::cancel_subtree(session_id)` that marks the selected child and
then its descendants, and expose it as `Worker::cancel_subagent`. A plain
`cancel(id)` only marks one handle (`subagent.rs:640-650`). Report a failed
cancel as a note, not a panic. The default is child plus subtree, matching the
parent-abort semantics.

**Preview (first stage):** load the child session read-only and render its
messages in a `MessageList` inside the panel, with `ScrollBox` for scrolling.
This does not create a second `Worker` and must not open the append writer.

There is a trap in the current API: `Session::open` opens the JSONL file in
append mode (`crates/intron-core/src/session.rs:234-260`), so using it for a
preview would create a second writer. Add `Session::open_read_only` (or a
reader that returns entries/header without a `writer`) and use that for
preview. `Session::open` remains the attach path, where replacing the current
session is deliberate.

`Session::open` skips malformed body lines with a `tracing::warn`
(`session.rs:257-269`), so a partially flushed last line does not fail the
whole read. A header parse failure still fails. Show a broken/missing
transcript as unavailable; do not repair it. While a child is writing, the
preview is a snapshot; a note such as `transcript is being written; press r to retry` is enough.

The preview depends on the child-message fix. AGENTS.md now specifies the task
is the child's first user message, because a provider rejects a context with no
user or assistant message; the worktree's current `17e6bdd` code still has the
old `child_prompt`/empty `child_messages` path. Verify the fix is merged before
relying on a fresh child preview.

**Full switch (second stage)** is designed separately in 1.7. It is not part of
the preview release; preview is implemented and tested first, then switch is
added and tested successively.

### 1.7 Full session switch

This is the minimal in-place design for switching the TUI to an idle child
session and back. It is deliberately narrower than "open any session".
`WorkerOptions.session_id` selects the session at boot
(`crates/intron-server/src/lib.rs:45-53`); `attach_session` changes it without
constructing a second `Worker`.

#### What can be replaced in place

`Worker` is a handle over `Arc<Inner>`. The root session is
`Inner.session: Arc<Mutex<Session>>` (`crates/intron-server/src/lib.rs:75`);
clones of that `Arc` exist in the running agent's `on_message`/`on_run_end`
closures (`lib.rs:554-572`). Replacing the `Session` *contents* through the
existing `Arc` is therefore safe only when no run is active. Replacing the
`Arc` itself would leave old closures writing to the old session, and a second
`Session::open` would create a second append writer.

The handoff is:

```rust
impl Worker {
    /// Replace the current session with an idle child, in place.
    pub fn attach_session(&self, session_id: &str) -> Result<()>;
}
```

Preconditions, checked before touching anything:

1. `!self.is_busy()`; no run owns the session.
1. No child is running, queued, or still finishing delivery. A running child
   has its own writer; a sibling completion could also try to deliver a
   background result while the TUI is elsewhere. This is the single-writer
   rule. The selected child may be completed/idle. Note that
   `SubagentManager::running()` is not sufficient by itself: the manager
   removes the handle at `subagent.rs:542` *before* it clears scopes, emits the
   terminal event, and delivers the background result (`:542-615`). Add a
   quiescence check (or keep a task guard/counter until the task returns) and
   wait for it before swapping.
1. The selected session exists in `SessionIndex` and its file opens with a
   clean tail. `Session::open` skips malformed body lines and then opens an
   append writer at EOF (`session.rs:254-267`), so a truncated last line could
   be concatenated by the next append. Attach should use an append-open that
   refuses a malformed tail; preview uses `open_read_only` and may skip it.
   Broken historical children are left untouched, not repaired.
1. The session's `cwd` and `project_id` equal the current worker's. Child
   sessions inherit both, so this is true for this feature; arbitrary
   cross-project attachment is out of scope because `Inner.cwd` and
   `Inner.project_id` are immutable (`lib.rs:78-79`).
1. No steering/follow-up messages are queued; the abort flags are reset.
1. `App` additionally requires `!shell_running`; the worker does not own the
   UI's shell flag. The switch action is refused while a `!` command runs.

The swap:

```rust
let mut next = Session::open(SessionIndex::path_for(session_id))?; // append writer
// Validate header cwd/project and leaf.
let mut current = self.inner.session.lock()?;
*current = next;
// Update the process-wide context that reads the session identity:
// - HostState.session_id, cwd, project_id (new setter)
// - RuntimeState.focus.session_id (project stays)
// - prompt project_context (or build it dynamically)
// - Inner.project_id / cwd stay, because they must match.
```

`App` should call `attach_session` off the event loop (a `spawn_blocking` or a
small mpsc request/response task) because `Session::open` reads and parses the
whole JSONL file. Only reset the UI after the worker reports success.

`Worker::session_id`, `session_file`, `state_json`, and the tool context all
read the current session dynamically, so they follow the swap. `Inner.prompt`
currently bakes `session: {session_id}` in at boot (`lib.rs:206-213`); move that
section into `build_prompt` or update it during attach. `HostState` has no
setter for `session_id`, `cwd`, or `project_id` (`crates/intron-scheme/src/host.rs:43-48`);
add one and hold the Scheme lock only for the writes. Do not clear `Agent`
scopes on switch: registrations are process-wide and a switch is not an
isolation boundary. A child's `Agent(child)` scope was already cleared when its
run ended; the parent's registrations must survive a round trip.

`session_focus` is not a substitute. It only changes the runtime focus used by
tools (`crates/intron-tools/src/runtime.rs:334-360`); it does not replace the
`Session`, the Scheme host session id, or the rendered transcript.

#### What `App` must reset

After `attach_session` succeeds, the TUI must not keep any block or pointer
addressed to the old session. `App` owns one `MessageList`, activity map,
markdown masks, activity click areas, shell blocks, selection/snapshot, and
status values. Reset:

| State | Action |
|---|---|
| `messages` | New empty `MessageList`, then replay the new session's entries |
| `activities`, `markdown_masks`, `activity_areas`, `shell_blocks` | Clear |
| `history_blocks` (new, see 3) | Clear, then replay |
| `current_activity`, `thought_block`, `turn_prose`, `thought_text`, `thought_started`, `tool_items` | Reset to idle |
| `assistant_index`, `assistant_text`, `assistant_width`, `assistant_dirty` | Reset |
| `scroll`, `scroll_accumulator` | Reset to bottom/follow |
| `selection`, `transcript_snapshot`, `last_click` | Cancel/clear |
| `input` | Clear the draft; keep user history/kill ring unless per-session drafts are added |
| `input_state.history` | Keep: it is user-level, not session-level |
| `busy`, `shell_running`, `shell_mode` | Must already be idle/false; set `busy=false`, `activity="ready"` |
| `spinner_started` | Reset only when a run starts |
| `model_picker`, `effort_picker`, `agent_picker`, `argument_completion`, `command_popup`, `overview` | Close |
| `session_id`, `cwd`, `context_tokens`, `context_window` | Read from the new `Worker`/session; reset tokens to 0 |
| `model`, `effort`, `agent` | Refresh from `Worker`: target persisted selection when present, otherwise inherited; `agent` is still the global label |
| `scheme_generation`, `scheme_status`, `footer_lines`, `composer_lines` | Let the next sampler refresh them |
| `flash`, `pending_title`, `quit_modal` | Clear |
| `clear_screen` | Set true to repaint from scratch |

`App.events` stays subscribed. The broadcast sender is process-wide; after an
idle-only switch there should be no old run events, but drain `try_recv` before
the reset and ignore subagent events whose `parent_session_id` is not the new
current session. Do not resubscribe: that would lose events for the new session.

The composer draft is the one user-visible state that needs a decision. The
minimal choice is to clear it (the draft belonged to the old session), keep the
global input history, and note that per-session drafts are future work. The
overview closes on switch so it cannot point at the old root.

#### Switching back

Keep a small `session_stack: Vec<SessionStackEntry>` in `App`, where the entry
carries the session id and the `ModelSelection` captured before leaving (see
the model section below). Attaching to a child pushes the current entry;
attaching to the parent pops it. Add a way back that does not overload typing:

- `Alt+Left` / `/parent`: pop and attach the previous session when idle.
- In the child, the overview lists the child's own children, not the parent;
  the back action is the stack, not `session_focus`.

The parent session is reopened with `Session::open`; its append writer is
recreated. The parent transcript is replayed from its JSONL. A run started in
the child must finish before switching back (precondition 1).

#### Model, provider, and effort

`Settings.model`, `provider`, and effort are global today
(`crates/intron-core/src/settings.rs`; `Inner.settings`), but the decision is
that a switch uses the target session's persisted model/effort when present,
otherwise inherits the current selection.

Add optional `model` and `effort` to `SessionHeader`/`SessionInfo` (see 1.2).
`model` is the full `<provider>/<model>` id, so the provider is recoverable
with `ModelSelection::resolve`. The attach path:

1. Read the target header/index. If `model` is present, resolve the provider and
   model; use the stored `effort` when the model advertises it, otherwise let
   the existing effort resolver choose. If `model` is absent, keep the current
   selection (the "inherit" default).
1. Apply the selection as a runtime-only session selection. Do not call the
   persisting `install_selection` path (`crates/intron-server/src/lib.rs:941-979`)
   because attaching to a child must not overwrite the user's global
   `settings.json`. Add a non-persisting variant or a
   `session_selection: RwLock<Option<ModelSelection>>` that `model()`,
   `provider_name()`, `effort()`, and `selection()` prefer while attached.
1. If the provider name changes, build/install that provider in the live
   provider slot; do not write the choice to disk. Refresh the context window.
1. On switch back, use the parent's persisted selection if present; otherwise
   restore the `ModelSelection` captured in the `App` stack entry for the
   session being left.

`App.session_stack` therefore stores `{ session_id, selection }`, not just an
id. Switching to a child captures the current selection; switching back pops it
and applies the parent's persisted selection or the captured fallback. This is
why the stack is not merely a breadcrumb.

Write the header selection when a session is created: reorder `Worker::new` so
the model selection is resolved before `Session::create`, or update the header
before the first message. For children, compute the pair before
`SessionIndex::create_child`. Old sessions without these fields inherit on
attach and show `—` in the overview until they are used with a selection; do
not invent a historical model.

#### Why not start a second `Worker`

A second `Worker` for the child would boot a second Scheme kernel, but the
Scheme host is process-wide (`SchemeKernel::boot` calls `install` and rejects a
second host, `crates/intron-scheme/src/kernel.rs:82-101`), and the child's
`Session` already has a writer in the parent manager. A second `Worker` is not
a safe or cheap attach mechanism.

#### Tests for the staged switch

1. Preview only: open, scroll, Esc back; no session id change.
1. Switch to an idle completed child; assert `Worker::session_id` and
   `state_json()["sessionId"]` change; the child file is appended by the next
   prompt, not the parent file.
1. Switch back; assert the parent file is appended and the child file is not.
1. Switch to a child with persisted model/effort; assert `Worker::model`,
   `effort`, and `state_json()` reflect them, and switching back restores the
   parent's selection.
1. Switch to a child without persisted fields; assert it inherits the current
   selection.
1. Reject a switch while the selected child is running.
1. Reject a switch while a sibling child is running (single writer).
1. Reject a different cwd/project session.
1. Assert `(host/session-id)` changes and returns after switching back.
1. Assert popups, activities, selection, and old transcript blocks are gone
   after the reset, and the replayed transcript is in JSONL order.
1. Run 1-3 successively in one test binary; do not test full switch before
   preview is green.

### 1.8 What must be built

| Layer | Change | Why |
|---|---|---|
| `intron-server` | `SubagentInfo` snapshot; metadata/state/start time in `ChildHandle`; `cancel_subtree`; `Worker::{subagent_snapshot, session_children, cancel_subagent}`; `Worker::attach_session` | Overview and full switch need live state and a safe session handoff; no public list or attach today |
| `intron-core` | `Session::open_read_only`; optional `model`/`effort` on `SessionInfo` and `SessionHeader`; shared status mapping helper; generic `note` entry constructor | Preview must not open an append writer; persisted historical/attach selection and consistent `Limit` handling; history persistence |
| `intron-scheme` | `set_session_context`/host session-id setter; generic `history/append!` bridge; docs | Full switch updates `(host/session-id)` and `host/cwd`; plugins append history generically |
| `intron-ui` | `SubagentPanel` state and renderer; Down predicate; overlay routing; preview loader; full-switch reset; generic `HistoryBlock` and transcript replay | The actual UI and history surface |
| `intron-server/tests` | A new `subagents_overview.rs` binary (one Worker per binary) for snapshot/attach; history bridge tests | Prove queued/running/terminal snapshots, attach preconditions, JSONL append |
| `intron-ui` tests | Pure tests for the Down predicate, filtering, formatting, row rendering, history wrapping, replay | No second `Worker::new` in the UI test binary |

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

The maintainer's decision: keep the in-process `SubagentHost`. ACP is not a
replacement for it.

| Use | Fit | Reasoning |
|---|---|---|
| (a) In-process child agents (`SubagentHost`) | **No; keep the local host** | `SubagentHost` is a local spawn/cancel contract returning an intron session id (`crates/intron-core/src/subagent.rs:33-64`). ACP runs are remote HTTP resources with their own run ids, sessions, and auth. Mapping `spawn` to `POST /runs` would create a local child session with no local agent, no inherited tool registry, and no child transcript; the result would need a poller or webhook to call `deliver_background`. `cancel` maps to a remote cancel request, not an atomic the in-process agent loop checks. Depth/concurrency and permissions would be local fiction. |
| (b) External/remote agents | **Only if it becomes a goal** | ACP is the right shape for delegating a whole task to another vendor's agent. If this becomes a product goal, it should be a `remote_agent` tool (or a separate delegation feature), not a `SubagentHost`. It must surface that the remote agent has its own tools, no intron permission policy, no local transcript, and only text/artifact output. |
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

Do **not** implement ACP in intron now. Keep the in-process `SubagentHost`;
there is no "replace it with ACP" option.

- It does not fit the in-process `SubagentHost`.
- It is archived and merged into A2A; new code should target A2A only if
  external or cross-host agents become a goal.
- Cross-intron communication already has a cheaper transport in the Unix
  socket.
- The UI problem in this plan (seeing and interrupting local children) is
  solved entirely by the local manager/session index; ACP adds nothing to it.

If learning ACP still has value, keep it outside product code:

1. Run the official Python echo agent with `uv`/`acp-sdk` from the quickstart.
1. Exercise `GET /agents`, `POST /runs` in `sync`, `async`, and `stream` modes,
   `GET /runs/{id}`, cancel, a session continuation, and one named artifact.
1. Record what maps cleanly and what does not. Do not add an ACP dependency to
   intron.

If external or cross-host agents become a product goal, evaluate A2A v1.0
first and design a separate `remote_agent` tool with explicit auth,
cancellation, artifact handling, and a clear warning that the remote agent does
not use intron's tools or permission policy. Do not replace `SubagentHost` with
a remote protocol or fake a local child from a remote run.

## 3. Brief as transcript history

### 3.1 Current behaviour and the missing replay path

`turn-brief.scm` registers the `footer` slot and returns one long line:

```scheme
(register-slot! "footer" "turn-brief" (lambda () ... "Brief: " brief))
```

The plugin caps the text at 400 characters and flattens newlines/tabs to spaces
(`brief-line` and `single-line` in
`~/.config/intron/plugins/turn-brief.scm`). The UI flattens every footer slot
into one `Vec<String>` in the sampler (`crates/intron-ui/src/lib.rs:593-606`),
computes height as `lines.len().min(6)` (`:837-839`), and renders one truncated
row per line (`:841-856`). The Brief is therefore one clipped row below the
composer.

The maintainer's decision changes the target: the Brief is not a footer. It is
a persisted history element in the transcript, so it scrolls out of view with
the messages and comes back on resume.

There is a second, larger finding. **The TUI does not replay a session at all
today.** `App::new` creates an empty `MessageList`
(`crates/intron-ui/src/lib.rs:295`), and `Worker::messages()` is used only by
the `/recap` command (`:2493-2512`). `Session::context_messages` filters to
`kind == "message"` for the model (`crates/intron-core/src/session.rs:346-352`),
but nothing maps `Session::path_entries()` into TUI blocks. A note-only replay
would therefore look like a floating Brief without the conversation it
summarizes. The history feature needs a generic transcript replay path, or at
minimum replay of all message and note entries in JSONL order, not just the
new note kind.

### 3.2 Target design

Add a generic **history note** entry and a generic **history block** in the
transcript. The app has no knowledge of `turn-brief`; any plugin can append a
title/body object.

```text
User  ...
Assistant  ...
Brief  The parser test now covers the empty-input case...   (up to 3 rows)
Assistant  ...
```

The entry is append-only in the session JSONL. It is not a `Message`, so it
never enters `Session::context_messages` or the provider context. It is an
ordered transcript object, not a slot and not a status item.

### 3.3 Session entry shape

Reuse the existing flexible `Entry` fields rather than adding a large new
schema. `Entry` already has `kind`, `summary`, `detail`, `key`, and an `extra`
map (`crates/intron-core/src/session.rs:72-101`). Add a constructor:

```rust
impl Entry {
    pub fn note(
        id: impl Into<String>,
        parent_id: Option<String>,
        title: impl Into<String>,
        text: impl Into<String>,
        source: impl Into<String>,
    ) -> Self;
}
```

The persisted line is:

```json
{
  "id": "intr_...",
  "parentId": "intr_previous_leaf",
  "timestamp": "2026-12-07T09:41:00Z",
  "type": "note",
  "summary": "The parser test now covers the empty-input case.",
  "detail": {
    "title": "Brief",
    "source": "plugin:turn-brief",
    "format": "text/plain"
  }
}
```

- `kind` is the generic `note`; `summary` is the body; `detail.title` is the
  optional label; `detail.source` records the plugin/owner; `detail.format` is
  `text/plain` in v1.
- `message` is absent. `parent_id` is the current leaf at append time, so the
  note participates in the append-only tree and sits at the right point in the
  path.
- Old readers are unaffected: `context_messages` filters `kind == "message"`,
  `RecapFacts` skips entries without a message
  (`crates/intron-core/src/recap.rs:20-52`), and unknown `kind`/`detail` values
  are preserved. This is the forward-compatibility rule already documented for
  `Entry` (`session.rs:72-75`).
- Do not store the full text only in `detail`; `summary` is the established
  display field, and it keeps the entry readable by existing tooling.

The bridge/API should reject an empty body and sanitize control characters
before appending. The renderer caps display, but the JSONL should not contain
terminal escape sequences.

### 3.4 Generic plugin bridge and live append

Add a Scheme bridge in `(intron host)`:

```scheme
(history/append! title text)
```

- `title` may be `""` for an untitled note.
- The bridge records `host.current_plugin_name()` and `host.current_scope()` as
  `source`; it does not know about `turn-brief`.
- It is available only to `Scope::Init` and `Scope::Plugin`. A model `eval`
  (`Scope::Turn`) and a REPL/Agent registration are rejected with an
  actionable error. The check is `host.current_scope()`; do not infer it from
  the caller's text.
- It must not write the session file from the Scheme task. The Scheme host is
  process-wide and the `Worker` owns the single writer.

Proposed path:

1. The bridge pushes a `HistoryNote { title, text, source, session_id }` onto a
   `HostState.pending_history: Mutex<Vec<HistoryNote>>` queue. Capture
   `session_id` at append time so a note cannot silently land in a different
   session after a switch.
1. A `Worker` task (or the next `Worker::flush_history()` call) drains the
   queue. It drops a note whose captured `session_id` is not the current
   session, with a warning, rather than writing it into the wrong transcript.
1. `Worker::append_note` locks the current `Session`, calls
   `session.append(Entry::note(...))`, touches the session index, and
   broadcasts a new `AgentEvent::History { entry }` variant.
1. The TUI handles `AgentEvent::History` by pushing a placeholder block and a
   `HistoryBlock` (see 3.5). The RPC/JSONL clients see the same event; this is a
   protocol addition and needs a version note/bump.

Why a queue and a worker task rather than the existing `SchemeSnapshot.notes`
path? `notes` are transient UI lines drained by the sampler
(`crates/intron-ui/src/lib.rs:584-620`, `:616`). A history note must persist in
headless/RPC runs too, and must be appended exactly once. The queue-plus-worker
path gives one writer and one event, with no UI dependency.

The `session_id` tag is a safeguard, not a lock. Full switch is idle-only
(1.7), so a concurrent switch and append should be rare; dropping a late note is
preferable to writing it into the wrong JSONL.

### 3.5 Rendering: placeholder plus a generic history block

Use the same ordering pattern as activities and shell blocks, not a new
promptui `ContentBlock` variant.

- `App` gains `history_blocks: RefCell<HashMap<usize, HistoryBlock>>`.
- On replay or a live `History` event, push an empty system placeholder:
  `self.messages.push(UiMessage::plain(Role::System, String::new()))`, then
  insert the `HistoryBlock` at that block index. This is exactly what
  `push_activity` and `push_shell_block` do (`crates/intron-ui/src/lib.rs:2782-2806`),
  and the transcript already dispatches custom blocks by index before matching
  the promptui `ContentBlock` (`crates/intron-ui/src/transcript.rs:666-674`,
  `:796-834`).
- `Transcript::new` gains a `history_blocks` argument and checks it in both
  `block_height` and `render_scrolled`, before the `ContentBlock` match.
- `HistoryBlock { title: String, text: String }` has `height(width)` and
  `render(...)`. Format `title: text` when the title is non-empty, otherwise
  the text alone; wrap the whole string with promptui `wrap_line_strs` and cap
  the block at three visual rows. Store the full text; the cap is
  display-only.
- Style it as a muted system note with an accent title, not a bordered panel.
  It should read like history, not like a tool result or the composer. Mark its
  rows selectable in the selection mask, and do not hand-draw wide glyphs.

Why not use a plain `ContentBlock::Message { role: Role::System, ... }`?
`MessageList` has `Role::System` and wraps text
(`~/.cargo/git/checkouts/promptui-*/e9741b1/crates/promptui-core/src/widgets/message_list.rs:47-77`),
but it has no width-aware three-row cap; pre-truncating at append time would
use the wrong width after a resize. The placeholder + custom block gives a
width-aware cap and keeps the generic block type out of promptui.

Why not add `ContentBlock::Note` to promptui? It would require an upstream
widget change and a pinned-revision bump, and the existing activity/shell-block
pattern already solves ordering and custom height. Keep promptui generic.

Why not the old footer slot? Slots are sampled display strings, not ordered
session entries; they cannot replay, scroll, or survive resume. Keep the
`footer`/`composer` slot registries for other plugins; do not route history
through them.

### 3.6 Replay on resume

Add `Worker::transcript_entries() -> Vec<Entry>` (or expose `path_entries` from
the locked session) and replay it in `App::new` before the first draw.

A minimal generic replay:

- `kind == "message"`: push a `UiMessage` with the matching role. Plain text is
  enough for v1; assistant Markdown can reuse the existing markdown renderer,
  and tool-call/tool-result blocks can be rendered as compact system/activity
  items. Do not invent content that is not in the JSONL.
- `kind == "note"`: push a placeholder and a `HistoryBlock` from `summary` +
  `detail.title`; this is the Brief.
- `kind == "run_end"` / `"recap"`: skip for transcript display; they are model
  bookkeeping. A future recap view can use them.
- Unknown/malformed kinds: skip and log. Broken historical children are left
  untouched (maintainer decision); do not repair old files.

Message-plus-note replay is required. A notes-only replay is not sufficient:
the Brief must appear relative to the messages it summarizes. Assistant
Markdown and tool-call/tool-result rendering may be staged, but the message
blocks themselves must be present in `Entry::path` order.

Replay must not duplicate a live event. The app reads the file once at startup;
`AgentEvent::History` is only for appends after that point. If the UI is
restarted while a plugin task is appending, the queue/session lock decides the
ordering; the next replay reads whatever was durably appended.

### 3.7 `turn-brief` migration

Do not edit `~/.config/intron/plugins/turn-brief.scm` in this work. The user's
plugin keeps its footer until they choose to migrate.

Repository migration (`examples/plugins/turn-brief.scm` in a later
implementation change):

- Replace the `register-slot! "footer"` registration with a
  `history/append!` at the end of `run-end`, when the generated reply is ready.
- Store the full reply (or keep the existing 400-character bound); the history
  block caps display at three rows. Do not pre-wrap to a terminal width in
  Scheme; the UI knows the current width.
- The `/brief` command appends a history note for the session summary instead
  of returning a transient system string.
- Keep the existing model-selection options and error handling; only the
  delivery surface changes.

The generic bridge means a future plugin can append any note (for example a
review summary or a migration warning) without a new UI feature. `turn-brief`
is the first caller, not a special case.

### 3.8 Risks and edge cases

- **Writer ownership.** The queue must append through `Worker`, never directly
  from Scheme. A second `Session::open` is a second writer.
- **Session switch.** Tag notes with the session id captured at append time;
  drop a late note for another session rather than writing it into the wrong
  JSONL.
- **Replay scope.** The current TUI has no replay; adding it is a prerequisite
  for the ordering promise. Replay must be ordered by `Entry::path`, not by
  file order after a fork.
- **Width changes.** Compute the three-row cap at draw time; never persist a
  width-dependent truncation.
- **Wide glyphs and control characters.** Use `wrap_line_strs`/display width;
  strip terminal escapes and reject control characters at the bridge.
- **Protocol surface.** `AgentEvent::History` is a new serialized variant; RPC
  clients and tests need the version note. Do not reuse `MessageUpdate::Unknown`.
- **Long notes.** Store the full body; cap display. If storage becomes a
  concern, the plugin can bound the body, but the UI must still cap.
- **User config.** Leaving the footer plugin untouched means the old footer
  still appears below the composer until the user migrates. That is expected;
  do not silently rewrite their config.

## 4. Phased implementation plan

### Phase 0: overview data plumbing (no visible UI)

- Add `SubagentInfo`/`SubagentState` and the manager snapshot; store
  description, agent, model, effort, depth, state, and start time in
  `ChildHandle`.
- Set `Running` after `limiter.acquire`; keep `Queued` before it.
- Add `Worker::{subagent_snapshot, session_children, cancel_subagent}`.
- Add optional `model`/`effort` to `SessionInfo` and `SessionHeader`, write
  them when a session is created or its selection changes, and use `—` only
  when both live and persisted evidence are missing.
- Add `SessionIndex::children(parent_id)` for direct children. Do not walk
  descendants into the panel.
- Add `Session::open_read_only` for preview. Do not use `Session::open` for a
  read-only view; it opens the append writer.
- Tests: a new `intron-server/tests/subagents_overview.rs` (one Worker per
  binary) proves queued, running, completed, failed, cancelled, metadata, and
  direct parent filtering. `intron-core/tests/session_index.rs` proves the
  child filter and old-index compatibility.

### Phase 1: minimal single-list panel and Down gesture

- Add `SubagentPanel` state (`rows`, `selected`, `filter_active`,
  `preview: Option<...>`) to `App`.
- Add the open-panel branch before `handle_overlay_key` and the Down-to-open
  predicate after it, as described in 1.4.
- Replace the composer panel chunk with the overview chunk; draw header, rows,
  hints, and empty state. No tab strip.
- Add `^A`, `^D`, `Esc`, `Enter` handling (Enter can be a stub until Phase 2).
- Close all other overlays when opening; close the overview when opening one.
- Tests: pure `down_opens_overview` predicate for empty/no-children, end,
  mid-text, wrapped, multi-line, selection, history, and shell; direct-child
  filtering; status formatting; panel height clamp; key routing with a fake
  panel state. Do not boot a second `Worker` in the UI test binary.

### Phase 2: preview (first staging step)

- Load the selected child with `Session::open_read_only` on Enter; render in a
  `MessageList`/`ScrollBox`; `Esc` returns to the list; `r` retries a
  partially-written file.
- Gate the feature on the child-message fix. If the fix is not in the same
  release, show the preview but label it "transcript may not include the task".
- Tests: a fixture child session with user/assistant/tool messages; a
  malformed/partial last line is skipped, not a panic; preview scrolls without
  touching or opening an append writer; no session id changes.

### Phase 3: full switch (second staging step)

- Implement `Worker::attach_session` with the preconditions in 1.7.
- Add `Worker::transcript_entries` and basic `App::replay_entries` for
  messages (and notes if Phase 4 is already in). A switch that shows a blank
  transcript is not acceptable.
- Add `App::session_stack` entries with the captured `ModelSelection`, the
  reset table, and `Alt+Left`/`/parent`.
- Apply the target session's persisted model/effort when present, otherwise
  inherit the current selection; use a runtime-only session selection so the
  global `settings.json` is not overwritten.
- Stage the tests successively: preview only, then switch to an idle child,
  then switch back, then a prompt in the child and a prompt after returning.
- Reject running children, finishing children (quiescence), running siblings,
  queued steering/follow-up, and different cwd/project sessions.
- Assert the child's persisted model/effort applies, switching back restores
  the parent's selection, `(host/session-id)` changes and returns,
  `state_json()["sessionId"]` and `session_file` follow, and the Scheme host
  does not create a second kernel.

### Phase 4: inactive rows and generic history

Inactive rows:

- Merge index-only direct children into the panel; read the last `run_end`
  entry for status. Do not walk deeper descendants into this list.
- Default to active only; `^A` shows inactive. Sort active first, then
  `updated_at` descending.
- Cap the tracker (e.g. 64 rows) and trim oldest inactive rows.
- Leave broken historical children untouched: no repair, no synthesized
  transcript; disable preview/switch for unreadable rows.

Generic history (independent track, can land before or after Phase 3):

- Add `Entry::note`, `Session::append_note`, and the `history/append!` bridge.
- Add the `HostState.pending_history` queue, worker drain, and
  `AgentEvent::History`.
- Add `HistoryBlock`, the placeholder map, and `Transcript` dispatch.
- Extend `App::replay_entries` with notes; replay messages and notes in
  `Entry::path` order.
- Migrate `examples/plugins/turn-brief.scm` only. Do not edit the user's
  `~/.config/intron/plugins/turn-brief.scm`.
- Tests: note append is exactly once and persisted; message-plus-note replay
  order matches the path; a 3-row cap holds at 120/80/60 columns; control
  characters are rejected; a model `eval` append is rejected; a late note for
  another session is dropped; the old footer still works until migration.

### Phase 5: ACP/A2A decision (no product code)

- ACP is resolved: keep the in-process `SubagentHost`; do not implement ACP.
- If external or cross-host agents become a goal later, evaluate A2A v1.0 and
  the Rust SDK, then design a separate `remote_agent` tool. Do not replace
  `SubagentHost`.

### Test matrix

| Area | Test | Where |
|---|---|---|
| Manager snapshot | queued vs running; model/effort; parent id; direct-child filter | `intron-server/tests/subagents_overview.rs` |
| Terminal events | completed/failed/cancelled; manager removes handle; tracker keeps row | new server test + `intron-ui` unit |
| Cancel | `^D` on selected running child; subtree; queued child | `intron-server/tests/subagents_cancel.rs` extension |
| Index history | old index loads; direct children filter; persisted model/effort; `run_end` status; `—` only when unknown | `intron-core/tests/session_index.rs` |
| Down gesture | empty, no children, end, mid-text, wrapped, multi-line, history, selection, shell | `intron-ui` unit |
| Panel keys | direct children only; Esc, Up/Down, Enter, s, ^D, ^A, ^C, printable | `intron-ui` unit |
| Layout | panel height clamp; wrap/ellipsis/wide glyph; empty state | `intron-ui` unit |
| Preview | fixture session; partial line; read-only open; scroll | `intron-ui` unit |
| Full switch | idle child, running child, running sibling, cwd/project, model/effort, back stack | new server test + `intron-ui` unit |
| History entry | note JSON shape; append once; model eval rejected; late note dropped; message+note replay order | `intron-server` + `intron-core` + `intron-ui` |
| History render | 3-row cap at 120/80/60; wide glyph; control chars | `intron-ui` unit |
| Visual | panel and history at 120x40, 80x24, 60x20 | `just shot` / `just capture` |

### Visual checks

Use the `agentic-tui-capture-nix` skill. Capture with the mock provider and a
script that spawns at least one fast child, one slow child, and one failing
child, so the panel shows `running`, `queued`, `done`, and `failed`. Open the
PNGs and inspect:

- the panel replaces the composer without losing the transcript or the below
  status row;
- the empty state is shown on an empty composer with no children;
- a long description truncates with `…`, not a clipped wide glyph;
- the selected row is distinguishable without relying on colour alone;
- the hint row is not clipped at 60 columns;
- the history brief appears in transcript order, scrolls out of view, and
  shows at most three rows with an ellipsis when clipped, not as a footer;
- after a full switch, the composer and transcript belong to the new session;
  the old transcript, activities, selection, and popups are gone;
- the cursor is not drawn in a hidden composer.

Do not rely on a behaviour test alone; AGENTS.md is explicit that a passing
behaviour test can coexist with a broken screen.

## 5. Questions for the maintainer

### Resolved

- **Tabs:** resolved. Minimal single Subagents list; no `Shell`, no
  `Terminals`.
- **Actions:** resolved. Interrupt, preview, full session switch, show
  inactive. Preview lands first; full switch is staged second and tested
  successively.
- **Broken historical children:** resolved. Leave them untouched; do not
  repair or synthesize a transcript.
- **ACP:** resolved. Keep the in-process `SubagentHost`; do not implement ACP.
  Evaluate A2A only if external or cross-host agents become a goal.
- **Brief:** resolved. It is not a footer above the composer. It is a
  persisted transcript history entry with generic plugin append wiring; do not
  specialize the app to `turn-brief`; do not edit the user's config.

### Resolved defaults (2026-12-07)

1. **Tree scope:** direct children only. The current session is not a root row;
   deeper descendants are not rows.
1. **Down boundary:** opens at the visual end even for an empty composer and
   when there are no children. The empty state is `No active subagents`.
1. **Interrupt:** `^D` cancels the selected child plus its subtree.
1. **Full switch:** same cwd/project only. Use the child's persisted
   model/effort when present, otherwise inherit the current selection. Keep a
   `session_stack` of `{ session_id, selection }` and provide
   `Alt+Left`/`/parent` as the return gesture.
1. **Replay:** message-plus-note replay is required. Notes-only is not enough.
1. **History API:** `(history/append! title text)` is for `Init` and `Plugin`
   scopes only. A model `eval` (`Turn`) or REPL `Agent` append is rejected.
1. **History visual:** muted system note with an accent title, a three-row
   draw cap, and the full body persisted.
1. **Persist status/model/effort:** persist optional `model`/`effort` on
   `SessionInfo` and `SessionHeader`; derive status from `run_end`; show `—`
   only when neither live nor persisted evidence exists.

No open questions remain. The phased plan above reflects these defaults; new
questions should be raised only if implementation uncovers a concrete
constraint.

## Appendix: sources read

### intron-rs `17e6bdd`

- `crates/intron-core/src/subagent.rs:33-64` — `SubagentHost` contract.
- `crates/intron-core/src/session_index.rs:10-32`, `:77-103`, `:121-127` —
  `SessionInfo`, `create_child`, `list`.
- `crates/intron-core/src/session.rs:14-33`, `:55-69`, `:72-157`,
  `:234-307`, `:346-360` — header/child fields, `Entry` fields and
  constructors, `Session::open`/append, context entries.
- `crates/intron-core/src/event.rs:89-98` — `AgentEvent::Subagent`.
- `crates/intron-core/src/agent.rs:5-42` — `RunEndReason`.
- `crates/intron-core/src/recap.rs:20-52` — recap skips entries with no
  message.
- `crates/intron-server/src/subagent.rs:38-46`, `:94-102`, `:124-158`,
  `:326-340`, `:354-638`, `:640-650`, `:725-779` — manager, handles,
  spawn/cancel, depth, model/effort, child prompt, envelope.
- `crates/intron-server/src/lib.rs:62-104`, `:121-238`, `:302-312`,
  `:326-333`, `:554-572`, `:997-1050` — `Inner` ownership, worker boot,
  session/index locks, subscribe/abort, run closures, `state_json`.
- `crates/intron-server/src/serve.rs:85-175` — JSONL command surface.
- `crates/intron-tools/src/runtime.rs:21-63`, `:334-360` — runtime focus.
- `crates/intron-ui/src/lib.rs:91-111`, `:124-252`, `:705-856`,
  `:1318-1475`, `:1602-1655`, `:2344-2375`, `:2493-2512`,
  `:2705-2718`, `:2782-2806`, `:3340-3359`, `:3371-3486` — notes, app
  ownership, layout, keys, overlays, shell, recap use, subagent events,
  activity/shell placeholders, truncation, panes/status.
- `crates/intron-ui/src/transcript.rs:620-674`, `:749-834` — custom block
  dispatch and placeholder rendering.
- `crates/intron-ui/src/shell_block.rs:39-67` — shell block storage.
- `crates/intron-scheme/src/host.rs:43-48`, `:95`, `:326-360`, `:432-440` —
  session/cwd/project fields, notes queue, session id getter (no setter yet).
- `crates/intron-scheme/src/kernel.rs:82-101` — process-wide host install.
- `crates/intron-scheme/src/plugin.rs:476-500` — slot registration (the
  history bridge is a new, separate registration).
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
- `widgets/message_list.rs:39-77`, `:164-175`, `:337-370` — `Message`,
  `Role`, `ContentBlock`, `push`/`push_block`, and height dispatch. The
  history block uses the placeholder pattern rather than a new variant.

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
