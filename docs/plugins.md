# Scheme plugins

A plugin is a Scheme file in `~/.config/intron/plugins`. On first boot intron
creates that directory and seeds `spinner-blips.scm` (the default spinner)
and `turn-timer.scm` (the right-hand `⏱` status segment). The first boot writes
a `.seeded` marker, so a default plugin you delete stays deleted.

A plugin is a `.scm` file or a directory with a `plugin.scm`. Files are loaded in
name order after `init.scm`, so a plugin can use the helpers you already have.
There is no build step and no restart: `,plugins-reload` tears every plugin
down, clears its registrations and loads the directory again.

```
~/.config/intron/
├── init.scm
├── plugins.json          # per-plugin options
└── plugins/
    ├── spinner-blips.scm # seeded on first boot
    ├── turn-timer.scm    # seeded on first boot
    ├── .seeded           # do not re-add removed defaults
    └── my-plugin.scm
```

## A plugin

```scheme
(define-plugin
  "turn-timer"
  "A live timer for the current turn"
  (let ((started #f))
    (register-event! "run-start"
      (lambda (event) (set! started (host/millis))))
    (register-event! "run-end"
      (lambda (event) #f))
    (register-status! "turn-timer" 2 "right"
      (lambda ()
        (if started
            (string-append "⏱ " (number->string (host/millis)) " ms")
            "")))
    (lambda () #f)))  ; teardown
```

`define-plugin` expands to `(register-plugin! id description (lambda (context) ...))`.
Setup runs once, receives an alist `((id . "turn-timer") (options . ...))`, and
returns a teardown procedure or `#f`. The teardown runs on `,plugins-reload`
and when the user reloads all extensions with `,swap`.

`,plugins` lists what loaded and what failed:

```text
spinner-blips — A red Knight Rider blip that sweeps three times each way (loaded)
```

## Capabilities

Everything is registered; adding a capability never means editing a
dispatcher. The base kernel already provides tools, hooks, commands, keys,
status items and panes. Plugins add:

| Registration | Effect |
|---|---|
| `(register-event! name proc)` | Observe an agent event. Any number may subscribe; `"*"` observes all. |
| `(register-slot! region name proc)` | Contribute lines to the `footer` (below the transcript) or `composer` (above the prompt). |
| `(register-spinner! frames interval-ms)` | Replace the status animation. Frames is a list of strings. |
| `(spinner-frame-colors! flat-colors)` | Per-cell `#rrggbb` colours for every frame, as one flat list; the cell width comes from the frames. |
| `(spinner-color! "#ff4d3d")` | The fallback colour for frames without per-cell colours. |
| `(register-plugin! ...)` | Declare a plugin (usually via `define-plugin`). |

The seeded `spinner-blips` plugin calls `(host/palette)` in its setup and uses
the configured `orange`, `orangeShades` and `orangeInactive` instead of a
hard-coded orange. It reads the palette when it loads: after changing
`colorOrange`, run `,plugins-reload` (or restart) to recolour the animation.

The existing registrations work inside a plugin too, with the plugin recorded
as their owner so reloads can remove them:

```scheme
(register-command! "brief" "Summarize the session" (lambda (args) ...))
(register-key! "C-u" (lambda () (composer/kill-line-start!) #f))
(register-status-item! "below" "mode" "right" 50 (lambda () (host/mode)))
(register-pane! "todo" (lambda () '("todo: 0/0")))
```

`footer` and `composer` slots are plain lines and are capped at six lines
each. Status items, panes and slots are sampled every 400 ms, so a timer
updates a few times a second without a Scheme ticker.

## Persisted history notes

A slot is sampled and disappears on restart. `(history/append! title text)`
adds a note to the session itself: it scrolls with the transcript, is replayed
in order with the messages after a restart, and is never sent to the model.

```scheme
(history/append! "Brief" "The parser and its tests changed")
```

An image on disk is shown in the transcript with `(image/preview! path)`. The
bridge queues the path for the UI and returns immediately; it is not a session
entry and never reaches the provider. In terminals without the Kitty graphics
protocol it produces a note instead of a preview.

