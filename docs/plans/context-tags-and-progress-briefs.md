# Context tags and progress briefs

Status: design plan, 2026-12-07. **Design-only: no code in this plan is
implemented, and phases 1-3 must not be started before phase 0 is reviewed.**
Read against intron-rs `201a831` (`chore(docs): Clean up README.md`).

Scope: harness-only session tags, a cumulative progress brief, a dormant
cache-friendly summary session, and lazy generation. The tags are metadata.
They are never messages, never prompt sections, never tool schemas and never
part of `ProviderRequest`. Nothing in this plan may change the bytes intron
sends to a provider.

Code read for this plan:

- `AGENTS.md`, especially "Persisted history notes" and "Background subagents".
- `docs/plans/subagent-overview-acp.md` (history notes, replay, subagent
  ownership, the implemented overview).
- `crates/intron-core/src/session.rs`, `message.rs`, `provider.rs`,
  `event.rs`, `plugin.rs`, `recap.rs`, `subagent.rs`, `settings.rs`,
  `session_index.rs`.
- `crates/intron-agent/src/lib.rs` (context construction, request assembly).
- `crates/intron-server/src/lib.rs` (`run`, `flush_history`, `append_history`,
  `session_entries`, `record_recap`) and `subagent.rs`.
- `crates/intron-ui/src/lib.rs` (`replay_session`, `push_history`, event
  loop, overview open), `history_block.rs`, `subagent_panel.rs`,
  `transcript.rs`.
- `crates/intron-scheme/src/bridges.rs`, `host.rs`, `kernel.rs`, `plugin.rs`,
  `scope.rs`.
- `examples/plugins/history-notes.scm`, `turn-brief.scm`, `turn-timer.scm`.

## Summary of decisions

| Question | Decision |
|---|---|
| Carrier | Append-only `Entry` of the existing `history` kind, with an optional `History.tags` object. No sidecar index, no header tags. |
| Tag shape | Typed `Tags` with `schema`, `kind`, optional `target`/range, `scope`, `visibility`, and a flattened `extra` map for forward compatibility. |
| Provider safety | Tags carry no `message`; `Session::context_messages` keeps only `kind == "message"`; a byte-level invariant test proves the request is unchanged. |
| Retrieval | `TagIndex::from_path` walks only the current leaf path and indexes tagged notes by kind/target/scope. Aggregators never scan message bodies. |
| Summary session | A real child session with `role = "progress_summarizer"`, a fixed system prompt, fixed model/effort, no tools, `NoHooks`, and no `<background-result>` delivery. |
| Summary input | Only progress deltas since a persisted cursor, appended as user messages. Never the parent transcript, tools, file contents or diffs. |
| Summary output | The running cumulative brief is the last assistant message of the summary child. The parent reads it; it is not injected into the parent context. |
| Lazy policy | Tier 0: always a free structured progress tag. Tier 1: answer from tags on attention, no model call. Tier 2: one coalesced summary wave only when attention exists and the brief is stale. Timers default off. |
| Integration | Extend `History` and reuse `pending_history`, `flush_history`, `AgentEvent::History`, `HistoryBlock` and `App::push_history`. Do not add a parallel note path. |

## 0. Problem and current behaviour

The status quo already does the expensive thing this plan replaces. `turn-brief`
(`examples/plugins/turn-brief.scm`) calls `host/try-generate-text` on every
run end with `(session/transcript 12000)`. That bridge re-opens the session
file, compacts up to the last user message, and calls
`generate_request` (`crates/intron-core/src/plugin.rs`), which is a one-shot
`ProviderRequest` with a single user message and no tools. Every brief:

- re-sends a compressed slice of the working context,
- has no stable prefix, because each call is a fresh one-message request,
- throws away the provider's cached prefix,
- costs a model call even when nobody reads the brief.

The desired shape is different:

- Six progress briefs over an hour accumulate in a side channel, not in the
  main context.
- A dormant summary child keeps a stable, append-only conversation and receives
  only the six deltas. Its prefix is cached after the first wave.
- The parent gets one cumulative brief, on demand.
- With no watcher, the harness writes structured deltas for free and spends no
  model tokens.

Two facts about the current code matter for the design:

1. `History` is already exactly the right invisibility primitive. It is an
   append-only entry on the message-tree path, it is never a message, and
   `context_messages` filters it out. Tags should be metadata on that note,
   not a second invisible channel.
1. There is no compaction in intron today. Tags can therefore assume the path
   is the immutable record, with the caveat that a future compaction must treat
   tag targets as advisory rather than rewrite or delete them.

## 1. Tag data model

### 1.1 Options considered

| Option | Pros | Cons | Verdict |
|---|---|---|---|
| Append-only `Entry` (a `history` note with tags) | Fork and path semantics come for free; one writer; ordered with the transcript; replay already walks it; `Entry.kind` is a `String`, so old readers skip it | The transcript file grows; a tag advances the leaf; the UI must filter hidden tags | **Chosen** |
| Sidecar index (a `.tags.jsonl` or `tags` section in `SessionIndex`) | No transcript growth; cheap to query | Duplicates fork/leaf semantics; can desync from the append-only file; loses transcript order; a fork must copy or filter it; two writers or a rebuild on every open | Rejected |
| Header field | Cheap for session constants | Written once; mutation breaks append-only; no target, range or ordering; cannot carry progress | Rejected for tags. A single immutable `role` field is added to the header later for the summary child's identity (section 3.1), not for tags. |

Within the append-only option, there were two sub-options: a new
`Entry.kind = "tag"` with a `tag` field, or `History.tags`. `History` already
owns title, body and source, already has a bridge, an event, a renderer and a
replay path. Section 5 is explicit that we must not invent a parallel note
path. Therefore:

**A tag is a history note with an optional `Tags` object.** A tag that has no
human body is still a history entry with empty title/text and
`visibility: hidden`; the UI does not push a block for it.

If phase 0 shows that most tags are bodyless metadata and the history framing
becomes awkward, the fallback is `Entry.kind = "tag"` with an `Entry.tag`
field. That is a reversible schema decision made after evidence, not now.

### 1.2 Rust shape

