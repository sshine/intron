# Working on intron-rs

## The split

Rust owns async I/O, the event loop, the TUI and the agent loop. Scheme owns the
registries and hooks. A capability should arrive by being registered, not by
editing a dispatcher.

- `intron-core` is the contract hub. Do not make it depend on a provider, the
  UI, or scheme-rs.
- A tool implements `ToolExecutor`; a Scheme tool wraps a `Procedure` in
  `intron-scheme::registry::SchemeTool`. The agent sees one registry.
- An agent hook implements `AgentHooks`. `SchemeHooks` runs the Scheme
  procedure; `WorkerHooks` adds steering, follow-up and abort policy.
- Session writes are append-only. Forking moves the leaf; it does not copy the
  file.

## scheme-rs rules

- The interpreter is one per process. `SchemeRuntime` serializes `eval` with a
  Tokio mutex; bridge functions reach the process-wide `HostState`.
- Scheme strings are `Embedded<String>`, not `UnpackedValue::String`. Use
  `value_to_string`.
- Bridge functions take `Value` arguments and convert explicitly. Typed
  `String` arguments do not implement `TryFrom<Value>` in this scheme-rs.
- scheme-rs has no evaluator interrupt or fuel. A tight loop can pin the
  worker; the supervisor restart is the backstop. Document, do not pretend.
- The scheme-rs git pin exists because crates.io 0.2.0 does not compile on
  rustc 1.99 (`pin!` changed). Keep it exact until upstream fixes it.
- Scheme `display`, `write`, `newline` and `write-char` are proxied to the host
  output buffer, never stdout: an eval's text is `ReplResult.output`, and
  output outside an eval becomes a transcript note. An explicit port (or
  `put-string` on `(current-output-port)`) still bypasses the proxy because
  scheme-rs keeps `push_dyn_stack` private.
- promptui is pinned to the GitHub 0.4.0 revision with the popup components and
  the `TextInputState` composer controller. A version bump does not publish;
  use a git rev until a release is deliberate.
- A Guile-style init.scm is moved to init.scm.guile-<timestamp> and replaced
  with the R6RS default on first boot.

## Dynamic values and wire schemas

- Scheme values are untyped. An empty list serialises to JSON `null`, and any
  key can carry the wrong JSON kind. Every value that becomes a wire schema
  (`define-tool`/`register-tool!` parameters, a Rust `ToolSpec`) is normalized
  and then validated by `intron_core::tool` at the boundary.
- `register-tool!` converts `parameters` with a schema-aware walk, not
  `value_to_json`: `()` under `properties` is `{}`, `(properties (("name" . schema)))` is an object, and `(required ("name"))` is `["name"]`. A bare `()`
  elsewhere is still an empty array.
- `validate_parameters` checks the structural rules a provider needs: the root
  and every `properties` value are objects, `required` is an array of names
  that exist in `properties`, `type` is a JSON Schema type, and `items`,
  `additionalProperties`, `enum` and the combinators have the right shape.
  Failures carry a dotted path such as `properties.options.properties`.
- `normalize_parameters` returns `(schema, Vec<SchemaProblem>)`.
  `ToolSpec::schema_warnings` keeps the lossy repairs and `register-tool!`
  reports each by tool name and path. Missing defaults and `()`/`null`
  container values are benign shorthand and log only at `debug!`; replacing a
  value of the wrong JSON kind remains a warning.
- `register-tool!` raises after normalization if the schema is still invalid,
  so an init.scm or plugin mistake fails at registration.
- A Rust tool registered through `ToolRegistry::register` is checked without
  panicking. An invalid tool stays reportable through `invalid_tools()`,
  `,tools` and `state_json()["invalidTools"]`, and is omitted from
  `schemas()`.
- The agent validates again while building `request.tools` and logs an error
  naming each omitted tool. Never send an unvalidated schema to a provider.

## Secrets

- Tool keys such as `TAVILY_API_KEY` go through `intron_core::secrets`: the
  environment first, then the system keyring through SecretSpec's manifest at
  `~/.config/intron/secretspec.toml`. Store one with
  `intron auth set-secret tavily`; inspect it with `intron auth secret-status tavily`. Neither command prints the value.