```scheme
(image/preview! "docs/screenshot-chat.png")
```

The title is the short accent label; the text is the full body. The whole body
is stored, but the TUI draws at most three rows: the title row plus two muted
body rows, with an ellipsis when the body is longer. A wider terminal can show
the same stored note again without having lost the rest.

Only `init.scm` and plugin code may append. The model's `eval` tool is rejected,
including with `persist: true`, so a note cannot be written by the model from
inside a run. A `,expr` REPL form is Agent scope and is rejected too; a plugin
tool runs in the scope of the plugin that registered it, so it counts as plugin
code. The entry records the plugin id as its `source`; an `init.scm` note has
no source.

The host has no session handle. `(history/append! ...)` queues the note and the
worker appends it after the event dispatch, run boundary or eval that produced
it, then emits a `history` event for the UI. The queue is taken as a batch under
one lock, so a note is persisted once. The TUI tracks entry ids across replay
and the live event, so resuming a session cannot show the same note twice.
Plugins do not receive the `history` event; it is a UI notification, and
dispatching it back would let an `"*"` subscriber append forever.

`history` is deliberately not a footer region: a footer would not scroll, and a
note that is part of the session should survive `,plugins-reload` and a
restart. A reload removes plugin registrations, not notes already written.

## Status items

Every built-in status component is an addressable item with a stable id, a
region, a side, an order and a text procedure. The row below the composer and
the line inside it are assembled from the same model.

| Id | Region | Default side | Order |
|---|---|---|---|
| `path` | `below` | right | 10 |
| `session` | `below` | right | 20 |
| `context` | `below` | right | 30 |
| `follow` | `below` | right | 40 |
| `agent` | `composer` | left | 10 |
| `activity` | `composer` | left | 20 |
| `model` | `composer` | left | 30 |
| `provider` | `composer` | left | 40 |
| `effort` | `composer` | left | 50 |

All built-in below items are right-aligned: the spinner is the only thing on
the left by default. `follow` only emits `PgDn to follow` while follow mode is
paused. The spinner is not a status item; it stays plugin-provided and pinned
to the left.

`(register-status-item! region name side order proc)` registers by explicit
region and order:

```scheme
;; Override the path text; it stays on the right.
(register-status-item! "below" "path" "right" 10
  (lambda () (string-append (host/cwd) ":" (host/mode))))

;; A custom composer item between the model and provider.
(register-status-item! "composer" "clock" "left" 35
  (lambda () (host/now)))

;; Hide a built-in with an empty text.
(register-status-item! "below" "session" "right" 20 (lambda () ""))

;; Restore the built-in default: remove this plugin's own override.
(unregister-status! "session")
```

An override replaces the built-in with the same id and region: its text, side
and order all win. An empty text hides the item. A new id adds another item.
Overrides are owned by the registering plugin, so a plugin cannot unregister
another plugin's or init's item, and `,plugins-reload` drops the overrides and
restores the built-ins. On a narrow terminal the right block keeps its
rightmost items: the path drops first, then the session, before context and
plugin timers are clipped.

The old `(register-status! name row side proc)` remains supported. It maps to
the `below` region, keeps `row` for compatibility, honours `side`, and defaults
its order to the next registration after the built-ins. Rows 1 and 2 no longer
mean separate lines; the item's `order` places it. An existing `init.scm` that
registered `mode` as row 2 left keeps it on the left until that registration is
changed to the right side; the generated default already uses the right.

The composer line shortens the `model` item first when it is too wide; if the
model is hidden or cannot absorb the overflow, the line truncates at its end.
The `Copied N chars` confirmation is a transient centred toast over the below
row, not a status item.

## Tools

`define-tool` registers a Scheme procedure as a model tool:

```scheme
(define-tool "repo-status"
  (description "Show the short git status")
  (execute (lambda (args call-id) (host/cwd))))
```

A tool with no arguments should omit `parameters`; `register-tool!` supplies
the empty object schema strict providers expect. An explicit empty object is
`(parameters '((type . "object")))`.

`properties` is an object. Scheme has one empty sequence, so an empty object is
written as the empty list:

```scheme
(parameters '((type . "object") (properties)))
```

