# intron-rs

A scriptable coding harness in Rust and Scheme. Rust is the fast, distributable
kernel: Tokio I/O, the agent loop, tools, sessions and the promptui terminal.
Scheme is the live extension layer: tools, hooks, commands, keys, status
segments, panes and prompt sections are registered in an embedded scheme-rs
image and take effect on the next turn or the next frame.

The Scheme dialect is R6RS as implemented by scheme-rs.

![intron chat](docs/screenshot-chat.png)

![tool call](docs/screenshot-tool-call.png)

Thoughts and tool calls are grouped per prose phase: a tool loop that spans
several model turns stays one `+ N commands, N thoughts` line until new prose
arrives. Click it to expand the turn. Item kinds are colour-coded from four
configurable base colours (commands orange, thoughts blue, edits purple, reads
green, other tools blue), command durations sit beside the title, and an
expanded item opens its reasoning or output in a rounded, kind-coloured box.

![turn activity](docs/screenshot-turn-activity.png)

Assistant prose tables are laid out with Unicode borders and grow as rows
stream in. The default is `rounded`. Change it live with
`,set tableStyle heavy` or from Scheme with
`(host/set-setting! "tableStyle" 'heavy)`; the choice is persisted in
`settings.json`. Keywords: `light`, `rounded`, `heavy`, `double`, `mixed`,
`minimal`, `ascii`.

![table rendering](docs/screenshot-table.png)

## Run it

```sh
nix develop          # or `direnv allow`
just run             # the TUI, mock provider, no credential
just say "hello"     # one prompt, mock provider
```

With a real key:

```sh
nix run . -- auth login
nix run . -- models
nix run . -- -p "say hi" -o json
nix run .
```

The `websearch` tool needs a Tavily key. It is stored in the system keyring
through SecretSpec, never in `auth.json`:

```sh
cat tavily.token | intron auth set-secret tavily
intron auth secret-status tavily   # found TAVILY_API_KEY, without printing it
```