- `AuthStore` and `auth.json` are only for model-provider keys. Never copy a
  tool key there, into a log, a commit or an error string. A tool resolves its
  key at call time, so intron boots without one and only the call fails.
- Live-check tokens stay outside the repository (`tavily.token` is ignored).
  Tests use a canned local server; they never call the real API or the keyring.

## Models and reasoning effort

- `ModelChoice` carries the provider's advertised `efforts`, its advertised
  `default_effort`, the effective `effort`, and `current`. `OpenCodeProvider`
  parses these from `capabilities.reasoning.effort` and
  `capabilities.reasoning.default` in a cached `/models` response. A model with
  `reasoning.supported: false` or no effort array offers no selection.
- The effective level is the stored `modelEffort` entry when the model
  advertises it, otherwise the advertised default, otherwise the middle
  advertised level. A two-level list falls back to `high`; a model with no
  levels has no effort. `/effort` validates against the advertised list (or the
  `low`/`medium`/`high` fallback when metadata is unavailable).
- `ProviderRequest.effort` is the only input to the wire field. The agent fills
  it from the worker's resolved effort; `OpenCodeProvider::chat_body` adds
  `reasoning_effort` only when it is `Some` and non-empty. Never send an effort
  for a model with no advertised levels.
- `/model <query>` uses the pure fuzzy matcher in `intron-core::selection`:
  exact > prefix > substring > subsequence with a gap penalty, current provider
  first, then score, then catalog order. The UI builds its popup from the cached
  `ModelChoice` list; do not block a key on a fresh `/models` request.

## Background subagents

- `subagent` is asynchronous by contract. It creates a child session and starts
  a background task; it never awaits the child and never returns the child's
  answer. The parent receives a synthetic user message
  `<background-result kind="subagent" sessionID="…" state="completed|error" description="…">…</background-result>` when the child goes idle. Do not
  sleep, poll, or make the tool wait in tests.
- A child session is linked by `SessionHeader.parent_id` and
  `SessionInfo.parent_id` (`parentId`), not by `Entry.parent_id`, which belongs
  to the message tree and forking. `agent` and `description` are metadata with
  serde defaults; an old header or index loads unchanged.
- The manager holds `Weak<Inner>` and `Inner` owns `Arc<SubagentManager>`.
  Do not replace the weak edge with a strong one: it would form a cycle and a
  child would pin its dead parent.
- Delivery goes through the parent `Worker` when the parent is the root, and
  through a per-session delivery lock for a nested parent. If the parent is
  busy, the envelope joins the existing steering queue; every run ends by
  draining leftover steering so a result cannot be lost at the finishing edge.
  Append the envelope exactly once.
- Depth comes from `ToolContext.subagent_depth` (root 0). At
  `Settings.subagent_depth` the child registry is
  `parent_tools.without(&["subagent"])`; the tool also rejects a spawn at the
  limit with an actionable message. `Settings.subagent_concurrency` bounds
  running children through a dynamic limiter; spawns beyond it queue.
- The child inherits the parent's model and effective effort; an explicit
  `model` resolves its advertised effort from cached metadata. The child prompt
  is the parent prompt plus a `subagent` section naming the child and its
  parent; the task itself is the child's first user message (a resumed child
  gets the follow-up as a new user message), because a provider rejects a
  context with no user or assistant message.
- An explicit parent abort cancels the child tree. Each cancelled child records
  `run_end: aborted` and is marked cancelled instead of starting a fresh parent
  run. A child that fails on its own delivers `state="error"`.
- Scheme registries are process-wide. A child's `Agent(child session id)` scope
  is cleared when its run ends; turn-scoped eval registrations still use the
  root host session, which is a known limitation. Do not block the UI or await
  Scheme from the draw path for subagent events; emit `AgentEvent::Subagent`
  and let the TUI print one line per state transition.
- The overview shows direct children of the session on screen, never the whole
  descendant tree and never a root row. Nested children appear after switching
  into a child, where they are that child's direct children.