The bridge knows the key, converts that `()` to `{}`, and adds an empty
`required` array without a normalization warning. `required` is a flat list of
property names, not an alist, and a property schema is a nested alist:

```scheme
(define-tool "read-config"
  (description "Read one config key")
  (parameters
    '((type . "object")
      (properties (("key" . (("type" . "string")))))
      (required ("key"))))
  (execute (lambda (args call-id) ...)))
```

This registers
`{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}`.
A nested object keeps its own `properties` and `required`:

```scheme
(parameters
  '((type . "object")
    (properties (("options" . (("type" . "object")
                               (properties (("depth" . (("type" . "integer")))))
                               (required ("depth"))))))
    (required ("options"))))
```

The bridge accepts the shorthand above as well as `(required . ("key"))`; a
one-element wrapper such as `(required ("key"))` becomes `["key"]`, never
`[["key"]]`, and the extra parentheses in `(properties (("key" . schema)))` do
not turn the object into an array. Omitting `type`, `properties` or `required`
and using `()` for the two container keys are benign defaults: they are logged
at debug level and do not warn. Replacing a value of the wrong JSON kind is
lossy and remains visible. For deeply nested or unusual schemas,
`host/json-parse` is still the unambiguous escape hatch:

```scheme
(define-tool "read-config"
  (description "Read one config key")
  (parameters
    (host/json-parse "{\"type\":\"object\",\"properties\":{\"key\":{\"type\":\"string\"}},\"required\":[\"key\"]}"))
  (execute (lambda (args call-id) ...)))
```

`parameters` is validated after normalization. The root must be an object with
`type: "object"` when `type` is present; `properties` must map names to schema
objects; `required` must name properties that exist; `enum` must be non-empty;
`items` must be a schema object; `additionalProperties` is a boolean or schema;
`oneOf`/`anyOf`/`allOf` are non-empty arrays of schemas. A failure raises from
`define-tool` with the tool name and a dotted path such as
`properties.options.properties`, so a plugin fails at setup and shows the
reason in `,plugins` instead of breaking the next model request. `,tools` marks
a Rust tool whose schema failed validation with `!! name: invalid schema at ...`.

### Registration scopes

Every registration records an owner, and the owner decides what clears it:

| Scope | Created by | Cleared by |
|---|---|---|
| `init` | `init.scm`, boot defaults | never from Scheme |
| `plugin:<id>` | a plugin's setup | `,plugins-reload` |
| `agent:<id>` | `,expr` and the root conversation | `,scope clear agent` |
| `turn:<id>:<n>` | the model's `eval` tool | the end of every run |

`,plugins-reload` removes only plugin-owned registrations and keeps init,
agent and turn ones, so a reload does not throw away a live experiment.
`,scope` prints the current owner and the registration count per scope.
`,scope clear agent` and `,scope clear turn` remove a scope; Scheme can do the
same with `(host/clear-scope! 'agent)` and `(host/clear-scope! 'turn)`.
`init.scm` is only evaluated at boot, so its registrations cannot be cleared
from Scheme. A child agent has its own `agent:<child>` scope, so its
registrations are cleared when it ends and never touch the parent's.

A procedure called through `call_as` (commands, keys, status items, hooks,
events and slots) registers as its plugin. A REPL form registers as the session.
Only the model's `eval` tool registers as the turn, and only when it does not
pass `persist: true`; a persisted change is appended to `init.scm` and replayed
at startup.

## Transcript activity

The TUI groups each assistant turn's thoughts and tool calls into one
`TurnActivity` from promptui. The collapsed line (`+ 3 commands, 2 thoughts, 1 read`) is clickable; expanding it lists the items, and expanding an item
shows its output or reasoning. This is the same component the OpenCode plugins
imitate by hand. Plugins observe the same `message-update`, `tool-start` and
`tool-end` events that feed it.

The activity spans every tool-only turn until new assistant prose arrives. That
keeps a long tool loop as one summary instead of a stack of `+ 1 command`
lines; new prose closes the phase and starts the next summary below it.

## Events

The event names and payloads mirror OpenCode's session events where the
concepts line up. Every payload is an alist; `(assoc "key" event)` returns a
pair, or `#f`.