```rust
// crates/intron-core/src/session.rs

/// Harness-only metadata on a persisted history note.
///
/// A tag never becomes a Message. It describes the session for the harness:
/// progress, a turn brief, a cumulative summary, an agent identity or cache
/// metrics. `Session::context_messages` ignores every history entry, so a tag
/// cannot reach a provider request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tags {
    /// Tag schema version. A reader must not interpret a newer version.
    #[serde(default = "default_tag_schema")]
    pub schema: u16,
    /// `progress`, `turn_brief`, `cumulative`, `agent`, `cache`, ...
    /// Kept as a string, not an enum, so a newer kind still parses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The entry this tag annotates, or the range it covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TagTarget>,
    /// `session:<id>`, `agent:<id>`, `project:<id>` or `root:<id>`.
    /// `source` on History names the writer; `scope` names the subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Where the tag may surface. Never a provider context.
    #[serde(default)]
    pub visibility: Visibility,
    /// Unknown keys from a newer writer, preserved verbatim.
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, Value>,
}

fn default_tag_schema() -> u16 {
    1
}

/// All fields optional so an unknown future shape still parses.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TagTarget {
    /// A single annotated entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// An inclusive range of entries, in path order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Draw as a history block and replay it. The default preserves the
    /// behaviour of an untagged note.
    #[default]
    Transcript,
    /// Available to the overview / `/whatsup`, not drawn inline.
    Panel,
    /// Harness bookkeeping only.
    Hidden,
    /// A visibility a newer writer invented. Treat as Hidden; never draw and
    /// never forward.
    #[serde(other)]
    Unknown,
}

impl Tags {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            schema: default_tag_schema(),
            kind: Some(kind.into()),
            target: None,
            scope: None,
            visibility: Visibility::Hidden,
            extra: BTreeMap::new(),
        }
    }

    pub fn visible(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    pub fn scoped(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub fn targeting(mut self, target: TagTarget) -> Self {
        self.target = Some(target);
        self
    }

    /// A tag this reader understands. A newer schema is preserved but not
    /// interpreted.
    pub fn is_known(&self) -> bool {
        self.schema <= default_tag_schema()
    }
}

/// The existing persisted note, extended with one optional field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    pub title: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// An untagged note is an old note. `None` is the compatibility default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Tags>,
}
```

`History` gains one field. `History::new`, `history_append` and every existing
caller keep working because the field defaults to `None`.

### 1.3 Persisted shape

A transcript-visible progress note:

```json
{
  "id": "intr_01j...",
  "parentId": "intr_previous_leaf",
  "timestamp": "2026-12-07T10:12:00.000Z",
  "type": "history",
  "history": {
    "title": "Progress",
    "text": "Parser split; 12 tests pass; clippy clean.",
    "source": "harness",
    "tags": {
      "schema": 1,
      "kind": "progress",
      "scope": "session:intr_root",
      "visibility": "transcript",
      "target": { "entry": "intr_run_end_id" },
      "files": ["crates/intron-core/src/session.rs"],
      "turns": 7
    }
  }
}
```

A hidden cursor note written by the summary child into its own session:

```json
{
  "id": "intr_02...",
  "parentId": "intr_child_assistant",
  "timestamp": "2026-12-07T10:13:00.000Z",
  "type": "history",
  "history": {
    "title": "",
    "text": "",
    "tags": {
      "schema": 1,
      "kind": "summary_cursor",
      "scope": "session:intr_root",
      "visibility": "hidden",
      "target": { "entry": "intr_parent_progress_id" }
    }
  }
}
```

Fields:

- `id`, `parent_id`, `timestamp`, `kind` are `Entry` fields and unchanged.
- `history.title` is the short accent label; empty is allowed for a hidden tag.
- `history.text` is the human body; empty is allowed for a hidden tag. The
  existing `history/append!` bridge keeps rejecting empty text; a new bridge
  (section 5.2) does not require a body.
- `history.source` is the writer (`plugin:turn-brief`, `harness`, `init`).
- `tags.scope` is the subject (`session:…`, `agent:…`, `project:…`).
- `target.entry` or `target.from`/`target.to` cover the annotated material.
- `tags.extra` carries kind-specific structured fields (`files`, `turns`,
  `cachedInput`, `model`, `sessionId`, `parentId`, ...).

### 1.4 Schema version and unknown fields

- `tags.schema` defaults to 1. A reader with schema 1 treats `schema > 1` as
  unknown: it may still render `title`/`text` when visibility is transcript,
  but no aggregator interprets its structured fields. It logs at `debug!`, not
  `warn!`.
- Unknown keys inside `tags` are preserved by `#[serde(flatten)] extra`.
- Unknown top-level entry keys are already preserved by `Entry.extra`, so no
  change is needed there.
- Unknown `kind` strings are preserved and ignored by typed aggregators.
- Unknown `visibility` values deserialize to `Visibility::Unknown`, which the
  UI and the harness treat as `Hidden`. This is important: serde's default
  behaviour for an unknown enum variant would fail the whole `History` parse,
  `Session::open` would skip the line with a warning, and the note would be
  lost. `#[serde(other)]` prevents that.
- A future field that is a hard error in a new schema must still deserialize
  as `Value` or an `Option`, never as a required enum.

### 1.5 `context_messages` and the provider-request invariant

The chain, in order:

1. `Session::path()` walks the leaf chain by id and returns entries in order.
   A tag is an ordinary entry on that chain.
1. `Session::context_messages()` keeps `entry.kind == "message"` and clones
   `entry.message`. A tag has `kind == "history"` and `message == None`, so it
   is excluded twice over.
1. `Worker::run` (`crates/intron-server/src/lib.rs`, around the
   `context_messages()` call) seeds `Agent.messages` with exactly that vector.
   During the run, only provider responses and tool results are pushed.
1. `Agent::context_messages` (`crates/intron-agent/src/lib.rs`) prepends the
   rendered `PromptSections` as one system message and appends
   `Agent.messages`. It does not read the session.
1. `Agent::run_turn` builds `ProviderRequest::new(model, session_id, messages)`
   and sets `tools`, `temperature`, `max_tokens`, `effort` and `abort`.
   `ProviderRequest` has no other field that could carry a tag.
1. `SchemeHooks::prepare_request` is a generic extension point and could add
   anything; no intron tag code registers such a hook, and the invariant test
   runs with both `NoHooks` and the normal worker hooks.

The invariant to test:

```
I1  every entry with kind == "history" has message == None
I2  context_messages == path.filter(kind == "message").map(message)
I3  request.messages == [system_prompt?] ++ agent.messages
I4  no tag code writes to prompt_sections, Message.content, Tools or
    ProviderRequest.session_id
I5  appending a tag changes neither messages, tools, system prompt nor
    session_id
⇒   the serialized ProviderRequest is byte-identical before and after a tag
```

The test is intentionally byte-level, not "does not contain the word". It:

1. Runs a scripted turn against the fake provider in
   `crates/intron-server/tests/common/mod.rs` and captures the serialized
   `ProviderRequest`.
1. Appends a tag with a canary body to the same session.
1. Runs the next turn and captures the request again.
1. Asserts the second request's `messages`, `tools` and `sessionId` equal the
   first, and that the canary is absent from the whole JSON.

There is a second, cheaper unit test on the pure boundary: build a `Vec<Entry>`
with a message, a tag and another message; assert
`Session::context_messages` returns only the two messages, in order.