`TAVILY_API_KEY` in the environment wins over the keyring, so a one-off shell
can override it without changing the stored value. A missing key does not stop
intron from booting; the tool reports how to set it when it is called. Tavily
bills searches to your Tavily account and receives the query and the pages it
fetches; see the [Tavily privacy policy](https://tavily.com/privacy).

## What works

- Streaming OpenCode Zen chat: `x-opencode-session`, SSE tool calls, usage,
  stop reasons and errors.
- Agent loop with the two safety rules: a `length` stop runs no tool calls, and
  a batch ends the run only if every call asked to terminate.
- `read`, `write`, `edit`, `bash`, `websearch`, `subagent`, `eval`, `skill_*`,
  `project_*` and `session_*`; read-before-write; focused-project paths without
  chdir. `websearch` uses Tavily and resolves `TAVILY_API_KEY` from the
  environment or the system keyring. `subagent` starts a background child and
  returns immediately; its answer arrives later as a `<background-result>`
  message.
- JSONL session trees with `parentId`, forking by moving the leaf, `run_end`,
  `recap` and persisted `history` note entries; attach, serve and restart
  supervision.
- promptui TUI with an OpenCode-style transparent layout: airy margins, a panel
  only for the user message and the composer, streaming text, status rows,
  multi-line input, mouse-wheel scrolling, and per-turn `+ 12 commands, 8 thoughts, 4 reads` activity summaries that expand on click. `/` commands,
  `,` Scheme and `!` shell mode.
- Inline image previews in Ghostty and other Kitty-graphics terminals:
  standalone Markdown images, `/image PATH`, `(image/preview! path)`, and `^V`
  on a copied bitmap. Click a preview to open the enlarged viewer; terminals
  without the protocol keep the Markdown source and report what `/image` needs.
- scheme-rs extension kernel with tools, seven hooks, commands, keys, status,
  panes, prompt sections, and Init/Plugin/Agent/Turn registration scopes.
- Scheme plugins with events, footer/composer slots, composer edits, a custom
  spinner, model calls, terminal titles, persisted history notes that scroll
  and replay with the transcript, and persisted per-plugin state; ports of the
  agency OpenCode plugins live in `examples/plugins`.
- Mock provider for offline tests and screenshots.

## Layout

| Crate | What it is |
|---|---|
| `intron-core` | config, messages, sessions, projects, auth, skills, tools, traits |
| `intron-provider` | OpenCode SSE and mock providers |
| `intron-scheme` | scheme-rs runtime, bridges, registries, comma REPL |
| `intron-tools` | filesystem, process, web search and skill tools |
| `intron-agent` | the loop, hooks, tool dispatch, run ends |
| `intron-protocol` | JSONL framing and command/response types |
| `intron-server` | the worker: session + agent + tools + provider |
| `intron-supervisor` | process supervision, images and rollout |
| `intron-ui` | the promptui terminal interface |
| `intron` | CLI and modes |

## Serve and attach

```sh
intron serve --session demo      # bind the session socket and serve JSONL
intron attach demo               # type prompts, print events
intron supervise --session demo  # restart the worker on the same session
```

The default TUI also binds its session socket, so `intron attach <id>` works
while the TUI is open.

A session id is `intr_` plus 17 base-36 characters: nine of milliseconds and
eight of randomness, so it is short, recognizable, a legal filename, and sorts
by creation. `demo` above would be `intr_0mxb69f6q0fn7th1t`.

## Controls

| Key | Action |
|---|---|
| `Enter` | submit |
| `Shift+Enter`, `Alt+Enter` | newline |
| `!` | at an empty composer, enter shell mode; the `!` is not inserted |
| `Backspace` at the start of a shell command | leave shell mode |
| `Esc` | leave shell mode, or dismiss a popup or the quit confirmation |
| `Tab` | complete the selected slash command or model argument |
| `Enter` | submit; on a slash completion, run the completed command |
| `Up`/`Down` | history at the buffer edges, line motion inside a multi-line composer; navigate an open popup |
| `PgUp`/`PgDn` | scroll the transcript; PgUp pauses follow, PgDn at the bottom resumes it |
| mouse wheel | scroll the transcript; PgUp semantics, so scrolling up pauses follow |
| click `+ …` | expand or collapse one turn's commands, thoughts and reads; click an item for its details |
| click an image preview | open the enlarged viewer; click, `Esc` or `Enter` closes it |
| `^U` | kill the buffer to the kill ring and system clipboard |
| `^Y` | yank from the system clipboard, falling back to the ring |
| `^V` | save a copied image from the system clipboard under the state images directory and preview it inline |
| `^K` | kill to end |
| `^W`, `Ctrl+Backspace`, `Alt+Backspace`, `^H` | delete word backward |
| `^C` | abort a running turn; idle, show the quit confirmation |
| `^C` twice | quit |
| `^L` | clear and redraw the terminal |
| `^X` | unbound |

The composer matches irciii spacing and darkens its border only while a sent
history entry is shown (the unsent composer draft keeps the normal primary
colour). It supports bracketed paste and mouse-wheel scrolling over the
transcript. Drag to select transcript text: releasing copies it immediately.
Double-click copies a word, triple-click copies the wrapped line or block, and
Shift+click extends the selection. Wheel and page keys cancel it.
`^U`/`^Y` use arboard plus an OSC 52 fallback.

The composer's border says where the line will go: blue for `/` commands, a
lighter blue for `,` Scheme, purple in shell mode, and the prompt colour
otherwise. Slash commands, Scheme and shell commands never reach the model.

### Image previews

Ghostty implements the Kitty graphics protocol with Unicode placeholders, so
intron renders previews directly in the transcript using ordinary text cells.
A standalone Markdown image in an assistant reply (`![alt](docs/shot.png)`)
previews a local PNG, JPEG, GIF or WebP relative to the focused project root.
`/image PATH` and the Scheme bridge `(image/preview! "PATH")` append the same
preview block; a comma line can show an image on disk without sending anything
to the model. `^V` reads a copied bitmap from the system clipboard, saves it
under the intron state `images/` directory and previews it as `pasted image`.
Click any preview to open the enlarged viewer in a centred modal; click again
or press `Esc`/`Enter` to close it.

Previews are transmitted once as a preview-sized PNG with a virtual placement
(`U=1`) and drawn as `U+10EEEE` placeholder cells whose foreground colour is
the image id and whose combining diacritics give the cell's row and column.
Scrolling and clipping therefore move the image with the text. Terminals
without the protocol (or with `INTRON_IMAGE_PROTOCOL=none`) keep Markdown
image source as prose, and `/image` explains what it needs. Detection accepts
Ghostty (`TERM_PROGRAM=ghostty`, `GHOSTTY_RESOURCES_DIR`), Kitty and WezTerm;
`INTRON_IMAGE_PROTOCOL=kitty|none` overrides it. A missing or undecodable local
file becomes a visible `[image unavailable: …]` line.

Press `!` at an empty composer to enter shell mode. The `!` is invisible: the
border changes and the buffer is the command, so type `pwd` and press Enter. An
empty Enter or Backspace at the start of the command leaves the mode without
running anything. The command runs in the session directory (or a focused
project root) through the same `bash` tool the model uses, with the same timeout
and output cap.

The result is one compact panel: the command in the top rule (`$ pwd`, with no
`!`) and the output inside, already visible, so nothing needs a click. Failures
use the error colour in the border. It is not sent to the model, so a loud
command costs no tokens. `^C` aborts a running command.

## Working directory and status

A session's relative root is the directory you start intron in. Registered
projects are an optional overlay: `project_focus` switches the root and
`project_list` shows them, but tools and shell-mode commands never fall back to
an implicit scratchpad directory.

The row below the composer is assembled from status items. By default the
spinner is the only thing on the left; everything else is right-aligned:
`~/project · ses_… · 123.4K (24%) · ⏱ 6m 55s`. The path, session id, context
total and plugin items are all status items, and a plugin can override any of
them by id. The line inside the composer is
`Build · thinking · model · provider · effort`.

Built-in below items are `path` (right, order 10), `session` (right, 20),
`context` (right, 30) and `follow` (right, 40; it only emits
`PgDn to follow` while follow mode is paused). Built-in composer items are
`agent` (10), `activity` (20), `model` (30), `provider` (40) and `effort` (50).
The spinner is not a text item: it stays pinned to the left and reserves its
widest frame. On a narrow terminal the right block keeps its rightmost items:
the path drops first, then the session, rather than clipping the context and
plugin timers.

The activity colour follows the state: orange while the model is thinking,
green when idle or done, purple while a `!` line runs, and blue while follow
mode is paused. A `Copied N chars` confirmation is a transient centred toast
over the status row, not a left-hand status item.

## Scripting

```scheme
(define-tool "now"
  (description "the current time")
  (group "clock")
  (execute (lambda (args call-id) (host/now))))

(set-hook! "before-tool-call"
  (lambda (name args) #f))

(register-command! "clear" "clear the transcript" (lambda (args) #f))
(register-key! "C-x" (lambda () #f))
(image/preview! "docs/screenshot-chat.png")
(register-status-item! "below" "mode" "right" 50 (lambda () (host/mode)))
(register-pane! "todo" (lambda () '("todo: 0/0")))
(register-prompt-section! "project" 80 "project facts here")
```

`register-status-item!` addresses a status item by region (`"below"` or
`"composer"`), side (`"left"` or `"right"`; ignored for composer items) and
order. Registering a built-in id such as `path`, `context` or `model` overrides
that item; an empty text hides it. `(unregister-status! "path")` removes the
current plugin's override, so the built-in default returns. An override belongs
to the plugin that registered it and disappears on `,plugins-reload`. The older
`(register-status! name row side proc)` still works: it lands in the below
region, keeps `row` for compatibility, honours `side`, and takes the next
registration order after the built-ins.

A comma line in the TUI evaluates in the live image. Registrations it makes
belong to the current agent (the root conversation), so `,scope clear agent`
discards an experiment without touching plugins or `init.scm`. The agent's
`eval` tool is turn-scoped: what it registers is removed when the run ends, even
on an error, unless it passes `persist: true`. `,scope` lists the current owner
and the registration counts.

Omit `parameters` from `define-tool` when a tool takes no arguments:
`register-tool!` supplies the empty object schema. An explicit empty object is
`(parameters '((type . "object")))`, and `(properties)` is accepted as the
empty object it means. For arguments, `properties` is an alist and `required`
is a flat list of names:

```scheme
(parameters
  '((type . "object")
    (properties (("text" . (("type" . "string")))))
    (required ("text"))))
```

This becomes `{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}`.
The bridge understands the shorthand, so `()` under `properties` and a
one-element `required` list no longer produce normalization warnings; missing
defaults are debug-level, while a genuinely wrong JSON kind stays visible. See
[docs/plugins.md](docs/plugins.md#tools) for nested schemas and the validation
rules.
`,r PATH` re-evaluates one source; `,swap` re-evaluates every loaded source.

A shell-mode command is the shell next to the transcript: press `!` at an empty
composer, type `cargo test`, and press Enter. It runs in the session directory
through the `bash` tool and prints one compact output panel without prompting the
model.

## Plugins

A plugin is a Scheme file in `~/.config/intron/plugins`. It is loaded after
`init.scm` and registers the same capabilities as the kernel plus events,
screen regions, a spinner and composer edits. On first boot intron seeds
[`spinner-blips.scm`](assets/plugins/spinner-blips.scm), the orange firework
spinner that reads its colour from the palette, and
[`turn-timer.scm`](assets/plugins/turn-timer.scm), the live
`⏱` segment on the right of the row below the composer. A `.seeded` marker
means a plugin you delete stays deleted.

```scheme
(define-plugin
  "turn-timer"
  "A live timer for the current turn"
  (let ((started #f))
    (register-event! "run-start"
      (lambda (event) (set! started (host/millis))))
    (register-slot! "composer" "turn-timer"
      (lambda () (if started "⏱ running" "")))
    (lambda () #f)))
```

A note that should scroll with the transcript and survive a restart is a
persisted history entry, not a slot:

```scheme
(history/append! "Brief" "The parser and its tests changed")
```

```sh
,plugins          # list loaded plugins and errors
,plugins-reload   # re-read the directory and re-run every setup
```

Ports of the OpenCode plugins in `~/Projects/garden/agency` live in
[`examples/plugins`](examples/plugins): cut-paste, turn-timer, session-activity,
session-location, turn-brief, history-notes, terminal-title, spinner-blips and a
sessions-overview stand-in for subagent-meta. [`docs/plugins.md`](docs/plugins.md)
documents the event table, slots, history notes, composer bridges, storage and
model calls.

## Capture and visual validation

```sh
just shot                       # VHS tape -> GIF -> last frame PNG
just capture                     # tmux text and ANSI capture
```

The capture tools are pinned in the devshell: VHS, tmux, ffmpeg, ImageMagick,
fontconfig and JetBrains Mono Nerd Font. VHS 0.12 records a GIF; the PNG is the
last coalesced frame. Open the PNG before claiming the UI works.

## Security

There is no sandbox. `eval` is more dangerous than `bash`: it runs in the
process holding credentials and the terminal, and can redefine the harness.
Run intron in a container if that matters.

## Development

```sh
just fmt
just lint
just test
just ci
just shot            # VHS screenshot from screenshots/chat.tape
just capture         # tmux text capture
```

`AGENTS.md` has the extension contracts and the known scheme-rs deviations.

## Status

intron-rs has a working baseline and most of its runtime surface:

- **Working:** TUI, one-shot `-p`, JSON events, sessions and forks, projects and
  focus, skills, recaps, OpenCode and mock providers, all base tools, project
  and session tools, live Scheme registries, `serve`/`attach`/`supervise`,
  restart supervision, slash-command completion, the model picker, history,
  kill ring, clipboard, quit confirmation, screenshots and Nix packaging.
- **Next:** zero-downtime rollout with inherited sockets and probation,
  session switching over the protocol, source/image registry, MCP groups, and
  a full transcript renderer with grouping and promptui-markdown.
- **Deviation:** scheme-rs cannot interrupt a tight evaluator loop, so a
  runaway eval is bounded by the supervisor, not by fuel.

A failed run leaves the input usable and names the reason:

![error state](docs/screenshot-error.png)

### Completion and model picker

Type `/model haiku` and the composer ranks the provider's model ids in a fuzzy
popup: exact, prefix and substring matches come before a subsequence, the
current provider wins a tie, and catalog order breaks the rest. `Enter` applies
the selected (or best) model immediately; `/model` with no argument and
`Enter` opens the full picker. A trailing space after a model shows its
advertised reasoning-effort levels, and `/model haiku high` sets both in one
line. `/effort` with no argument opens the same list for the current model;
`/effort high` sets it directly. The choice is remembered per model in
`settings.json`, and a new model starts at its advertised default.

![slash command popup](docs/screenshot-popup.png)

![model picker](docs/screenshot-model-picker.png)

### Quit confirmation

![quit confirmation](docs/screenshot-quit.png)

## Subagents

`subagent` is a normal tool with an asynchronous contract. It creates a child
session (a child index entry and a `SessionHeader` with `parentId`, `agent` and
`description`), starts the child on a background task, and returns before the
child has finished. The result is not the tool response. When the child goes
idle, the parent session receives a synthetic user message:

```text
<background-result kind="subagent" sessionID="intr_…" state="completed" description="review parser">
The child's final text.
</background-result>
```

`state` is `completed` or `error`; a child that produced no prose reports
`Subagent completed without a text response.` The parent then runs again and
answers the result. If the parent was already busy, the envelope joins the
steering queue and is appended exactly once when the parent drains it. The UI
shows a compact `subagent started/completed/failed` line instead of a fake user
bubble.

The child starts with the parent's model and reasoning effort, plus a fresh
message context and a prompt section naming the child and its task. Passing
`model` overrides the model and resolves its advertised effort. `sessionID`
continues an existing direct child and rejects a session that does not belong to
the current parent. The child gets the same tools as its parent, minus
`subagent` at the depth limit.

| Setting | Default | Meaning |
|---|---|---|
| `subagentDepth` / `subagent-depth` (`maxDepth` is an alias) | `1` | Generations of nesting. The root is depth 0; a child at `subagentDepth` has no `subagent` tool. |
| `subagentConcurrency` / `subagent-concurrency` | `4` | Children allowed to run at once. Extra spawns queue; every tool call still returns immediately. |

Aborting the parent cancels its running child tree: each child records
`run_end: aborted` and is marked cancelled instead of starting a new parent run.
Child sessions appear in the session index for a future overview. Deferred: the
agent overview and focus UI, recovery of interrupted children after a restart,
and a shared rate-limit governor across parent and children.

## Persisted settings

`/model`, `/provider`, `/model NAME`, `/model NAME EFFORT` and `/effort LEVEL`
write `~/.config/intron/settings.json`. A later run starts with that model,
provider and per-model effort; command-line flags still override them for one
run. The `modelEffort` map keys are full `<provider>/<model>` ids.

`,` settings are persisted too. `,set tableStyle rounded` and
`(host/set-setting! "tableStyle" 'rounded)` change the border style of the
table that is streaming and save it for the next run. The accepted keywords are
`light`, `rounded`, `heavy`, `double`, `mixed`, `minimal` and `ascii`; `rounded`
is the default. A live change re-lays out the reply that is currently streaming;
earlier replies keep the style they were drawn with. `,settings` and the worker
`state_json` report the current value as `tableStyle`.

The whole interface palette derives from four base colours. They are ordinary
settings, so both forms work and both persist:

```sh
,set colorOrange "#ff8800"
(host/set-setting! "colorOrange" "#ff8800")
```

| Setting | Default | Drives |
|---|---|---|
| `colorOrange` / `color-orange` | `#fab283` | composer, headings, running status, command activity, spinner |
| `colorGreen` / `color-green` | `#7fd88f` | idle/done status, reads, inline code |
| `colorBlue` / `color-blue` | `#5c9cf5` | secondary text, tables and code borders, tool activity, paused status |
| `colorPurple` / `color-purple` | `#9d7cd8` | edits, shell status and the `!` composer, accents |

`modelEffort` is a map from full model id to level, written by `/effort` and
`/model NAME EFFORT`. It is readable as a setting too; the keyboard commands
are the supported way to write it. `subagentDepth` and `subagentConcurrency`
are persisted as counts; `,set subagentDepth 2` and
`,set subagentConcurrency 1` take effect for the next spawn. A count may be
written as an exact Scheme integer, which reaches JSON as `2.0`.

Values are `#rrggbb` or `#rgb` and are validated on write. A live change rebuilds
the theme: the composer, popups, status and the reply that is currently
streaming update at once; earlier replies keep the colours they were drawn with,
because their spans are already part of the transcript. Red stays the semantic
error colour and deliberately does not follow a base colour. The seeded spinner
reads `(host/palette)` when it loads, so a palette change applies to it after
`,plugins-reload` or a restart.

## License

MIT