| Name | Payload |
|---|---|
| `run-start` | `sessionId` |
| `turn-start`, `turn-end` | `turn` |
| `message-start`, `message-end` | `message` (the serialised message) |
| `message-update` | `messageId`, `update` (`type` is `delta`, `thinkingDelta`, `toolCallStart`, ...) |
| `tool-start` | `toolCallId`, `name`, `arguments` |
| `tool-end` | `toolCallId`, `name`, `result`, `durationMs` |
| `run-end` | `reason`, `turns`, `message`, `outcome` |
| `limit-reached` | `turns`, `maxTurns`, `message`, `hint`, `outcome` |
| `agent-end` | — |
| `error` | `message` |

`outcome` is `succeeded`, `failed` or `interrupted`, matching OpenCode's
`session.execution.*` result. A turn that ends with `done`, `hook` or
`terminated` succeeds; `aborted` is interrupted; an error or limit is failed.

Event procedures run on their own ordered task, away from the keyboard and the
draw loop. A procedure that calls the model can take its time; later events
wait for it. This is deliberate: a timer and a brief see the same order the
agent produced.

Streaming `message-update` deltas are coalesced to one dispatch per 100 ms.
They are an activity signal, not a token feed; a plugin that wants every token
can read the session file with `session/transcript`. Every structural event
(`run-start`, `tool-start`, `tool-end`, `run-end`, ...) is unthrottled. The
`history` event is UI-only and is not dispatched to plugins.

## Composer

A key handler can read the composer and queue edits. The UI applies the edits
through the same controller a physical key uses, so history, the kill ring and
the clipboard agree.

| Bridge | Meaning |
|---|---|
| `(composer/text)` | The current buffer. |
| `(composer/cursor)` | `((row . n) (col . n))`. |
| `(composer/selection)` | The selected text, or `#f`. |
| `(composer/insert! text)` | Insert at the cursor. |
| `(composer/set-text! text)` | Replace the buffer. |
| `(composer/kill-line-start!)` | Cut to the start of the line (kill ring + clipboard). |
| `(composer/kill-line-end!)` | Cut to the end of the line. |
| `(composer/yank!)` | Paste the system clipboard, falling back to the kill ring. |
| `(composer/clear!)` | Clear the buffer. |

`examples/plugins/cut-paste.scm` is the Scheme version of OpenCode's
`cut-paste`: `C-u`, `C-k` and `C-y`. A Scheme key binding wins over the native
binding, so the plugin can replace it without a config flag.

## Model, title and transcript

| Bridge | Meaning |
|---|---|
| `(host/generate-text prompt [model])` | One stateless request through the configured provider. No session is created and nothing is added to the conversation. `model` is a `provider/model` id; `""` uses the current model. Raises on failure. |
| `(host/try-generate-text prompt [model])` | The same request, but returns `((ok . #t) (text . "..."))` or `((ok . #f) (error . "..."))` instead of raising. Use this when a pending state has to be cleared. |
| `(host/terminal-title! text)` | Set the terminal title on the next frame. Control characters are stripped and the text becomes one line. |
| `(host/notify text)` | Add a transient system note to the transcript. It is not persisted; use `history/append!` for a note that scrolls and replays. |
| `(image/preview! path)` | Show a local image inline in Ghostty/Kitty terminals. Relative paths use the focused project root. Presentation only; nothing is persisted or sent to the model. |
| `(history/append! title text)` | Append a persisted note. Init and plugins only; the TUI caps the drawn block at three rows. |
| `(session/id)` | The current session id. |
| `(session/transcript max-chars)` | A compact transcript of the current turn: user prompts, assistant prose and one-line tool calls, truncated in the middle when long. |
| `(session/list)` | All sessions from the index. |
| `(session/messages id)` | One session's context messages. |
| `(host/millis)`, `(host/now)` | Wall-clock milliseconds and an ISO timestamp. |
| `(host/cwd)`, `(host/model)`, `(host/mode)` | The focused root, model and mode. |
| `(host/settings)`, `(host/set-setting! "tableStyle" 'rounded)` | Read settings, or persist one. Table border keywords: `light`, `rounded`, `heavy`, `double`, `mixed`, `minimal`, `ascii`. Palette keys: `colorOrange`, `colorGreen`, `colorBlue`, `colorPurple` (also kebab-case), values `#rrggbb` or `#rgb`. |
| `(host/palette)` | The four base colours and the semantic colours derived from them as an alist: `orange`, `green`, `blue`, `purple`, `primary`, `secondary`, `accent`, `success`, `info`, `warning`, `error`, `text`, `muted`, `bg`, `panelBg`, `elementBg`, `border`, plus `orangeShades` and `orangeInactive` for the seeded spinner. Values are `#rrggbb` strings. |