Why this also protects the KV/prompt cache: a provider caches on the prefix of
the wire request. Since the tag changes neither the message sequence nor the
system prompt nor the tool list nor `sessionId`, the prefix is unchanged.
Appending a tag does move the session leaf, but the leaf is a file/ordering
concept, not a request field. The summary child's cache is a separate matter
and is covered in section 3.

### 1.6 Append, fork, replay and compaction

- **Append.** `Session::append` writes one line and moves the leaf to the tag.
  A subsequent message becomes a child of the tag. This is harmless because
  `context_messages` filters.
- **Concurrent append.** All appends go through the session mutex, so a tag
  flush cannot interleave inside a JSON line. It can interleave *between* a
  tool-call message and its tool-result message in path order, which replay
  already tolerates because it skips tool results and draws notes in path
  order.
- **Fork.** `Session::fork` moves the leaf. A tag appended after the fork point
  is not an ancestor of the new leaf and therefore not on the new branch. Tags
  are never copied. A tag's `target` is advisory: a tag may target an entry
  that is not on the current path after a fork; renderers and aggregators skip
  a dangling target, never panic.
- **Replay.** `App::replay_session` already walks `Worker::session_entries` and
  handles `kind == "history"`. Tagged notes need no new branch; only the
  visibility filter (section 5.4).
- **Compaction (does not exist yet).** When it lands, the rule is: never
  rewrite an entry; append a compaction boundary. A tag's `target` range is
  what a compaction may replace with a summary. A tag whose target is dropped
  still exists on the path; aggregators skip it. This plan does not implement
  compaction.
- **Session switch.** Tags belong to the session that wrote them. The
  `pending_history` queue currently carries no session id (section 5.6); phase
  0 hardens that so a late tag cannot land in the newly attached session.

## 2. Tag taxonomy and retrieval

### 2.1 Taxonomy

Start small. A kind is a string; the table is the vocabulary the harness
understands, not a closed set.

| Kind | Body | Visibility | Target | Producer | Purpose |
|---|---|---|---|---|---|
| `progress` | one bounded sentence | `transcript` or `panel` | the run's `run_end` entry, plus `from`/`to` | harness at run end | Free structured delta; feeds the cumulative brief |
| `turn_brief` | one to two sentences | `transcript` | the run's assistant message | `turn-brief` plugin (unchanged) | The existing Brief |
| `cumulative` | the full brief | `panel` | the range of progress tags it covers | summary child result, mirrored optionally | The latest cumulative brief |
| `agent` | empty or short | `hidden` | the first message | harness at session/child creation | Agent id, parent id, model, effort, role |
| `cache` | empty | `hidden` | the assistant message | harness per request (optional) | `Usage.cached`, input/output, model, timestamp |
| `summary_cursor` | empty | `hidden` | the last parent progress tag folded in | summary child | Resume point; never sent to the model |
| `summary_error` | the error | `hidden` | the attempted wave | summary child | Retry/audit without a parent message |
| `decision` | short | `panel` | a message or range | plugin/harness (later) | Reserved for "why" notes |
| `fork_point`, `compaction_boundary` | empty | `hidden` | the fork/boundary entry | reserved | Reserved; not implemented |

Do not add a kind without a producer, a consumer and a retention rule. A kind
with no consumer is dead weight in the transcript.

### 2.2 `TagIndex`

A new module `crates/intron-core/src/tags.rs`:

```rust
use crate::session::{Entry, History, Tags};

/// A snapshot of the tagged history notes on one session path, in path order.
/// Built once per query; every lookup is O(1) or O(matching tags).
#[derive(Debug, Clone, Default)]
pub struct TagIndex {
    notes: Vec<TagNote>,
    by_entry_id: HashMap<String, usize>,
}

#[derive(Debug, Clone)]
pub struct TagNote {
    pub entry_id: String,
    pub timestamp: String,
    pub path_index: usize,
    pub history: History,
    pub tags: Tags,
}

impl TagIndex {
    /// Walk the path once. Messages are tested by `kind` and skipped; their
    /// bodies are never cloned, searched or parsed.
    pub fn from_path(path: &[Entry]) -> Self;

    pub fn is_empty(&self) -> bool;
    pub fn len(&self) -> usize;

    /// Only tags this reader understands, newest last.
    pub fn known(&self) -> impl Iterator<Item = &TagNote>;

    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a TagNote> + 'a;

    /// The newest note of a kind.
    pub fn latest(&self, kind: &str) -> Option<&TagNote>;

    /// Notes after `entry_id` in path order. `None` means from the start.
    /// An id that is not on this path means "from the start": a forked-away
    /// cursor must re-read rather than silently drop progress.
    pub fn since<'a>(&'a self, entry_id: Option<&str>) -> impl Iterator<Item = &'a TagNote> + 'a;

    /// Notes whose target is this entry, or whose range contains it.
    pub fn targeting(&self, entry_id: &str) -> Vec<&TagNote>;

    /// The union of bodies of one kind, in order. The caller decides the
    /// separator and the bound; the index does not concatenate unbounded text.
    pub fn bodies<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a str> + 'a;
}
```

`Session` gains thin accessors so callers do not build an index for a single
question:

```rust
impl Session {
    /// Tagged history notes on the current path, in transcript order.
    pub fn tagged_entries(&self) -> Vec<&Entry>;

    /// A snapshot index of the current path.
    pub fn tag_index(&self) -> TagIndex;
}
```

`Worker` gains:

```rust
impl Worker {
    /// Append a harness tag through the single writer.
    pub fn append_tag(&self, history: History) -> Result<Entry>;

    /// The current path's tag snapshot. Built on demand; the UI calls it when
    /// the panel opens, never per frame.
    pub fn tag_index(&self) -> TagIndex;

    /// The local, model-free progress digest for `/whatsup` and the panel.
    pub fn progress_digest(&self) -> ProgressDigest;
}
```

Complexity and the "no unrelated scan" rule:

- `Session::path()` is O(depth) id lookups; it does not scan the whole file.
- `TagIndex::from_path` is O(depth) and keeps only notes with `tags.is_some()`.
- Every query is O(matching notes). Message bodies are never inspected.
- The index is a snapshot. The UI caches it keyed by `(session_id, leaf)` and
  rebuilds when the leaf changes. No index is stored in the session file.

The one deliberate exception is the *producer*: `RecapFacts::from_path` already
scans messages to compute facts for a recap. Reusing it at run end to produce a
progress delta is a write-side computation, not a retrieval, and it is already
bounded.

### 2.3 Aggregation recipes

- Latest cumulative brief:

```rust
index.latest("cumulative")
     .map(|note| note.history.text.as_str())
```