- `Down` at the visual end of the composer opens the overview in the composer's
  slot and pushes the transcript up. An empty composer is the visual end, so it
  opens the empty state; this is deliberate discoverability. Do not open in
  shell mode, history browsing, an existing selection, or while a
  command/model/effort/agent/argument popup is visible.
- The panel owns the keyboard while open: `Esc` closes (preview first), `↑/↓`
  selects or scrolls, `PgUp/PgDn` jumps, `Enter` opens the read-only preview,
  `^D` cancels the selected child and its subtree, `^A` toggles active/inactive,
  and `^C` closes without aborting the parent. A printable key in the list
  closes and is swallowed; in the preview `s` and `Tab` switch and `r` retries
  a partially written transcript.
- Full switch is a real `Worker::attach_session` handoff, never
  `session_focus`. One Worker and one process-wide Scheme host remain; the root
  session stays open so background results have one audit record. Attach is
  refused while a run is active or while the target child is still live.
- A child uses the model and effort persisted in its header; an older child
  without them inherits the current selection. The parent view, its activities,
  shell blocks, history blocks and composer draft are saved and restored;
  `Alt+Left` and `/parent` return.
- A root envelope that arrives while a child is attached is appended to the
  root and queued; `resume_root_background` answers it after the return. Do not
  stream a root run into an attached child.
- A switched child is replayed through `App::replay_session` and
  `Worker::session_entries`; do not add a second replay path.
- Deferred: recovery of interrupted children after restart, a full shell/
  terminal registry, current-tool or token columns, and a shared rate-limit
  governor across parent and children.
- Mock-test matrix (each test binary owns one Worker; the fake provider is
  `intron-server/tests/common/mod.rs`). The gates are oneshots and channels, not
  sleeps: `subagents_contract` proves return-before-completion, exact envelope,
  parent follow-up, empty text, failure, metadata, model/effort, depth and
  continue/reject; `subagents_busy` proves steering delivery exactly once;
  `subagents_concurrency` proves queueing with a released permit;
  `subagents_cancel` proves the abort tree and `run_end: aborted`;
  `subagents_depth` proves one nested generation and the no-tool boundary. The
  tool unit tests cover a missing host and the pre-spawn depth check; the UI
  unit test proves one note per state transition.

## Image previews

- `intron-ui/src/image_preview.rs` owns the Kitty graphics protocol. Ghostty,
  Kitty and WezTerm are detected from `TERM_PROGRAM`, `TERM` and Ghostty/Kitty
  env vars; `INTRON_IMAGE_PROTOCOL=kitty|none` overrides detection. Other
  terminals get no escape sequences: Markdown image lines stay literal and
  `/image` explains what it needs.