Set a model in `plugins.json`. There is no default, so a plugin never spends
money unless you asked it to:

```json
{
  "turn-brief": { "model": "opencode-go/claude-haiku-5-5" },
  "terminal-title": { "model": "opencode-go/claude-haiku-5-5" }
}
```

## State and options

| Bridge | Meaning |
|---|---|
| `(plugin/id)` | The plugin whose procedure is running. |
| `(plugin/option key)` | A value from `plugins.json` for this plugin. |
| `(plugin/options)` | The whole option object. |
| `(plugin/storage-get key)` | A persisted JSON value for this plugin, or `#f`. |
| `(plugin/storage-set! key value)` | Persist a value under `~/.local/state/intron/plugins/<id>.json`. |

`turn-timer.scm` keeps its clock in a lexical variable; `terminal-title.scm`
keeps the rolling summary in storage, so the thread survives a restart.

## Ports of the OpenCode plugins

The plugins in `~/Projects/garden/agency/plugins/authored` map onto this
surface. The working ports are in [`examples/plugins`](../examples/plugins);
`history-notes` is intron-specific and shows the generic history API without a
model:

| OpenCode plugin | intron port | Notes |
|---|---|---|
| `cut-paste` | `cut-paste.scm` | Same keys. The native binding already exists; the Scheme binding overrides it. |
| `turn-timer` | `turn-timer.scm` | A right-hand status segment; per-session turns collapse to the one live session. |
| `session-activity` | `session-activity.scm` | Tool verbs and `Composing…` from the event stream. |
| `session-location` | `session-location.scm` | cwd and git branch above the composer; refreshed at run boundaries. |
| `turn-brief` | `turn-brief.scm` | `run-end` + `session/transcript` + `host/generate-text`; persisted history note. |
| `history notes` | `history-notes.scm` | No model: `run-end` and `/note` use `history/append!` directly. |
| `terminal-title` | `terminal-title.scm` | Rolling summary in plugin storage + `host/terminal-title!`. |
| `spinner-blips` | `spinner-blips.scm` | The default spinner; seeded into the config dir. |
| `subagent-meta` | `sessions-overview.scm` | intron has one live session and no subagents yet; the port shows the recent-session table the primitives support. |

The OpenCode plugins sometimes inject nodes into host-owned renderables. intron
does not expose its widget tree; the equivalent surface is the registered slot,
status row, panel regions and persisted history notes. A port uses a slot where
OpenCode walks the render tree, or `history/append!` when the node should
scroll and survive a restart.

## Limits

- One process has one Scheme image. Plugins are serialized by the interpreter
  lock; a runaway procedure blocks later plugin work but not the keyboard or
  the draw loop.
- Event procedures are awaited in order. A slow model call delays later events
  (and the status sampler) for that turn.
- `host/generate-text` has a 60-second timeout and no streaming. It uses the
  current provider and the model you name.
- Slots are plain single-style lines. There is no per-cell colour or custom
  renderable injection.
- A history note is plain text with one accent title. It is persisted whole,
  but drawn as at most three rows; there is no Markdown or per-cell colour.
- intron has no subagent sessions yet, so `subagent-meta` has no exact
  equivalent.
- `,plugins-reload` clears plugin commands, keys, status items, panes, events,
  slots, prompt sections, hooks, providers and tools. Agent and turn
  registrations survive a reload and are removed by `,scope clear agent|turn`.
  A removed override restores the built-in status item.