- Progress deltas since the last cumulative brief: find the newest
  `cumulative` note, read `target.to`, then `index.since(Some(&to))` filtered
  to `kind == "progress"`.
- Deltas since a child's cursor: the cursor is the `summary_cursor` note in
  the child's own path; `index.since(cursor_target)` on the parent path.
- One sentence for the panel header: the count and age of `progress` notes
  after the newest `cumulative`, plus the brief's timestamp. Counts only; do
  not build prose.
- Per-file activity: fold `tags.extra["files"]` over a range. This is why
  structured fields live in `extra` rather than in the human body.

## 3. Dormant summary session

### 3.1 Identity and role

The summary child is a real child session, created by the manager, with an
explicit role so it is never mistaken for a task child:

- `SessionHeader.role: Option<String>` and `SessionInfo.role: Option<String>`
  with `#[serde(default)]`. Old sessions parse unchanged. Value:
  `"progress_summarizer"`.
- `parent_id` is the root session that owns the brief.
- `description` is `progress summarizer`; `agent` is `summarizer`.
- `model` and `effort` are pinned at creation and never follow the live
  selection. Changing them later invalidates the cached prefix; a deliberate
  model change creates a new summarizer generation (section 3.7).
- `SubagentRequest` gains `role: SubagentRole` (default `Task`) or an
  equivalent flag. The manager uses it to skip delivery, skip the overview,
  skip hooks and empty the tool registry.
- `SubagentInfo` does not need a `role` field if `snapshot()` and `running()`
  filter summarizers at the manager boundary. `SessionInfo.role` is still
  required, because the overview's historical merge reads
  `Worker::session_children` from the index and would otherwise list the
  summarizer as an openable child.
- `session_children` should exclude `role == ProgressSummarizer` (or the UI
  filters on `SessionInfo.role`); the child stays in the index for audit and
  for `latest_summary_brief`, but not in the task list.
- `running()` and `snapshot()` must exclude summarizers, or the status row
  will claim a task child is running.
- `cancel_tree` and `cancel_subtree` must **include** summarizers, so a parent
  abort stops a wave.

### 3.2 The stable prefix

The summary session's provider context is, in order:

```text
[system]     fixed role prompt, written once
[user]       progress delta batch 1
[assistant]  cumulative brief 1
[user]       progress delta batch 2
[assistant]  cumulative brief 2
...
```

Rules that make the prefix cacheable:

1. **Never rewrite earlier messages.** The session is append-only, and the
   summary wave only appends.