- Previews use Unicode placeholders (`U+10EEEE` with
  foreground colour = 24-bit image id and row/column combining diacritics from
  Kitty's `rowcolumn-diacritics.txt`). Pixel data is sent once with
  `a=T,f=100,t=d,q=2,U=1,i=<id>,c=<cols>,r=<rows>`, chunked at 4096 base64
  bytes, as a preview-sized PNG. Never use direct cursor placements: scrolling
  and clipping must remain text operations.
- The app flushes queued transmissions before `terminal.draw`, so the virtual
  placement exists before placeholder cells paint. `ImageGallery` caches by
  canonical path + mtime + len + grid size (max 32) and deletes evicted ids with
  `a=d,d=I,q=2`. Do not decode on the draw path outside this cache.
- Standalone `![alt](path)` lines in assistant Markdown render inline through
  `markdown_text_with_images`; relative paths resolve against the focused
  project root, `file://` and `%20` work, remote/data URLs stay prose. Failed
  local files produce `[image unavailable: alt — reason]`. Inline images get an
  alt caption row; placeholder rows are excluded from selection and recorded as
  click areas in the transcript snapshot.
- `/image PATH`, `(image/preview! path)` (queued on `HostState` and drained by
  the UI) and `^V` (reads an OS clipboard bitmap through arboard's image-data
  feature, saves a unique PNG under `state_dir()/images`, alt `pasted image`)
  append the same preview block. They are presentation only, never session
  content.
- Clicking an inline preview opens a centred modal viewer (`ImageViewer`)
  rendered with the same placeholder protocol at larger bounds; click, `Esc`,
  `Enter` or `q` closes it. A click requires a matching press at the same cell.
- tmux and VHS do not pass Kitty graphics through, so their captures show the
  placeholder/text path only. Verify rendering in a real Ghostty window or
  against the protocol bytes in `image_preview` tests; do not claim tmux shows
  the image.

## Persisted history notes

- A `history` session entry (`History { title, text, source }`) is append-only
  and lives on the message-tree path, so a fork and replay see it in order. It
  is not a message: `context_messages` ignores it and the model never sees it.
- `(history/append! title text)` is the generic bridge. Only `init.scm` and
  plugin code may call it; the model's `eval` tool is rejected through
  `HostState::begin_eval_tool`, including `persist: true`, and a `,expr` REPL
  form is Agent scope and is rejected. A plugin tool enters its registering
  plugin's scope, so it counts as plugin code.
- The bridge only queues in `HostState::pending_history`. `Worker::flush_history`
  takes the batch under `history_flush`, appends each note once and emits
  `AgentEvent::History { entry_id, history }`. The event loop flushes after
  every dispatch; a run boundary, `Worker::eval` and the UI sampler flush the
  other Scheme entry points. `Worker::append_history` is the same path for the
  host and for tests.
- The whole body is stored. `intron-ui/src/history_block.rs` draws a muted
  system note with an accent title, capped at three rows at draw time, with an
  ellipsis on the last clipped row. There is no border/rail; text is
  selectable.
- Replay is message-plus-note, not notes-only. `App::replay_session` walks
  `Worker::session_entries` and pushes user/assistant prose and history notes in
  path order; `run_end`, `recap`, tool results and reasoning are skipped. It is
  the reusable path a later full session switch should share.
- Replay and the live event can both see one note. `App::history_seen` keys on
  the entry id; `push_history` ignores a repeated id. `/clear` clears the
  blocks but keeps the seen set so a stale event cannot resurrect a note.
- `history` is a UI notification and is not dispatched back to plugins; an
  `"*"` subscriber appending from its own history handler would loop.
- A harness tag is a `History` note with `tags`: append-only, path-scoped,
  and never a message. `Session::context_messages` keeps only message entries,
  so a tag cannot reach `ProviderRequest`. `History.tags` is additive and an
  old note without it still loads and draws.
- `(history/tag! kind body options)` is the Scheme bridge. It has the same
  `Init`/`Plugin` gate as `history/append!`; the model's `eval` tool and an
  `Agent` REPL form are rejected. The options alist maps `title`, `scope`,
  `visibility` and `target`; unknown keys stay in `Tags.extra`. A tag defaults
  to `hidden`, so a bodyful note must opt into `visibility: transcript`.
- Each queued note records the session id it was queued for. `flush_history`
  drops a note whose session id is no longer current; do not append the bare
  queue to whatever session happens to be focused.
- `TagIndex::from_path` indexes only the current leaf path. Forking removes a
  note from the index; `since` with an off-path cursor returns the current
  path. The index owns copies, so the UI can sample it without the session lock.
- `draws_in_transcript` is the only visibility rule for history blocks. A
  `hidden`, `panel` or `unknown` tag must not leave a blank placeholder.

## Plugin rules

- A plugin is a `.scm` file in `~/.config/intron/plugins` (or a directory with
  `plugin.scm`). `define-plugin` declares it; setup registers capabilities and
  returns a teardown.
- Registrations belong in setup, not at file top level: the owner recorded on a
  registration is the current plugin, and reload clears everything a plugin
  owns.
- `plugin/option` and `plugin/storage-*` are scoped by the current plugin.
  `SchemeKernel::call_as` holds `plugin_scope` across the interpreter call;
  never set `current_plugin` by hand.
- Every registration carries a `Scope`. A reload drops only `Plugin` entries;
  `Agent` survives until `,scope clear agent`; `Turn` is cleared by
  `SchemeKernel::end_turn` on every exit. REPL evals are `Agent`-scoped and
  are not appended to `init.scm`; the model's `eval` tool is `Turn`-scoped
  unless it passes `persist: true`. A child agent has its own `Agent(id)`, so
  its registrations never rewrite the parent. Do not add a registration type
  without a scope or a clearing path.
- Events are observed on an ordered task, away from the UI. Streaming deltas
  are coalesced to 100 ms; structural events are never throttled.
- The UI samples slots and drains composer actions. Never await Scheme from the
  event loop or draw path.
- Slot output is plain lines for the `footer` or `composer` region. A new region
  is a deliberate UI change, not a plugin registration.

## TUI rules

- promptui is a widget kit, not an app framework. The event loop lives in
  `intron-ui`.
- intron opens on the splash scene (`Scene::Splash`), not an empty transcript.
  It centres the pixel mascot (`intron-ui/src/mascot.rs`), the two-tone block
  wordmark and its bracket caption (`intron-ui/src/splash.rs`), and a narrow
  two-thirds composer as one group; the normal scene pins the composer to the
  bottom. The first prompt, shell command, Scheme eval, note or activity moves
  to `Scene::Chat`, and `/clear` returns home. The mascot blinks for 180 ms
  every 5 s. Its 30×20 logical pixels render with half blocks so they are
  square; a 20-row terminal drops the caption and its blank row, and a narrow
  one falls back to the one-line mark. The mark's `█▀▄` cells are single-width
  by design; `text_muted` and `success` supply the two inks, never hex.
- Use `TextField` for editing, `ScrollBox` + `MessageList` for the transcript,
  `TruncatedBlock` for tool output, and the promptui theme. Do not hand-draw
  cell-by-cell text: wide glyphs break.
- Streaming updates mutate the block by index; do not call
  `set_last_content` unless the block really is last.
- The status rows are drawn from the same theme as the widgets.
- All UI colours derive from `intron_core::palette::Palette`: the four settings
  `colorOrange` `#fab283`, `colorGreen` #7fd88f, `colorBlue` #5c9cf5 and
  `colorPurple` #9d7cd8. `intron-ui/src/theme.rs` is the only place that maps
  them to a promptui `Theme`; do not hardcode hex in widgets. Red is the
  semantic failure colour and deliberately stays outside the palette. The
  seeded spinner reads `(host/palette)` when it loads.
- Transcript selection copies the rendered buffer snapshot taken during draw,
  never a Markdown re-render. A press/release without movement stays a click;
  only a drag copies once, so activity headers remain togglable.
- Capture screenshots with the `agentic-tui-capture-nix` skill and open them.
  A behavior test can pass while the screen is broken.
- Popups render above the status/input rows; the quit modal owns the keyboard
  first. `CommandPopup`/`Popup` live in promptui, not in the app.
- The subagent overview is one list in the composer slot, not a tab strip. Do
  not add OpenCode's Shell or Terminals tabs: intron has no shell registry and
  no PTY subsystem. The panel replaces the composer and its own half-block
  edges; the transcript and below status row stay visible.
- The composer's history, draft stack and kill ring live in promptui's
  `TextInputState`; the app owns only the clipboard sink. ^Y inserts at the
  cursor and prefers the system clipboard; ^U always mirrors to it.
- Each assistant turn's thoughts and tool calls are one promptui
  `TurnActivity`, stored beside a placeholder block in the `MessageList`. Do
  not push a `ToolCall` block per tool; the placeholder keeps the activity in
  the transcript's order and the custom `Transcript` renderer draws it.
- An activity spans every tool-only turn until new prose arrives. New prose
  closes the phase and opens a fresh summary below it; do not reset the
  activity on `TurnStart`, or a long tool loop becomes one `+ 1 command` block
  per turn. Empty assistant blocks from tool-only turns are skipped.
- Keyboard enhancement flags are required for Shift+Enter; bracketed paste is
  required for the paste branch to exist at all.
- Only whole-buffer/line kills mirror to the OS clipboard. Word deletion must
  not initialize arboard; a compositor warning in the terminal corrupts the TUI.
- Undo lives in promptui's `TextInputState`: contiguous typing and deletion
  runs coalesce, cursor or selection motion splits them, and paste/yank or
  `^U` is its own chunk. Route programmatic replacements through
  `TextInputState::set_text`; a raw `TextField::set_content` is a hard reset,
  so call `clear_undo` when switching a saved view.
- Before the TUI takes the screen, tracing goes to stderr so a slow boot is
  visible. `TuiLog::begin_tui()` runs immediately before `ratatui::init()`;
  after that, lines go to the bounded in-memory buffer (mirrored to the state
  log file), never stderr. ^L clears and redraws.
- `/model`, `/provider` and `,set model` persist to settings.json; the startup
  path must load that file before choosing a provider.
- The three composer entry points are not prompts: `/` commands, `,` Scheme and
  shell mode never reach the model, and each has its own border colour. `!` is
  a mode trigger only at the start of an empty composer; the `!` is not
  inserted. Backspace at the start of the command (or Esc) leaves the mode; an
  empty Enter leaves it without running anything. Shell commands run through
  the `bash` tool so the timeout, output cap and focused project root agree with
  a model's shell call.
- A shell command renders one compact `ShellBlock` panel, not a `TurnActivity`:
  the command sits in the top rule without the `!`, the output is wrapped and
  clipped inside, and an error uses the error border colour. The status row
  already reports what is running.
- The activity summary is counts only (`+ 7 commands, 13 thoughts, 25 tools`).
  Do not re-add promptui's `●` running marker or `— Running command: …` suffix;
  the status row owns the running verb.
- A confirmed turn-brief and any generic plugin note are a persisted `history`
  block in the transcript, not a footer slot. They scroll with the messages and
  replay in path order. Keep the block's three-row cap in the renderer, never in
  the stored entry.

## Status items

- Every built-in status component is a
  `StatusItem { id, region, side, order, text }` in `intron-ui::statusline`.
  `StatusRegion` is `Below` or `Composer`; `StatusSide` is `Left` or `Right`.
  Do not add a built-in with a new dispatcher: add it to
  `builtin_below_items` or `builtin_composer_items`.
- Built-in below defaults: `path` (right, 10), `session` (right, 20), `context`
  (right, 30), `follow` (right, 40; emits `PgDn to follow` only while paused).
  Composer defaults: `agent` (10), `activity` (20), `model` (30), `provider`
  (40), `effort` (50).
- The spinner is not a text item. It stays plugin-provided, pinned left, and
  `spinner_width` reserves its widest frame. No built-in below item is
  left-aligned; a plugin may still register side `"left"` explicitly.
- `StatusEntry`/`StatusSegment` carry `name`, `region`, `side`, `order`, `row`
  and `text`. `register-status!` maps to `below`, preserves `row` for
  compatibility, and takes a default order after the built-ins (a monotonic
  max+1, starting at 1000). `register-status-item!` takes an explicit
  `"below"`/`"composer"` region, `"left"`/`"right"` side and order.
- A plugin overrides a built-in by registering the same id and region; text,
  side and order all win. An empty text hides the item. `unregister-status!`
  removes only the current plugin's own entry (same owner and name), so another
  plugin's override or init's registration cannot be removed by mistake. A
  reload clears plugin entries and restores the built-in.
- The below renderer keeps the rightmost items when narrow: `fit_right_items`
  drops from the left (path first, then session) and truncates the last item
  only when it cannot fit alone. The composer line shortens the `model` item
  first, then truncates the line at its end if the model is hidden or unable to
  absorb the overflow.
- The `Copied N chars` flash is a centred transient toast over the below row,
  never a left status prefix and never a registered item.

## Project focus

`RuntimeState` owns the project registry, the session index and the focused
project/session. `ToolContext::current_dir` reads that focus at invocation time;
the process cwd is never changed. `project_focus` and `session_focus` are tools,
so the model can move the same focus the user can.

## Capture

VHS 0.12 records a GIF, not a PNG. `just shot` runs the tape and extracts the
last coalesced frame with ImageMagick. `just capture` drives tmux and asserts
the text screen. Open the PNG before claiming the UI works.

## Commits

Conventional commits, one logical change, body bullets. `just ci` before the
last commit. Do not use `.unwrap()`; use `expect` with a reason or propagate.