1. **Never call `Worker::build_prompt`.** It injects the live cwd, session id,
   tool list, settings and Scheme prompt sections. Build a dedicated
   `PromptSections` with one static section:
   - the role,
   - the parent session id and label (stable for the child's life),
   - the output contract ("reply with the complete cumulative brief only"),
   - no timestamp, no model name, no token counts, no live status.
1. **No tools.** An empty `ToolRegistry` means `request_tools_schemas` returns
   an empty vector, `usable_tools` adds no prompt section, and `request.tools`
   is `[]` on every wave.
1. **No hooks.** Use `Arc::new(NoHooks)` from `intron-core::hooks`. A
   `SchemeHooks` run would dispatch plugin events, let `turn-brief` make a
   second model call, and let `history/append!` queue a note against the
   process-wide root session. None of that belongs in a summary wave.
1. **Pin model, effort and session id.** `ProviderRequest.session_id` is the
   summary child's id on every wave.
1. **Do not put volatile text in the system prompt.** Timestamps belong to the
   delta notes and their tag metadata, not the prefix.
1. **Append the assistant reply as-is.** The running brief is the next wave's
   prefix. Reformatting it would break the cache.

`Agent::context_messages` prepends the rendered system prompt and appends
`Agent.messages`. For a resumed summarizer, `Agent.messages` is seeded from
`session.context_messages()`, so hidden `summary_cursor` and `summary_error`
tags are filtered and the model sees exactly the shape above.

The honest caveat: a provider's prompt cache has a TTL. If it expires between
waves, the next wave pays for the summary child's own transcript, not for the
parent's working context, and only when attention triggered the wave. That is
still the intended trade.

### 3.3 Wake protocol

A wave is a normal `Agent::run` with:

- the pinned provider/model/effort,
- `tools = ToolRegistry::new()`,
- `hooks = Arc::new(NoHooks)`,
- `messages = summary_session.context_messages()`,
- `prompt = summary_prompt(parent_id, label)`,
- `events` = a discarded local channel (do not broadcast child deltas),
- `on_message` appending to the summary session,
- `on_run_end` appending to the summary session,
- an abort flag registered with the manager.

Input is a batch of parent progress notes:

```text
PROGRESS 2026-12-07T09:41:00Z
Parser split; 12 tests pass.
---
PROGRESS 2026-12-07T10:12:00Z
Clippy clean; docs updated.
```

- One user message per wave, not one per note, so a burst costs one call.
- Cap the batch by notes (for example 20) and bytes (for example 8 KiB). If
  more notes are pending, the next wave picks up the rest.
- Never include the parent transcript, tool output, file contents, diffs,
  reasoning or the current time beyond the note timestamps.
- Do not repeat the previous brief in the user message. It is already the last
  assistant message and therefore part of the cached prefix.

After the run:

- If the run produced a non-empty assistant message, append a hidden
  `summary_cursor` tag in the summary session targeting the last folded parent
  progress entry id.
- If the run failed before producing a usable message, append a hidden
  `summary_error` tag and leave the cursor unchanged. The next wave re-sends
  those deltas.
- A `StopReason::Length` reply is still stored and the cursor advances: the
  reply is already part of the conversation, and the next wave can extend it.
  Use a strict "short bullet list" prompt and a bounded `max_tokens`.

### 3.4 Cursor and idempotency

- The cursor is a hidden tag in the **summary child's** path, not a field in
  the parent. It survives restart with the child session.
- The cursor stores the parent entry id it last folded in.
- `TagIndex::since` treats a cursor that is not on the parent's current path
  as "from the start". After a parent fork, the summarizer may re-read
  progress notes; duplicates in the summary child's conversation are
  acceptable because that conversation is outside the main context.
- A wave is idempotent enough: re-sending a delta produces a slightly
  redundant brief, not a corrupted transcript.
- Never store the cursor in a user message. It would be sent to the model on
  the next wave and would be part of the cache prefix for no benefit.

### 3.5 How the parent gets only the latest brief

Primary path: **read the child, do not write the parent.**

- `Worker::latest_summary_brief()` finds the summarizer child for the current
  root session (by `role` and `parent_id`), reads its last non-empty assistant
  message, and returns `{ text, updated_at, waves, in_flight, stale }`.
- The read must be read-only. Add `Session::open_read_only(path)` (or a
  `read_tail(path, n)` helper) that parses the header and entries without
  constructing an append writer. The current preview path uses
  `Session::open` and relies on never appending; that is fragile, and phase 2
  should fix the reader rather than copy the pattern.
- The parent transcript never receives a `Message` containing the brief. The
  brief is shown in the overview/panel or by `/whatsup`, and is persisted in
  the summary child.

Optional audit mirror (decide in phase 2): when a wave completes, append a
`cumulative` history tag to the **parent** with `visibility: panel` through
`Worker::append_tag`. This gives the parent one durable record even if the
child file is later removed. It must go through the parent's single writer and
must never be included in a request. The recommendation is to defer this until
the child-tail read proves insufficient.

### 3.6 Manager, ownership, depth and concurrency

Reuse `SubagentManager`; do not build a second manager.

- One summarizer per root session, created lazily on the first qualifying
  trigger. A `summarizers: Mutex<HashMap<root_session_id, SummaryHandle>>` (or
  a `role` field on `ChildHandle` plus a lookup) records identity and state.
- The summarizer is a `role = ProgressSummarizer` child:
  - depth 1 from the root, never spawns (`ToolRegistry::new()`),
  - counts against `subagent_concurrency` only while a wave runs,
  - a wave that cannot acquire a permit is **skipped and marked dirty**, not
    queued behind real work. Real children have priority.
- Delivery: **no `<background-result>`**. The manager's task must branch on the
  role before `background_result`/`deliver_background`. A summary wave that
  delivered an envelope would pollute the parent context and could start a
  parent run, which is exactly what this feature avoids.
- Events: no `AgentEvent::Subagent` for a waveform. The panel polls
  `Worker::latest_summary_brief()` / `summary_state()` on its own tick, or
  refreshes when the UI opens it. If phase 3 wants a live indicator, add one
  event variant and bump the protocol note; do not overload `Subagent`.
- Abort: a parent abort calls `cancel_tree(root)`; the summarizer is included.
  Once a wave has started, closing the panel must **not** abort it. A
  half-written assistant message would poison the "last assistant is the
  brief" invariant and the prefix. Only a parent abort stops a wave.
- Restart: the summarizer is an ordinary child session. A new process finds it
  by `role` + `parent_id`, reads its last assistant message, and resumes from
  the cursor on the next wave. Interrupted-wave recovery stays deferred, as
  with task children.
- Failure: a provider error appends `summary_error` in the child, never a
  parent message, never a panic. The panel shows the last good brief and a
  muted "refresh failed" line.

### 3.7 Growth, checkpointing and cache expiry

The summary child grows by one user delta and one assistant brief per wave.
That is the point: it is the cached state. Bound it:

- Cap the brief length (`max_tokens`) and the delta batch.
- At a checkpoint threshold (for example 200 waves or an estimated 50k
  tokens), start a **new generation**: create a new summarizer child, seed its
  system prompt with the same stable role, and give it one user message that
  contains only the previous cumulative brief plus "continue from here". The
  old child is retained as an audit record; the new one starts a fresh cache
  prefix. This is design-only and not in phase 2.
- The checkpoint switch must be atomic from the panel's point of view: the
  parent looks up "the current summarizer generation", not a hardcoded id.
- Cache expiry is not an error. The next wave simply re-processes the summary
  child's own prefix.

## 4. Lazy generation

### 4.1 Options compared

| Mode | Cost while nobody watches | Latency when the user looks | Prefix reuse | Verdict |
|---|---|---|---|---|
| Timer every N minutes | N calls per hour, always | Zero | Yes, if the summary child is used | Rejected as a default; available only as an explicit opt-in |
| Per-turn model brief (current `turn-brief`) | One call per turn | Zero | No, one-shot requests | Keep as an opt-in plugin, not the progress mechanism |
| Attention-driven wave | Zero | One model call if stale; instant if a cached brief exists | Yes | **Default** |
| Free structured delta | Zero tokens; one local append per run | Instant, but not prose | N/A | **Always on** |

### 4.2 Three tiers

**Tier 0 — free structured delta (always, no model).**

At the end of a root run, after `run_end` is appended, append one `progress`
tag:

- outcome (`done`, `limit`, `error`, `aborted`, ...),
- turns,
- tool counts,
- files written/edited, bounded,
- commands run, bounded,
- the run's `run_end` entry as `target.entry`,
- the first and last message entry ids of the run as `target.from`/`to`.

The text is a bounded deterministic sentence built from `RecapFacts` plus the
run reason. Zero provider calls. Bounded to one tag per run, so a 50-turn run
does not write 50 notes. This is what makes "answer later" possible without a
model.

Guard it with a setting (default on, because it is local and bounded) and a
per-run byte cap. Disable it for the summarizer itself and for child runs in
phase 1 unless the child progress is wanted.

**Tier 1 — on attention, no model.**

When the overview opens, a child is previewed, a session is switched, or
`/whatsup` is run, build a digest from `TagIndex`:

- the latest `cumulative` brief, with its age,
- the number of `progress` notes after it,
- the last progress sentence,
- a one-line "nothing new" when there are no deltas.

This answers "what's up?" immediately and for free. The panel can render it in
one or two lines; `/whatsup` can push a system note.

**Tier 2 — lazy model wave.**

Start a summary wave only when all of these hold:

1. There is attention: the overview is open, a preview is being shown, a
   session switch happened, or the user ran `/whatsup` / `/brief`.
1. The last cumulative brief is stale: there are progress notes after its
   `target.to`, or it is older than the refresh threshold **and** at least one
   run finished since it.
1. No wave is in flight for this summarizer.
1. A concurrency permit is available (otherwise mark dirty and skip).

If a new progress note arrives during a wave, mark dirty. At most one
follow-up wave runs when the first finishes. A closed panel means no new
waves; closing does not abort a started one.

### 4.3 Trigger table

| Signal | Tier | Model call? |
|---|---|---|
| Root run end | 0 | No |
| Child run end | 0 (phase 1 optional) | No |
| Overview opens | 1 then 2 if stale | Only if stale |
| Row selected / preview | 1 | No |
| Session switch into a child | 1 then 2 if stale | Only if stale |
| `/whatsup` | 1, and 2 if the user explicitly asks to refresh | Only on explicit refresh or stale |
| `/brief` | existing `turn-brief` behavior (opt-in) | Yes, by design |
| Parent abort | cancel tree | No |
| Timer | design-only, default off | Only if enabled |
| Any turn without attention | 0 | No |

### 4.4 State machine and debounce

```text
idle ──attention + stale + permit──▶ running
running ──done──▶ idle (if dirty: one follow-up)
running ──error──▶ idle (summary_error tag; backoff)
running ──parent abort──▶ cancelled
```

- One in-flight wave per summarizer.
- A trigger received while running sets `dirty`; it never starts a second
  concurrent wave.
- After a completed wave, if `dirty`, run exactly one more; do not loop while
  the user holds the panel open.
- A minimum interval between waves (for example 5 minutes) prevents a user
  who opens and closes the panel from generating a call each time.
- "Stale" is defined by tags, not by wall-clock alone: new progress notes
  after the last cumulative note is the strong signal.
- The UI must not await Scheme or the provider from the draw path. The wave is
  a background task; the panel polls a cheap state snapshot.

### 4.5 Cost model

- Idle turns: 0 model calls, one local append per run.
- Opening the panel with a fresh brief: 0 calls.
- Opening the panel with stale progress: 1 call, plus at most 1 follow-up.
- Every 10 minutes with nobody watching: 0 calls. That is the explicit answer
  to the lazy-mode question.
- If a maintainer later wants proactive summaries, enable a timer with an
  explicit budget and document that it spends tokens while idle. Do not make
  it the default.

## 5. Integration with `History`, the bridge, scopes, UI and replay

### 5.1 One note path

Do not add a second note entry, a second event or a second UI block. The tag
is a `History` with `tags`. Therefore:

- `Entry::history` already sets `kind = "history"` and `message = None`.
- `Session::append_history` already appends and advances the leaf.
- `HostState::pending_history`, `Worker::flush_history`,
  `Worker::append_history_unlocked` and `AgentEvent::History` already carry a
  `History` by value and work unchanged.
- `App::push_history`, `history_seen`, the placeholder block and
  `history_block.rs` already render a `History`.

The only new UI rule is visibility (section 5.4).

### 5.2 Bridge surface

Keep `(history/append! title text)` exactly as it is. Add one sibling:

```scheme
;; kind is the machine tag; title is optional in the alist.
(history/tag! "progress"
  "Parser split; 12 tests pass"
  '(("title" . "Progress")
    ("scope" . "session:intr_root")
    ("visibility" . "transcript")
    ("target" . (("entry" . "intr_run_end_id")))
    ("files" . ("crates/intron-core/src/session.rs"))))
```

- The first argument is `tags.kind`, a string.
- The second is the body; it may be empty for a hidden tag.
- The third is an alist. `value_to_json` already turns a list of pairs into a
  JSON object; the bridge requires that object and raises an actionable error
  otherwise. An empty list is `Null`, which means "no options".
- `title`, `scope`, `visibility`, `target` and any unknown key are mapped into
  `Tags` (unknown keys land in `extra`).
- `source` is recorded from `host.current_plugin_name()` exactly as
  `history/append!` does.
- The same scope gate applies: `Scope::Init` or `Scope::Plugin` only; the
  model's `eval` tool is rejected even with `persist: true`; a `,expr` REPL
  form (`Scope::Agent`) is rejected. A plugin tool enters its registering
  plugin's scope and is allowed, which is deliberate.
- Sanitize control characters and reject a body over a configured cap. The
  existing `history/append!` bridge only trims and validates emptiness; the new
  bridge should not repeat that gap, and a small follow-up may harden the old
  one without changing its contract.

Harness-produced tags (progress at run end, cache metrics, agent identity,
cursors) do not go through Scheme. They call `Worker::append_tag`, which uses
the same session and the same writer.

Why separate from `history/append!`: scheme-rs bridges have fixed arity, and
overloading the third argument would make every existing call ambiguous. A
sibling bridge keeps the old contract exact.

### 5.3 Queue, flush and event

- Scheme tags queue in the existing `pending_history` and are drained by
  `flush_history` after an event dispatch, a run boundary, `Worker::eval` and
  the UI sampler. Exactly once, as today.
- `Worker::append_tag` takes the same `history_flush` mutex so the two
  producers cannot interleave order.
- `AgentEvent::History` is unchanged: it carries the `History`, tags included.
  No new event variant is needed in phases 0-2.
- `entries_json()` / `get_entries` now includes `tags` as an additive field.
  That is a compatible protocol change; document it, do not bump the version
  for an additive field.

### 5.4 UI rendering and visibility

- `App::push_history` and `App::replay_session` call one shared predicate:

```rust
fn draws_in_transcript(history: &History) -> bool {
    match history.tags.as_ref().map(|tags| tags.visibility) {
        None | Some(Visibility::Transcript) => true,
        Some(_) => false,
    }
}
```

- A hidden or panel tag does not push a placeholder block. Otherwise the
  transcript would show a blank gap.
- A tag whose schema is newer than this reader is still drawn if its
  visibility is `Transcript`; the title/text are safe, the structured fields
  are ignored.
- `history_seen` stays keyed by entry id. A hidden tag is not inserted into
  `history_seen` because no block is created; that is fine, it is never drawn.
- Progress notes that should show in the transcript use
  `visibility: transcript`; the three-row cap and the ellipsis remain in
  `history_block.rs`. Do not add a new block type.
- The overview/panel line is a plain sampled string, not a new widget. It
  shows the latest brief age and the delta count.
- `/clear` clears blocks but keeps `history_seen`, as today. A hidden tag has
  no block to clear.

### 5.5 Replay

`App::replay_session` already walks messages and history notes in path order.
Only the visibility filter is added. The message-plus-note ordering promise is
unchanged, and a tagged note replays exactly where it was appended.

### 5.6 Races and single-writer hardening

Two existing hazards become more important once tags and a summary child exist:

1. **`pending_history` has no session id.** `HostState::push_history` queues a
   bare `History`; `flush_history` appends to whatever session is current. A
   full session switch is idle-only, but a late note can still land in the
   wrong transcript. Phase 0 should change the queue to
   `PendingHistory { session_id: String, history: History }` captured at queue
   time, and `flush_history` should drop (with a warning) an entry whose
   session id is not the current one. This is a hardening change, not a new
   feature.
1. **`session/transcript` and the preview open a writer.** Both use
   `Session::open`, which constructs an append `File`. Neither appends today,
   but the summary reader must not copy the pattern. Add a true
   `Session::open_read_only` (or `read_tail`) in phase 2 and use it for the
   brief, the preview and `session/transcript`. Do not open the same JSONL a
   second time with append permission.

## 6. Phased implementation

### Phase 0 — tagging (recommended first phase)

Goal: tags exist, are persisted, are fork/path correct, are invisible to the
provider, and are visible or hidden as requested. No aggregation, no summary
child, no model call.

File-level changes:

| File | Change |
|---|---|
| `crates/intron-core/src/session.rs` | `Tags`, `TagTarget`, `Visibility`; `History.tags: Option<Tags>` with serde defaults; `History::with_tags`; `Session::tagged_entries`; `Session::tag_index`; doc comments on the provider invariant. |
| `crates/intron-core/src/tags.rs` (new) | `TagIndex` and `TagNote` with the section 2.2 API. Export from `lib.rs`. |
| `crates/intron-core/src/lib.rs` | `pub mod tags;`. |
| `crates/intron-server/src/lib.rs` | `Worker::append_tag`; `Worker::tag_index`; `Worker::tags` (owned snapshot); serialize tag appends with `history_flush`. |
| `crates/intron-scheme/src/host.rs` | `pending_history: Mutex<Vec<PendingHistory>>` with the captured session id; `push_history` takes a session id; `take_pending_history` returns the records. |
| `crates/intron-scheme/src/plugin.rs` | `history/tag!` bridge; same scope/eval gates; alist → `Tags`; control-character sanitation. Update the `history/append!` queue call with the captured session id. |
| `crates/intron-ui/src/lib.rs` | `draws_in_transcript` filter in `push_history` and `replay_session`. |
| `crates/intron-ui/src/history_block.rs` | No change; document that a tagged visible note renders like a note. |

Data shapes: exactly section 1.2 and 1.3. No new `Entry` field, no new
`AgentEvent` variant.

Test matrix:

| Area | Test | Where |
|---|---|---|
| Serde compatibility | Old `history` JSON without `tags` parses and re-serializes unchanged | `intron-core` unit |
| Forward compatibility | Unknown tag keys survive a round-trip; unknown `visibility` becomes `Unknown`/hidden | `intron-core` unit |
| Path filter | A tagged note on a forked-away branch is not in `tagged_entries` | `intron-core` unit |
| Index | `TagIndex` sees only path tags; `since` handles an off-path cursor | `intron-core` unit |
| Provider invariant | A tag with a canary body does not change the serialized `ProviderRequest` (messages, tools, sessionId) and the canary is absent | `intron-server` integration with the fake provider |
| Pure boundary | `context_messages` excludes tagged and untagged history notes | `intron-core` unit |
| Bridge scope | `history/tag!` queues once for `Init`/`Plugin`; `Turn`, `Agent` and the eval tool are rejected | `intron-scheme/tests/history.rs` |
| Bridge shape | A malformed alist raises; a valid alist maps to `kind`, `scope`, `visibility`, `target`, `extra` | `intron-scheme` |
| Flush | A tagged note is appended once and emits `History` with its tags intact | `intron-server/tests/history.rs` |
| Session switch | A queued tag for session A is dropped when the current session is B | `intron-server` |
| UI | A hidden tag draws no block; a transcript tag draws and replays | `intron-ui` unit |

Explicitly not in phase 0: progress extraction, `/whatsup`, the summary child,
lazy triggers, timers, header `role`, read-only session open, compaction.

### Phase 1 — aggregation (design + implementable after phase 0 review)

Goal: free structured progress deltas and a model-free digest.

| File | Change |
|---|---|
| `crates/intron-core/src/recap.rs` or a new `progress.rs` | `ProgressDelta` built from `RecapFacts` plus outcome and turns; bounded files/commands; deterministic text. |
| `crates/intron-server/src/lib.rs` | At run end, after `run_end`, append a `progress` tag when enabled; capture `target.from`/`to`; never for a summarizer. |
| `crates/intron-core/src/settings.rs` | `progressTags: bool` (default true) and a delta cap. |
| `crates/intron-server/src/lib.rs` | `Worker::progress_digest()` returning the latest cumulative + new deltas + counts. |
| `crates/intron-ui/src/lib.rs` | `/whatsup` built-in command that prints the digest as a system note, no model call; the overview header line. |

Tests:

- A fixture path yields the expected delta facts and a bounded text.
- Run end adds one tag, not one per turn, and makes no provider call (mock
  provider call count unchanged beyond the turn's own call).
- `TagIndex::since` returns exactly the deltas after a cursor, in order, with
  no message-body access.
- `/whatsup` with no tags is a stable "nothing yet" answer.
- A 50-turn run writes at most one progress tag.

Explicitly not in phase 1: the summary child, any model call for progress,
`cumulative` tags, timers.

### Phase 2 — dormant summary session

Goal: a stable-prefix child that receives only deltas and answers with the
cumulative brief; the parent reads the last brief.

| File | Change |
|---|---|
| `crates/intron-core/src/session.rs` | `SessionHeader.role`/`SessionInfo.role` (defaults); a role-aware `create_child`/`child_with_model` path or a `set_role` helper; `Session::open_read_only` or `read_tail`; helper for the last non-empty assistant message. |
| `crates/intron-core/src/session_index.rs` | `SessionInfo.role` with a serde default; a `create_child_with_role` or `set_role` helper so the index and the header agree; `children`/`session_children` exclude the summarizer role. |
| `crates/intron-core/src/subagent.rs` | `SubagentRole` on `SubagentRequest`; a summary role constant; no new tool. |
| `crates/intron-server/src/subagent.rs` | `ensure_summarizer`, `wake_summarizer`, the fixed prompt, pinned model/effort, empty tools, `NoHooks`, no envelope, cursor/error tags, state snapshot. `running()`/`snapshot()`/overview filters. `cancel_tree` includes summarizers. |
| `crates/intron-server/src/lib.rs` | `Worker::latest_summary_brief`, `Worker::summary_state`, `Worker::wake_summary` (background task). |
| `crates/intron-ui/src/lib.rs` / `subagent_panel.rs` | Read and show the latest brief when the panel opens; a muted stale/refreshing line. No new widget. |
| `crates/intron-scheme/src/plugin.rs` | Replace `session/transcript`'s `Session::open` with the read-only reader. |

Tests (mock provider, gates not sleeps):

- A summarizer header has `role`; an old header without it parses.
- A second trigger reuses the same child session id.
- Wave 1 has `tools == []`, no parent transcript, no cwd/tool text, and only
  the fixed system prompt plus the delta batch.
- Wave 2's `request.messages` has wave 1's messages as an exact prefix
  (element-wise equality, not a substring check).
- No `<background-result>` is delivered to the parent; the parent transcript
  is unchanged by a wave.
- Parent abort cancels a running wave; a completed wave leaves a
  `summary_cursor` hidden tag.
- A provider error leaves the parent untouched, records `summary_error`, and
  does not advance the cursor.
- The summarizer is not a task row in the overview and is not counted by
  `running()`.
- The summary child's own context excludes `summary_cursor`/`summary_error`.

Explicitly not in phase 2: automatic triggers (phase 3), timers, checkpoint
generations, the parent `cumulative` mirror, a new event variant.

### Phase 3 — lazy / on-demand

Goal: zero model calls without attention; one coalesced wave when attention
arrives and the brief is stale.

| File | Change |
|---|---|
| `crates/intron-ui/src/lib.rs` | Trigger on overview open, preview, session switch, `/whatsup` refresh; poll `summary_state`; never await from draw. |
| `crates/intron-server/src/subagent.rs` (or `summary.rs`) | Debounce, stale predicate, dirty flag, one follow-up, permit-skip, minimum interval, optional backoff. |
| `crates/intron-core/src/settings.rs` | `progressSummary` options: enabled, refresh minutes, max batch, model override (default "inherit and pin"). Timer interval default 0/off. |
| `examples/plugins/` | Document that `turn-brief` and the summary child are alternatives; no config rewrite. |

Tests:

- N run ends with no attention produce zero summary calls.
- Opening the panel with stale progress produces exactly one call.
- A second open during the in-flight wave produces no second call.
- A new progress tag during a wave produces at most one follow-up.
- `/whatsup` with a fresh brief makes no model call.
- The optional timer is off by default and makes no call when enabled with an
  interval of 0.
- Closing the panel does not abort an in-flight wave; a parent abort does.

### Design-only, not to be implemented yet

- Timer-driven proactive summaries and any budget governor.
- Checkpoint generations for the summary child.
- The parent-side `cumulative` audit mirror.
- Header-level session tags beyond the single immutable `role`.
- Cross-session or cross-project tags.
- Compaction and `fork_point`/`compaction_boundary` semantics.
- A model-facing tool that reads or writes tags.
- A new `AgentEvent` variant for summary refresh.
- Tag-driven UI surfaces other than the transcript note and the panel line.
- Any tag text in a system prompt, tool schema or `ProviderRequest`.

## 7. Open questions and maintainer decisions

1. **Carrier confirmation.** Is `History.tags` the long-term carrier, or do we
   expect bodyless tags to dominate and want `Entry.kind = "tag"`? The
   recommendation is to ship phase 0 with `History.tags`, measure, then decide.
1. **Visibility default.** `Transcript` preserves existing note behaviour. A
   harness writer must opt into `Hidden`. Confirm this is the right default
   for a tag that omits the field.
1. **Summary scope.** One summarizer per root session, or one per project?
   Recommendation: per root session, because the brief describes one working
   conversation.
1. **Parent audit.** Read the child's last assistant message (recommended), or
   mirror a hidden `cumulative` tag into the parent? The mirror costs one
   parent write per wave and duplicates storage.
1. **Summarizer model.** Inherit the parent's model at creation and pin it, or
   force a cheap model? Pinning inherits cache behaviour and avoids a silent
   cost change; a cheap model is cheaper per wave but a second cache lineage.
1. **Cache accounting.** Record `Usage.cached` as a hidden `cache` tag per
   request, aggregate it in a separate metrics file, or leave it on the
   assistant message? Per-request tags would add a lot of lines.
1. **Retention.** How many `progress` tags should a long session keep? Options:
   keep every run, coalesce per N minutes, or fold into `cumulative` and drop
   display. Append-only means "drop" is a visibility decision, not a delete.
1. **Progress granularity.** One tag per run (recommended) or one per turn
   bucket? The summary child needs enough detail to be useful and little
   enough not to grow the transcript.
1. **Tag body cap.** A fixed byte cap (for example 2 KiB) in the bridge and in
   `Worker::append_tag`, or per-kind caps? The renderer already caps display.
1. **`/whatsup` naming and placement.** Built-in Rust command, a plugin, or
   the existing `/brief`. Recommendation: a built-in model-free command named
   `/whatsup`, with `/brief` left to `turn-brief`.
1. **Protocol.** `entries_json` gains a `tags` field. Is an additive note in
   the RPC docs enough, or does a client version field need to change?
1. **Summarizer visibility in the session index.** It is a child session, so
   it appears in `/sessions` and in the child index. Should it be labelled
   and filtered from a user-facing list? Recommendation: keep it in the index
   for audit, mark it by `role`, and exclude it from the task overview.
1. **Compaction.** When compaction lands, does a `cumulative` tag become the
   compaction summary, or is it a separate mechanism? Design it then, not
   now.
1. **Tag tool for the model.** Should the model ever read tags? Recommendation:
   no. The harness may summarize them into a request deliberately, but a
   generic tag tool would make tags model-visible and reintroduce the
   context-pollution problem.
1. **Failure policy for a truncated brief.** Advance the cursor and accept a
   short brief (recommended, because the assistant message is already in the
   prefix), or retry the same batch. Confirm the cost/consistency trade.

## Appendix: code references

- `crates/intron-core/src/session.rs`: `SessionHeader`, `History`, `Entry`,
  `Entry::history`, `Session::{append, append_history, path, path_entries, context_messages, history_entries, fork}`.
- `crates/intron-core/src/message.rs`: `Message`, `ContentBlock`, `Usage`
  (`cached`, `cost`, `reasoning`).
- `crates/intron-core/src/provider.rs`: `ProviderRequest` fields and
  `ProviderRequest::new`.
- `crates/intron-core/src/event.rs`: `AgentEvent::History` and `Subagent`.
- `crates/intron-core/src/hooks.rs`: `AgentHooks`, `NoHooks`.
- `crates/intron-core/src/plugin.rs`: `generate_request` (the one-shot
  request the old brief uses), `collect_text`.
- `crates/intron-core/src/recap.rs`: `RecapFacts::from_path` (the structured
  facts a free progress delta reuses).
- `crates/intron-core/src/subagent.rs`: `SubagentRequest`, `SubagentHost`,
  `SubagentInfo`, `SubagentState`.
- `crates/intron-agent/src/lib.rs`: `Agent::{run, run_turn, context_messages}`,
  `request_tool_schemas`, `usable_tools`.
- `crates/intron-server/src/lib.rs`: `Worker::run`, `session_entries`,
  `flush_history`, `append_history_unlocked`, `record_recap`, `state_json`.
- `crates/intron-server/src/subagent.rs`: `SubagentManager`, `ChildHandle`,
  `spawn`, the background task, `child_prompt`, `background_result`,
  `deliver_to_child`.
- `crates/intron-scheme/src/plugin.rs`: `history/append!`,
  `session/transcript`, `host/try-generate-text`, `run_event_loop`
  (`after_dispatch` flush).
- `crates/intron-scheme/src/host.rs`: `pending_history`, `push_history`,
  `take_pending_history`, `current_scope`, `eval_tool_active`.
- `crates/intron-scheme/src/kernel.rs`: process-wide `install`; one host.
- `crates/intron-ui/src/lib.rs`: `replay_session`, `push_history`,
  `history_seen`, the event loop's `History` handling, `refresh_subagent_rows`.
- `crates/intron-ui/src/history_block.rs`: three-row cap and ellipsis.
- `crates/intron-ui/src/subagent_panel.rs`: `load_preview` (the existing
  read-only-by-convention open).
- `examples/plugins/turn-brief.scm`: the current per-turn one-shot summary
  that this plan supersedes for progress, while keeping it as an opt-in.
