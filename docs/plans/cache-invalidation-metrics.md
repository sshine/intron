# Prompt-cache invalidation metrics

Status: design plan, 2026-12-07. Code read: intron-rs `201a831`. Provider
reference read: OpenCode `packages/ai/src/protocols/openai-chat.ts` in the
local checkout at `/home/sshine/Projects/nursery/intron/opencode`.

This plan is deliberately about **observation**, not cache control. Intron does
not send `cache_control` markers, does not choose breakpoints and cannot make a
provider retain a prefix. What it can do is record what the provider says it
reused, compare consecutive requests, and attribute a drop to a changed prompt
section.

## Key finding

Reliable measurement **is possible at the granularity of "the provider reported
fewer cache-read tokens than an unchanged prefix should have produced."** It is
**not possible to observe a server-side invalidation event** with the current
data. The difference matters:

- Intron can measure a per-request hit ratio, a cache-read drop, the tokens that
  missed, and (with request-side hashes) which prompt section changed.
- Intron cannot prove *why* an unexplained drop happened: TTL expiry, provider
  eviction, gateway routing to a cold backend, or a silent provider change all
  look the same from `prompt_tokens` plus `cached_tokens`.
- OpenCode Go does report cache reads through the one path intron currently
  parses, `prompt_tokens_details.cached_tokens`. A real local session already
  contains a measurable invalidation event: 8,695 cached tokens at 12:02:11,
  then 0 at 12:54:50 after a 52 m 39 s idle gap, then 9,577 on the next request.
  See [Evidence](#evidence-a-real-opencode-go-cache-drop).
- Cache writes and cache misses are not decoded and are **unverified** for
  OpenCode Go. Without them, a first request that writes a cache and a true
  cache miss are indistinguishable except by the next request or by a
  request-side prefix hash.

So the deliverable should be a **cache observation ledger**, not a claim that
intron knows the provider invalidated a cache.

## 1. Signal inventory

### 1.1 What each provider family exposes

The paths below are the fields a wire response carries. They are not
interchangeable: some report an inclusive input total, some report non-cached
input separately, and some report a write counter that is not a miss.

| Family | Input total | Cache read | Cache write | Cache miss | Reasoning |
|---|---|---|---|---|---|
| OpenAI chat completions | `$.usage.prompt_tokens` (inclusive of cache reads) | `$.usage.prompt_tokens_details.cached_tokens` | `$.usage.prompt_tokens_details.cache_write_tokens` (non-standard; OpenCode reads it) | — | `$.usage.completion_tokens_details.reasoning_tokens` |
| OpenAI Responses (not used by intron's chat path) | `$.usage.input_tokens` | `$.usage.input_tokens_details.cached_tokens` | — | — | `$.usage.output_tokens_details.reasoning_tokens` |
| Anthropic Messages | `$.usage.input_tokens` **excludes** cache reads and writes; total = input + read + write | `$.usage.cache_read_input_tokens` | `$.usage.cache_creation_input_tokens` | — | Thinking is output content, not a usage counter |
| DeepSeek | `$.usage.prompt_tokens` (hit + miss) | `$.usage.prompt_cache_hit_tokens` (and often `prompt_tokens_details.cached_tokens` for compatibility) | — | `$.usage.prompt_cache_miss_tokens` | `$.usage.completion_tokens_details.reasoning_tokens` |
| Zai / GLM | `$.usage.prompt_tokens` | `$.usage.cached_tokens` (top level) | — | — | `$.usage.completion_tokens_details.reasoning_tokens` |
| DigitalOcean / some gateways | `$.usage.prompt_tokens` | `$.usage.cache_read_input_tokens` | `$.usage.cache_created_input_tokens` (`created`, not `creation`) | — | — |
| OpenCode Go (observed) | `$.usage.prompt_tokens` | `$.usage.prompt_tokens_details.cached_tokens` | unverified | unverified | `$.usage.completion_tokens_details.reasoning_tokens` |

The OpenCode normalizer documents this zoo in one place: `mapUsage` in
`packages/ai/src/protocols/openai-chat.ts` reads
`prompt_tokens_details.cached_tokens`, `prompt_cache_hit_tokens`,
`cached_tokens`, `cache_read_input_tokens`, `prompt_tokens_details.cache_write_tokens`
and `cache_created_input_tokens`, and computes
`nonCached = input - cached - cacheWrite`. That is the same distinction intron
needs, and it is a warning not to assume one shape.

### 1.2 What intron parses today

`Usage` has four counters and a cost:

- `crates/intron-core/src/message.rs:39-52` — `input`, `output`, `cached`,
  `cost`, `reasoning`.
- `crates/intron-provider/src/opencode.rs:629-652` — `decode_usage` reads only:
  - `prompt_tokens` → `input`
  - `completion_tokens` → `output`
  - `prompt_tokens_details.cached_tokens` → `cached`
  - `completion_tokens_details.reasoning_tokens` → `reasoning`
  - `cost` (or `/opencode/list_cost`) → `cost`
- `crates/intron-provider/src/opencode.rs:504-510` — every SSE chunk with a
  non-null `usage` replaces the whole `StreamState::usage` and emits
  `ProviderEvent::Usage`.
- `crates/intron-provider/src/opencode.rs:595-626` — the final assistant
  `Message` carries that `Usage`; `Message.usage` is persisted in the session
  (`crates/intron-core/src/message.rs:129-130`,
  `crates/intron-core/src/session.rs:381-385`).
- `crates/intron-ui/src/lib.rs:3142-3144` and `:3343-3345` — the TUI uses only
  `input + output` for its context readout.

There is no logging of `Usage`, no per-request cache ratio, no request
fingerprint, no invalidation classification, and no cache status item. The only
operational logs today are the state log (`crates/intron-ui/src/log.rs`) and the
HTTP-failure JSONL (`crates/intron-provider/src/http_log.rs`).

### 1.3 What is missing

1. **Decoder coverage.** A DeepSeek, Anthropic-native, Zai or DigitalOcean
   response would decode to `cached = 0` and, for a native Anthropic response,
   `input = 0`, because their paths are not read. The OpenAI-compatible OpenCode
   Go path happens to work.
1. **Writer/misser distinction.** `cached` alone cannot tell a cache write from
   a miss. Anthropic's `cache_creation_input_tokens` and DeepSeek's
   `prompt_cache_miss_tokens` are the fields that can.
1. **Partial-frame safety.** `decode_usage` returns zero for missing fields, and
   `StreamState::decode` replaces the accumulated usage on every usage frame.
   A later frame carrying only `output_tokens` would zero a previously seen
   `cached`. This is a real risk for Anthropic-style `message_start` +
   `message_delta` streams and for gateways that emit several usage frames.
1. **An observation ledger.** Session files already store historical usage, so
   a retroactive analyzer is possible, but there is no live record with
   timestamps, deltas, idle time and classification.
1. **Attribution.** Without hashing the system prompt, tool schemas, message
   prefix, model and effort, a drop cannot be tied to a cause.

### 1.4 What can be inferred without new wire fields

Given only `input` and `cached` (what OpenCode Go already gives intron):

- hit ratio = `cached / input`, with `input` inclusive of `cached`;
- uncached tokens = `input - cached`;
- absolute cache-read drop vs the last request that had a cache read;
- whether the previous prompt is a prefix of the current one (with request-side
  hashes, not wire fields);
- whether a drop coincides with a system/tool/message/model/effort change;
- whether a drop coincides with a long idle gap (a TTL hint, not proof);
- whether a provider never reports cache reads (a model with no cache, or a
  decoder path that is not covered).

Without new wire fields it **cannot** distinguish:

- a cache write from a true miss (the next request usually resolves it);
- TTL expiry from provider eviction or gateway routing;
- a provider-internal prompt rewrite that leaves intron's request unchanged;
- cache behaviour below the provider's minimum cacheable prefix;
- the amount of cache written, or the write premium.

The first three become attribution labels (`expected`, `ttl`, `unexplained`),
not measurements. That is the honest boundary.

### Evidence: a real OpenCode Go cache drop

A local session on 2026-12-07, model `opencode-go/claude-haiku-5-5`, contains
these assistant `usage` values in order (the session file stores `cached` only
when non-zero, so absence means zero):

| # | Time | input | cached | hit ratio | gap |
|---|---|---|---|---|---|
| 1 | 12:01:47.777 | 5,568 | 0 | 0% | — |
| 2 | 12:01:49.844 | 7,789 | 5,564 | 71.4% | 2 s |
| 3 | 12:01:53.283 | 8,444 | 7,787 | 92.2% | 3 s |
| 4 | 12:01:56.852 | 8,699 | 8,440 | 97.0% | 4 s |
| 5 | 12:02:11.553 | 9,061 | 8,695 | 96.0% | 15 s |
| 6 | 12:54:50.073 | 9,581 | 0 | 0% | **52 m 39 s** |
| 7 | 12:54:54.803 | 12,209 | 9,577 | 78.4% | 5 s |
| 8 | 12:56:03.163 | 12,717 | 12,207 | 96.0% | 68 s |
| 9 | 12:56:06.668 | 13,077 | 12,713 | 97.2% | 3 s |
| 10 | 12:56:10.288 | 13,497 | 13,073 | 96.9% | 4 s |
| 11 | 12:57:21.464 | 13,775 | 13,493 | 98.0% | 71 s |

The signal is exactly the one this plan wants to record:

- Request 1 is a cold start: `cached = 0`, and request 2 reused 5,564 of its
  5,568 tokens. The first request wrote a cache without reporting a write.
- Requests 2–5 are a stable prefix: cached ≈ previous input.
- Request 6 dropped to zero after a 52 m gap, with a 520-token growth. That is
  either TTL expiry (most likely) or an eviction. The plan records `idle_ms`
  and classifies it as `miss_ttl` (a suspicion), not a proven cause.
- Request 7 immediately re-read 9,577 tokens, confirming that the cache was
  warm again and that the drop in request 6 was transient, not a decoder bug.

This also proves the inclusive-input invariant: `cached ≤ input`, and
`cached ≈ previous input`. A provider that reports non-cached input separately
must be normalized to the same invariant before detection.

## 2. Detection model

### 2.1 Invariants

Define these once and validate at the boundary:

1. `input` is the **total prompt tokens**, inclusive of cache reads and cache
   writes. This matches OpenAI `prompt_tokens`, DeepSeek `prompt_tokens`, and
   the sum OpenCode computes for Anthropic.
1. `cached` is the cache-read subset of `input`.
1. `cache_write` is the cache-creation subset of `input`, when reported. It is
   **not** a miss.
1. `cache_miss` is a provider-reported miss count (DeepSeek), when present. It
   should equal `input - cached` (no write) or `input - cached - cache_write`.
1. `uncached = cache_miss.or(input - cached - cache_write)`; clamp at zero.
1. If `cached + cache_write > input`, the usage is inconsistent. Record it and
   do not classify a drop from it. Provider quirks must not become alarms.

`Usage` should gain `cache_write: Option<u64>`, `cache_miss: Option<u64>` and a
non-persisted `cache_reported: bool`. `Option` distinguishes "not reported"
from "reported zero"; `cache_reported` distinguishes "no cache fields at all"
from "the provider explicitly said zero", which matters for the `unsupported`
class.

### 2.2 `CacheObservation`

One per completed request. It contains no message content.

```rust
pub struct CacheObservation {
    pub schema: u32,                 // serialized as "v"
    pub timestamp: String,           // RFC 3339, millis
    pub session_id: String,
    pub provider: String,
    pub model: String,               // full id, e.g. opencode-go/claude-haiku-5-5
    pub wire_model: String,          // what the provider body carried
    pub effort: Option<String>,
    pub request_seq: u64,            // per session, monotonic
    pub input: u64,
    pub cached: u64,
    pub cache_write: Option<u64>,
    pub cache_miss: Option<u64>,
    pub uncached: u64,
    pub output: u64,
    pub reasoning: u64,
    pub hit_ratio: Option<f64>,      // cached / input, None when input == 0
    pub cost: Option<f64>,           // provider-reported; may be 0.0
    pub stop_reason: Option<String>,
    pub idle_ms: Option<u64>,        // since previous observation in this chain
    pub previous: Option<PreviousCache>,
    pub baseline: Option<BaselineCache>,
    pub delta_input: Option<i64>,
    pub delta_cached: Option<i64>,
    pub fingerprint: CacheFingerprint,
    pub changed: CacheChanges,
    pub class: CacheClass,
    pub causes: Vec<CacheCause>,
    pub cache_dropped: bool,
    pub suspected_invalidation: bool,
    pub repeated_miss: bool,
    pub thresholds: CacheThresholds,
}
```

```rust
pub struct PreviousCache {
    pub input: u64,
    pub cached: u64,
    pub hit_ratio: Option<f64>,
    pub class: CacheClass,
}

/// The last observation that actually read the cache. Drops are measured
/// against this, not against a miss, so a miss cannot hide the next one.
pub struct BaselineCache {
    pub input: u64,
    pub cached: u64,
    pub age_ms: u64,
    pub prefix_reused: bool,
}

pub struct CacheChanges {
    pub system: bool,
    pub tools: bool,
    pub messages_appended: usize,   // non-system messages
    pub messages_rewritten: bool,   // non-system prefix no longer matches
    pub model: bool,
    pub effort: bool,
}

pub enum CacheClass {
    Baseline,          // first request, or a deliberate reset
    BaselineWarm,      // first request still got a cache read
    Hit,
    MissExpected,      // a hashed section changed, or a cache write was reported
    MissTtl,           // same prefix, idle > configured TTL
    MissUnexplained,   // same prefix, no expected cause
    StillMissing,      // consecutive miss; do not re-alert
    Unsupported,       // provider reports no cache fields
    Inconsistent,      // cached/cache_write exceed input
    MissingUsage,      // no usage frame at all
}

pub enum CacheCause {
    Model,
    Effort,
    SystemPrompt,
    ToolSchema,
    MessagePrefix,
    CacheWrite,
    Ttl,
    Unknown,
}
```

`class` is the detection result; `causes` is the attribution. For a drop,
`expected` is `!causes.is_empty() && causes != [Unknown]`.
`suspected_invalidation` is true only for a `MissUnexplained` transition, not
for an expected or a repeated miss.

### 2.3 State machine

The observer keeps a chain per session. The chain also records the model and
effort, so a change is attributed rather than mistaken for an unexplained drop.
It stores the previous observation, the last observation with a cache read
(`baseline`), the previous request's message hashes, and whether any request in
the chain has ever reported a cache read (`ever_cache_read`).

```
record(sample):
  if sample.usage is None:
      return MissingUsage (once per chain; no JSONL spam)

  chain = chains.entry(session_id)
  prev  = chain.last
  base  = chain.baseline
  fp    = sample.fingerprint

  // The first observation is always a baseline, even when the provider omitted
  // cache fields. Do not call it Unsupported before giving the next request a
  // chance to report a read.
  if prev is None:
      class = if usage.cached > 0 { BaselineWarm } else { Baseline }
      if usage.cached >= min_previous_cached:
          chain.baseline = Some(current)
      chain.last = current; chain.last_fp = fp; chain.last_at = now
      return observation

  if !usage.cache_reported and !chain.ever_cache_read
     and usage.cached == 0 and write/miss are None:
      class = Unsupported (once per model; no JSONL spam)
      chain.last = current; chain.last_fp = fp; chain.last_at = now
      return observation

  if !usage.is_consistent():
      class = Inconsistent; causes = [Unknown]
      chain.last = current; chain.last_fp = fp; chain.last_at = now
      return observation

  changed  = compare(chain.last_fp, fp)
  expected_causes = changed.causes()
  if usage.cache_write.unwrap_or(0) > 0:
      expected_causes.push(CacheWrite)
  expected = !expected_causes.is_empty()

  causes = []
  cache_dropped = false
  if base is None:
      class = if usage.cached > 0 { BaselineWarm } else { Baseline }
      // no drop; this is the first observable point
  else if !base.prefix_reused_into(fp) && !expected:
      // The prefix hashes are missing or internally inconsistent. Do not turn
      // that into a provider accusation.
      class = Inconsistent; causes = [Unknown]
  else:
      floor = base.cached - max(abs_slop, base.cached * rel_tol)
      dropped = base.cached >= min_previous_cached
                && usage.input >= min_cacheable
                && usage.cached < floor
      cache_dropped = dropped
      if !dropped:
          class = Hit; causes = []
      else if expected:
          class = MissExpected; causes = expected_causes
      else if idle_ms > ttl:
          class = MissTtl; causes = [Ttl]
      else if prev is a miss/suspected:
          class = StillMissing; causes = [Unknown]; repeated_miss = true
      else:
          class = MissUnexplained; causes = [Unknown]
          suspected_invalidation = true

  // A hit becomes the new baseline. An expected miss clears the old baseline
  // so the next request cannot be compared to a prompt that no longer exists.
  if usage.cached >= min_previous_cached:
      chain.baseline = Some(current)
      chain.ever_cache_read = true
  else if expected:
      chain.baseline = None

  chain.last = current
  chain.last_fp = fp
  chain.last_at = now
  return observation
```

Three details are deliberate:

- **Drops are measured against the last hit, not the last request.** If request
  N misses and request N+1 also misses, comparing to request N (`cached = 0`)
  would never flag anything. The last hit is the only baseline that proves the
  provider *can* cache this prefix.
- **A miss does not update the baseline.** The old baseline remains valid until
  a hit, a rewrite, a model change or an explicit TTL reset. This is what makes
  the second and third misses `StillMissing` rather than a new alarm.
- **The first observation is never `Unsupported`.** A provider may omit cache
  fields on a cold first request and report a read on the second. The chain
  waits for a second observation before concluding that the model has no cache
  reporting. This is also why `MockProvider` marks any scripted usage as
  `cache_reported`.

`prefix_reused_into` requires all of:

- `fp.message_count >= base.fingerprint.message_count`;
- `fp.message_hashes[..base.message_count] == base.fingerprint.message_hashes`;
- `fp.system == base.system`, `fp.tools == base.tools`,
  `fp.wire_model == base.wire_model`, `fp.effort == base.effort`.

A partial prefix (a rewritten message in the middle) is not reused; it is an
expected change, not a provider failure.

### 2.4 Thresholds and false positives

| Threshold | Default | Why |
|---|---|---|
| `min_cacheable_tokens` | 1,024 | Most providers do not cache short prompts. OpenCode Go's exact minimum is unknown; make it per-provider and tune from observations. |
| `min_previous_cached` | 256 | A baseline below this is tokenizer noise, not a reliable floor. |
| `relative_tolerance` | 0.02 | A long system prompt can re-tokenize at the boundary; 2% absorbs a few dozen to a few hundred tokens without hiding a real drop. |
| `absolute_slop_tokens` | 32 | Message framing and cache-block rounding can move the count by a handful. |
| `ttl` | 300 s | Anthropic and OpenAI ephemeral caches are commonly 5 min; OpenCode Go's observed expiry is consistent with 5 min but not proof. The line stores `idle_ms`, so a wrong TTL only changes the label, not the data. |
| `max_chains` | 128 | Bounds the in-memory map when many subagents run. |
| `max_message_hashes` | 4,096 | Bounds the per-chain prefix vector; beyond this, mark prefix comparison as limited. |

False positives and how they are handled:

- **First request.** Always `Baseline` or `BaselineWarm`; never a drop. A warm
  first request is possible after a process restart because the provider cache
  persisted; it becomes the baseline for the next request.
- **Context growth.** `input` grows every turn but `cached` should not shrink.
  Detection uses absolute `cached` and the last hit, never hit ratio alone. A
  perfect cache still shows a falling ratio as new tokens arrive; that is a
  display metric, not an alarm.
- **Compaction or message rewriting.** Intron has no compaction today: recap
  entries are not messages (`crates/intron-core/src/session.rs:456-462` filters
  `kind == "message"`), so a recap does not change the prompt. A future
  compaction or a plugin `prepare_request` that rewrites messages changes the
  message hashes; classify `MissExpected` with `MessagePrefix`.
- **System prompt or tool schema change.** The rendered system prompt is built
  in `Agent::context_messages` (`crates/intron-agent/src/lib.rs:293-310`) and
  includes the tool names and descriptions. The wire tools are built by
  `request_tool_schemas` (`crates/intron-agent/src/lib.rs:59-79`). A plugin
  prompt section, a skill, a project-focus change or a tool registration
  changes one or both. Hash both; report both. This is an expected invalidation
  but a real cost, so it is recorded rather than suppressed.
- **Model or effort change.** `/model`, `/effort` and the persisted settings
  change the next request. A model change almost certainly changes the cache
  namespace; an effort change may or may not. Treat both as expected and reset
  the baseline, because the old cache cannot be assumed to apply.
- **TTL / cold start.** A long idle gap is a hint, not proof. The observation
  records `idle_ms`; `MissTtl` is a label. If the provider cache survives a
  restart, the first line is `BaselineWarm`.
- **Provider quirks.** A cache may store only up to a breakpoint, so the
  expected floor is the last **cached** count, not the last input count. A
  provider may round to 64/128-token blocks; the tolerance covers it. A gateway
  may route to a different backend; that is `MissUnexplained` with `idle_ms`
  attached.
- **Aborted or failed requests.** If there is no usage, `MissingUsage`; do not
  infer a miss. If usage exists for a partial turn, record it with
  `stop_reason` and still evaluate the prefix; an abort does not rewrite the
  prefix.
- **A model alias or version change.** The id may stay the same while the
  tokenizer or backend changes. The drop is real but `MissUnexplained`; there
  is no version field to attribute it to. Do not add a harness-only version tag
  to the request to "fix" this (see §3.3).
- **Multiple concurrent children.** Each child has its own session and prefix,
  so the chains do not cross. The provider cache is shared, so a child can
  evict a parent or another child. The metrics show the drop; it cannot prove
  which concurrent request caused it.

## 3. Attribution

### 3.1 Fingerprint shape

The fingerprint is request-side, content-free, and serializable except for the
in-memory per-message hashes.

```rust
pub struct CacheFingerprint {
    pub wire_model: String,
    pub effort: Option<String>,
    pub system: String,          // hex SHA-256 of the system message text(s)
    pub tools: String,           // hex SHA-256 of the tools array as sent
    pub messages: String,        // hex SHA-256 of the non-system wire messages
    pub message_count: usize,    // non-system messages
    pub combined: String,        // hex SHA-256 of a versioned concatenation
    #[serde(skip)]
    pub message_hashes: Vec<[u8; 32]>, // non-system, in memory only
}
```

Canonical inputs:

- **System**: the text of every wire message with role `system`, in order,
  length-prefixed before hashing. It is the rendered prompt from
  `PromptSections::render` (`crates/intron-core/src/prompt.rs:48-73`), including
  the tool list that `Agent::context_messages` injects.
- **Tools**: the exact JSON array `request.tools` after validation and after
  `prepare_request`. Order matters; a reordered tool list is a different cache
  prefix even if the set is the same.
- **Messages**: the wire messages with role `system` removed. The system is
  hashed separately so a system-prompt change is attributed once, not twice as
  a system change plus a message rewrite. For OpenCode the projection is
  `openai_messages(&request.messages)` inside `chat_body`
  (`crates/intron-provider/src/opencode.rs:281-308, 394-462`), partitioned into
  system and non-system messages. Each non-system message is hashed separately
  for prefix comparison; the section hash is over the whole non-system array.
- **Model**: the wire model string (the bare model after the provider prefix is
  stripped). Store the full model separately for the log.
- **Effort**: the wire `reasoning_effort` value, or empty when absent. This is
  the only effort signal that reaches the provider (`chat_body:300-306`).

The **combined** hash is
`SHA-256("intron-cache-fp-v1" NUL wire_model NUL effort NUL system NUL tools NUL messages)`.
It is convenient for a one-line "did anything change?" comparison; attribution
still compares the individual sections.

### 3.2 Why the hash must be the wire projection

The internal `Message` carries `timestamp`, `usage`, `cost`, `model` and
`sections` (`crates/intron-core/src/message.rs:116-137`). None of those are sent
by `openai_messages`; `timestamp` changes every turn and `usage` changes every
response. Hashing the internal struct would report a changed prefix on every
request, even when the provider sees the same bytes. The fingerprint must
therefore be computed from the provider's built body, not from the agent's
`Message` list.

This is also why the recommended hook is a provider-side pure method:

```rust
// plan-only addition to the Provider trait
fn cache_fingerprint(&self, request: &ProviderRequest) -> Option<CacheFingerprint> {
    CacheFingerprint::from_request(request) // best-effort semantic fallback
}
```

`OpenCodeProvider` overrides it by building `chat_body(&request, model)` and
hashing `body["messages"]`, `body["tools"]`, `body["model"]` and
`body["reasoning_effort"]`. The agent calls it after `prepare_request`, so
plugin edits are included. Providers that do not override it get a semantic
projection from `intron-core`; the real provider gets byte-level truth. No
event shape changes and no second network request.

### 3.3 Harness-only tags must never enter the hash or the payload

A harness-only tag is anything intron adds for its own bookkeeping that the
provider does not need in order to answer: a request id, a metric correlation
id, a timestamp, a session id, a harness version, a "please keep this cached"
marker added for measurement, or a per-request nonce.

It must not enter the **payload** because the cache key is the prompt. Adding a
nonce or timestamp to the system prompt, the first user message or the tool
schema changes the bytes before the cacheable region, so the provider sees a
new prefix and drops the cache. The observer would then record the invalidation
it just caused. This is the observer effect in its most expensive form.

It must not enter the **hash** because the hash is a proxy for the payload. If
the hash includes a tag that is not sent, the hash changes on every request
while the provider sees the same prompt; that produces a false
`SystemPrompt`/`MessagePrefix` attribution and hides a real drop. If the hash
includes a tag that *is* sent, it doubles the observer effect above.

The same rule applies to fields that are on the wire but not part of the
prompt, such as the `x-opencode-session` header
(`crates/intron-provider/src/opencode.rs:222`). Record the session id as
metadata in the observation, but do not put it in the prompt fingerprint. If a
gateway uses that header for cache affinity, a session change is a possible
cause; it is not a prompt change.

Two corollaries:

- Do not add `cache_control` markers as part of this work. That would be a
  cache-control change, not a metrics change, and it would alter the prompt.
- Do not log the raw request alongside the metrics. The metrics file must
  contain hashes and counters, never a copy of the prompt.

### 3.4 Attribution table

| Changed section | Cause | Expected? | What it means |
|---|---|---|---|
| `system` hash | `SystemPrompt` | yes | A prompt section, skill, project context or plugin changed. |
| `tools` hash | `ToolSchema` | yes | A tool was added/removed/reordered, or its schema/description changed. The system prompt's tool list likely changed too. |
| previous non-system messages not a prefix | `MessagePrefix` | yes | A fork, switch, compaction, edit or plugin rewrite removed/rewrote earlier messages. |
| `wire_model` | `Model` | yes | A different model has a different cache namespace. |
| `effort` | `Effort` | yes | The provider may treat reasoning effort as part of the model configuration; reset the baseline. |
| `cache_write > 0` and `cached` low | `CacheWrite` | yes | The request wrote a new cache; the next request should read it. |
| none, `idle_ms > ttl` | `Ttl` | yes | A likely expiry; not proven. |
| none, recent | `Unknown` | **no** | The only true `suspected_invalidation`. Investigate provider eviction, routing, a silent model change, or a concurrent child. |

When several sections change, keep all causes in `causes` and set `class` to
`MissExpected`. The UI can show the first cause and a `+1` marker; the JSONL
keeps the full list.

## 4. Storage and surfacing

### 4.1 Where the data lives

| Option | Verdict | Reason |
|---|---|---|
| `$XDG_STATE_HOME/intron/cache-metrics.jsonl` | **recommended** | Operational state, cross-session, structured, easy to rotate exactly like `http-errors.jsonl`. |
| Session JSONL (`$XDG_DATA_HOME/intron/sessions/<id>.jsonl`) | no | The session is an append-only conversation tree; metrics are not messages. `context_messages` would ignore them, but replay, file size and forking would still carry operational noise. |
| `intron.log` state log | no | Human tracing, unbounded, no schema, interleaved with debug lines. |
| Per-session sidecar `<id>.metrics.jsonl` | only if multi-process isolation is required | Avoids cross-process append races but multiplies files and makes rotation harder. |
| SQLite | overkill | No dependency today; JSONL matches the existing `http-errors.jsonl` and `jsonl.rs` patterns. |

Recommended path helper:

```rust
// crates/intron-core/src/config.rs
pub fn cache_metrics_file() -> PathBuf {
    state_dir().join("cache-metrics.jsonl")
}
```

`ensure_layout` already creates `state_dir` (`crates/intron-core/src/config.rs:160-167`),
so no new directory is needed. The metrics service should accept an explicit
path for tests, exactly like `HttpErrorLog::new(path)`
(`crates/intron-provider/src/http_log.rs:171-176`).

### 4.2 JSONL line

One line per completed request that has usage. Snake_case, versioned, no
content.

```json
{
  "v": 1,
  "ts": "2026-12-07T12:54:50.073Z",
  "kind": "cache",
  "session_id": "intr_...",
  "provider": "opencode-go",
  "model": "opencode-go/claude-haiku-5-5",
  "wire_model": "claude-haiku-5-5",
  "effort": "high",
  "request_seq": 6,
  "input": 9581,
  "cached": 0,
  "cache_write": null,
  "cache_miss": null,
  "uncached": 9581,
  "output": 2618,
  "reasoning": 821,
  "hit_ratio": 0.0,
  "cost": 0.0,
  "stop_reason": "stop",
  "idle_ms": 3158520,
  "previous": {"input": 9061, "cached": 8695, "hit_ratio": 0.9596, "class": "hit"},
  "baseline": {"input": 9061, "cached": 8695, "age_ms": 3158520, "prefix_reused": true},
  "delta_input": 520,
  "delta_cached": -8695,
  "fingerprint": {
    "wire_model": "claude-haiku-5-5",
    "effort": "high",
    "system": "sha256:...",
    "tools": "sha256:...",
    "messages": "sha256:...",
    "message_count": 12,
    "combined": "sha256:..."
  },
  "changed": {
    "system": false,
    "tools": false,
    "messages_appended": 1,
    "messages_rewritten": false,
    "model": false,
    "effort": false
  },
  "class": "miss_ttl",
  "causes": ["ttl"],
  "cache_dropped": true,
  "suspected_invalidation": false,
  "repeated_miss": false,
  "thresholds": {
    "min_cacheable": 1024,
    "min_previous_cached": 256,
    "rel_tol": 0.02,
    "abs_slop": 32,
    "ttl_ms": 300000
  }
}
```

Notes:

- `cache_write`/`cache_miss` are `null` when the provider did not report them;
  a reported zero is `0`.
- `uncached` is derived, so a reader does not have to know the provider's
  inclusion convention.
- `previous` is the immediately previous observation. `baseline` is the last
  hit used for the drop comparison; it is what makes the decision auditable.
- `thresholds` is repeated for reproducibility. At ~5 MiB and ~10k lines the
  overhead is acceptable; if it matters, move it to a `v1` header line later.

### 4.3 Rotation, growth and multi-process

Reuse the `http-errors.jsonl` policy:

- `MAX_FILE_BYTES = 5 * 1024 * 1024`;
- rotate to `<path>.1` when the current file reaches the limit;
- keep one backup;
- a failed rotation or append is a warning, never a failed request;
- serialise appends with a process-global mutex.

A line is ~600–900 bytes, so one file holds ~6k–8k requests and two files hold
~12k–16k. That is enough for weeks of interactive use. If a daily summary is
wanted, add it later; do not make rotation depend on time in phase 1.

Multi-process caveat: `http_log`'s mutex is process-local. Two intron processes
(or a supervisor plus a worker) appending to the same file rely on `O_APPEND`
small-write atomicity, which is usual on Linux but not a locked guarantee. The
plan accepts this for a local metrics file, documents it, and leaves `flock` or
per-process files as a later hardening step.

### 4.4 Privacy

The file must never contain:

- user, assistant, system or tool-result text;
- tool arguments;
- a system-prompt body or a diff of it;
- an API key, bearer token or request header value;
- a full prompt or a copy of the request body.

It may contain: session id, provider, model id, effort, timestamps, numeric
usage, hit ratios, hashes, class/cause labels and thresholds.

Hashes are not reversible, but a hash of a known low-entropy prompt is a
fingerprint. The file is local state, not sent anywhere. If that is still too
much, add a per-install salt for the section hashes; that is a phase 4 option,
not a phase 1 requirement. Do not log the preimage to make debugging easier.

### 4.5 Cost

`cost` is recorded as reported. OpenCode Go reported `0.0` for every request in
the observed session, so it cannot be used as a cache-saving signal. The
OpenCode model catalog (models.dev, cached locally as
`~/.cache/opencode/models.json`) carries list prices including
`cost.cache_read` and `cost.cache_write`; the `Provider` trait does not expose
them, and the `/models` response intron parses is used only for context and
effort metadata.

Phase 1 records token counts only. A later phase can add:

- `estimated_cache_read_savings_usd = cached / 1e6 * (input_price - cache_read_price)`;
- `estimated_cache_write_premium_usd = cache_write / 1e6 * (cache_write_price - input_price)`;
- a `pricing_source` and `pricing_fetched_at` so the estimate is auditable.

Label any dollar figure **list-price equivalent**, because the provider-reported
`cost` may be zero under a subscription and the tiered prices depend on context
size. Token savings are unambiguous and should ship first.

### 4.6 Tracing

Add a stable target and no content:

```rust
tracing::debug!(
    target: "intron::cache",
    session = %observation.session_id,
    model = %observation.model,
    input = observation.input,
    cached = observation.cached,
    cache_write = observation.cache_write.unwrap_or(0),
    hit_ratio = observation.hit_ratio.unwrap_or(0.0),
    class = observation.class.as_str(),
    suspected = observation.suspected_invalidation,
    "prompt cache observation"
);
```

`warn!` only on a new `MissUnexplained`, with `changed` and `idle_ms` fields.
The state log already mirrors tracing (`crates/intron-ui/src/log.rs`), so this
is visible in `~/.local/state/intron/intron.log` when debug is enabled, and the
JSONL is the durable record. Do not emit a line per streamed chunk.

### 4.7 Status item and state summary

The existing status line is a list of `StatusItem`s
(`crates/intron-ui/src/statusline.rs:75-166`); the composer row already carries
`agent`, `activity`, `model`, `provider` and `effort`. Add one optional item:

- id `cache`, region `composer`, side `left`, order `60`;
- text `cache 96%` from the last observation's hit ratio;
- text `cache 0%` and a trailing `!` for a suspected invalidation;
- hidden when there is no observation or cache is unsupported.

The UI samples `Worker::context_window()` through `SchemeSnapshot`
(`crates/intron-ui/src/lib.rs:739-750`). Add `Worker::cache_summary()` and a
`cache: Option<CacheSummary>` field alongside it. Do not read the JSONL from the
draw path; the summary is bounded and in memory.

`state_json` (`crates/intron-server/src/lib.rs:1511`) should expose:

```json
"cache": {
  "enabled": true,
  "last": {
    "input": 13775,
    "cached": 13493,
    "hitRatio": 0.98,
    "class": "hit",
    "suspectedInvalidation": false
  },
  "session": {
    "requests": 11,
    "hits": 9,
    "misses": 1,
    "suspectedInvalidations": 0,
    "cacheReadTokens": 91549,
    "uncachedTokens": 22868,
    "missingUsage": 0,
    "unsupported": 0
  }
}
```

`hits` counts requests with `cached > 0`; `misses` counts a new miss transition,
not every repeated-miss line; `suspectedInvalidations` counts only
`MissUnexplained` transitions. This keeps the summary stable when a provider
stays missing for several turns. `missingUsage` and `unsupported` make a
provider that stops reporting usage or cache fields visible without scanning the
log.

An optional `intron cache` command (or `/cache` in the TUI) can print the last
N lines and a session summary. It should read the in-memory summary first and
the JSONL only for history. Mark this as phase 4.

## 5. Tests

All tests are offline. No provider network, no keyring, no real API key. A local
loopback server is allowed only if a test genuinely needs HTTP; the usage tests
below do not.

### 5.1 Pure unit tests over synthetic usage

`crates/intron-core/src/message.rs` (or a `cache` test module):

| Test | Assertion |
|---|---|
| `hit_ratio_is_zero_for_empty_input` | `Usage { input: 0, cached: 0 }.hit_ratio() == None`. |
| `hit_ratio_uses_inclusive_input` | `input: 10_000, cached: 9_000` → `0.9`; `uncached() == 1_000`. |
| `cache_write_is_not_a_miss` | `input: 10_000, cached: 0, cache_write: Some(9_000)` → `uncached() == 1_000`, never `10_000`. |
| `deepseek_miss_is_preferred` | `input: 10_000, cached: 9_000, cache_miss: Some(1_000)` → `uncached() == 1_000`. |
| `cached_above_input_is_inconsistent` | `cached > input` flags inconsistency and the observer refuses to classify a drop. |
| `usage_round_trips_old_json` | JSON with only `input/output/cached/cost/reasoning` deserializes with `cache_write == None`, `cache_miss == None`, `cache_reported == false`. |
| `merge_takes_cumulative_maximums` | `merge(input 100, cached 80)` with `merge(output 10)` keeps input/cached and adds output. |

`crates/intron-core/src/cache.rs` (table-driven state machine):

| Sequence of `cached` | Expected classes |
|---|---|
| `0` | `Baseline`. |
| `5000` | `BaselineWarm`, baseline set. |
| `0, 5000, 5000, 0` | `Baseline`, `BaselineWarm`, `Hit`, `MissUnexplained`; one suspicion. |
| `5000, 4950` | `BaselineWarm`, `Hit` (1% drop, within tolerance). |
| `5000, 4000` | `BaselineWarm`, `MissUnexplained` (20% drop). |
| `5000, 0` with a changed system hash | `BaselineWarm`, `MissExpected`, cause `SystemPrompt`. |
| `5000, 0` with a changed tools hash | `BaselineWarm`, `MissExpected`, cause `ToolSchema`. |
| `5000, 0` with a rewritten message | `BaselineWarm`, `MissExpected`, cause `MessagePrefix`. |
| `5000, 0` with a changed model | `BaselineWarm`, `MissExpected`, cause `Model`, baseline reset. |
| `5000, 0` with `idle > ttl` and no hash change | `BaselineWarm`, `MissTtl`, not suspected. |
| `5000, 0, 0` | `BaselineWarm`, `MissUnexplained`, `StillMissing`; one suspicion. |
| `0, 0` with `input < min_cacheable` | `Baseline`, `Baseline`; no suspicion (below the cache minimum). |
| `5000, 6000` | `BaselineWarm`, `Hit`; growth does not lower absolute cached. |
| `5000, 0` with `cache_write = 4000` | `BaselineWarm`, `MissExpected`, cause `CacheWrite`. |
| usage absent | `MissingUsage`, no JSONL line. |
| no cache fields ever | `Baseline`, then `Unsupported` once per model; no suspicion, no JSONL spam. |
| `cached > input` | `Inconsistent`, no suspicion. |

The state machine tests must use a fake clock or injected timestamps, not
`sleep`. Give `CacheChain::observe` a `now: Instant`/timestamp parameter; the
production caller passes `Instant::now()` and `now_iso8601()`.

### 5.2 Fingerprint tests

`crates/intron-core/src/cache.rs`:

- the same wire body twice → identical `combined`, `system`, `tools`,
  `messages`;
- edit `Message.timestamp`, `usage`, `cost`, `model` and `sections` without
  changing the wire projection → identical hashes (proves the internal fields
  are excluded);
- add a `Thinking` block that `openai_messages` does not send → identical
  hashes (proves the fingerprint tracks the wire, not the internal content);
- append a message → `message_count + 1`, old per-message hashes are a prefix;
- rewrite a message → prefix comparison is false;
- reorder two tools → `tools` changes; `combined` changes;
- change `temperature` or `max_tokens` → fingerprint unchanged (not a cache
  key);
- change `reasoning_effort` → `effort` and `combined` change;
- change the model → `wire_model` and `combined` change;
- inject a harness-only tag into the internal request but not into the wire
  body → fingerprint unchanged; assert the tag does not appear in
  `chat_body` output.

`crates/intron-provider/src/opencode.rs`:

- `chat_body` includes no `cache_control`, no `metadata`, no timestamp, no
  session id, no metrics tag; assert the exact top-level keys;
- `cache_fingerprint` for the OpenCode body matches the hashes of
  `body["messages"]`, `body["tools"]`, `body["model"]` and
  `body["reasoning_effort"]`.

### 5.3 Provider fixture tests for each wire shape

Add small JSON fixtures and load them with `include_str!` from the existing
`#[cfg(test)] mod tests` in `crates/intron-provider/src/opencode.rs`. Keeping
them in `src` lets the tests call the private `decode_usage` without making it
public.

`crates/intron-provider/tests/fixtures/usage/`:

| Fixture | Fields | Expected `Usage` |
|---|---|---|
| `openai_cached.json` | `prompt_tokens: 12000`, `completion_tokens: 300`, `prompt_tokens_details.cached_tokens: 10240`, `completion_tokens_details.reasoning_tokens: 40` | input 12000, output 300, cached 10240, write None, miss None, reasoning 40, uncached 1760. |
| `anthropic_native.json` | `input_tokens: 2000`, `output_tokens: 100`, `cache_read_input_tokens: 10000`, `cache_creation_input_tokens: 500` | input 12500, cached 10000, write Some(500), uncached 2000. |
| `deepseek_hit_miss.json` | `prompt_tokens: 12000`, `completion_tokens: 300`, `prompt_cache_hit_tokens: 10240`, `prompt_cache_miss_tokens: 1760` | input 12000, cached 10240, miss Some(1760), uncached 1760. |
| `zai_cached.json` | `prompt_tokens: 12000`, `cached_tokens: 10240` | input 12000, cached 10240. |
| `digitalocean_read_created.json` | `prompt_tokens: 12000`, `cache_read_input_tokens: 10000`, `cache_created_input_tokens: 500` | input 12000, cached 10000, write Some(500). |
| `opencode_go_observed.json` | the real observed shape: `prompt_tokens: 12209`, `completion_tokens: 773`, `prompt_tokens_details.cached_tokens: 9577`, `completion_tokens_details.reasoning_tokens: 385`, `cost: 0.0` | input 12209, cached 9577, reasoning 385, cost Some(0.0). |
| `partial_message_start.json` | `input_tokens: 2000`, `cache_read_input_tokens: 10000` | input 12000, cached 10000, output 0. |
| `partial_message_delta.json` | `output_tokens: 100` | merged with the previous line: input 12000, cached 10000, output 100. |

`decode_usage` precedence must be explicit and tested:

1. input: `prompt_tokens`, else `input_tokens + cache_read + cache_write`;
1. cache read: if `prompt_cache_miss_tokens` is present together with
   `prompt_cache_hit_tokens`, use `prompt_cache_hit_tokens` (DeepSeek's explicit
   pair); otherwise `prompt_tokens_details.cached_tokens`, then
   `prompt_cache_hit_tokens`, then `cached_tokens`, then
   `cache_read_input_tokens`;
1. cache write: `prompt_tokens_details.cache_write_tokens`, then
   `cache_created_input_tokens`, then `cache_creation_input_tokens`;
1. cache miss: `prompt_cache_miss_tokens`;
1. output: `completion_tokens`, else `output_tokens`;
1. reasoning: `completion_tokens_details.reasoning_tokens`, else
   `reasoning_tokens`;
1. cost: `cost`, else `/opencode/list_cost`.

If two cache-read paths are present with different values and they are not
DeepSeek's explicit hit/miss pair, prefer the first and log `debug!` once. Do
not silently add them; they are alternative locations, not disjoint counters.

Add a pure SSE-path test: feed a `data: {"usage":...}\n\n` frame through
`SseBuffer::push`, decode it with `StreamState::decode`, feed a second frame
with `output_tokens` only, and assert `state.finish().usage` preserves both
input and cached. This covers SSE framing, usage merge and the final message
without a server.

### 5.4 Integration test: a cache-read drop is reported

`crates/intron-server/tests/cache_metrics.rs` (one test binary, one Worker, per
the existing `tests/worker.rs` pattern):

1. Isolate `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and
   `XDG_RUNTIME_DIR` with `tempfile::tempdir`.
1. Write a mock script with four turns:
   - turn 1: `bash` tool call, `usage: {input: 5000, output: 10, cached: 0}`;
   - turn 2: `bash` tool call, `usage: {input: 8000, output: 10, cached: 5000}`;
   - turn 3: `bash` tool call, `usage: {input: 9000, output: 10, cached: 5000}`;
   - turn 4: final text, `usage: {input: 10000, output: 10, cached: 0}`.
1. Start `Worker::new(WorkerOptions { provider: "mock", mock_script: Some(path), no_init: true, no_skills: true, .. })`.
1. `worker.prompt("cache metrics privacy probe").await`.
1. Assert:
   - `state_json()["cache"]["session"]["suspectedInvalidations"] == 1`;
   - `state_json()["cache"]["last"]["class"] == "miss_unexplained"`;
   - the JSONL at `$XDG_STATE_HOME/intron/cache-metrics.jsonl` has four
     `"kind": "cache"` lines;
   - line 1 is `baseline`, line 2 is `baseline_warm`, line 3 is `hit`, line 4
     is `miss_unexplained` with `suspected_invalidation: true`, `changed` all
     false except `messages_appended > 0`;
   - the file does not contain `"cache metrics privacy probe"` or the tool
     output string (no content leak);
   - the file does not contain the API key or any `Authorization` header.

The fake usage is supplied by the mock provider's existing `MockTurn.usage`
field (`crates/intron-provider/src/mock.rs:20-28`); no new fake is required.
The mock uses the default `CacheFingerprint::from_request`, so the test proves
the agent + observer path, while the OpenCode fixture tests prove the real wire
path.

A second integration test in the same binary or a unit test in
`crates/intron-server/src/cache_metrics.rs` proves rotation:

- seed the file with `MAX_FILE_BYTES` bytes, record one observation, assert
  `.1` exists and the current file has one line;
- point the log at a path whose parent is a file, record, and assert a warning
  rather than a panic (mirror `http_log::tests::a_bad_log_path_is_a_warning_not_a_failure`).

### 5.5 No-network rule

- Usage fixture tests call `decode_usage` and `StreamState::decode` directly.
- The integration test uses `MockProvider`, not `OpenCodeProvider`.
- No test reads `OPENCODE_API_KEY`, the keyring or a real session file.
- The only timestamps used in the state machine tests are injected, never
  `sleep`.

## 6. Phased implementation

### Phase 0 — capture the real OpenCode Go usage shape (plan-only until approved)

**Why:** the observed `cached` values prove the OpenAI cache-read path, but not
whether the gateway also sends cache-write/miss fields. A wrong assumption here
would make a `cache_write` classification impossible.

**Change:** behind `INTRON_USAGE_TRACE=1`, emit one `debug!` line per request
with the numeric `usage` object's keys and values, no messages, no headers. Or
run one explicit live request outside the test suite and save the JSON object
into `crates/intron-provider/tests/fixtures/usage/opencode_go_raw.json`.
Neither is part of CI. Mark this phase plan-only; do not ship the env var
without a decision on whether raw usage logging is acceptable.

**Files:** `crates/intron-provider/src/opencode.rs` (debug hook only), a fixture
under `crates/intron-provider/tests/fixtures/usage/`.

**Exit criteria:** a documented list of the exact OpenCode Go usage keys, and a
decision on whether `cache_write`/`cache_miss` exist.

### Phase 1 — decode every shape and merge cumulative frames

**Files:**

- `crates/intron-core/src/message.rs`
  - add `cache_write: Option<u64>`, `cache_miss: Option<u64>`,
    `#[serde(skip)] cache_reported: bool`;
  - add `hit_ratio()`, `uncached()`, `is_consistent()`, `merge(&mut self, other)`;
  - keep all existing fields and serde names; old session files must load.
- `crates/intron-provider/src/opencode.rs`
  - rewrite `decode_usage` with the precedence table above;
  - replace `self.usage = decode_usage(...)` with a merge;
  - add the fixture tests and the pure SSE merge test.
- `crates/intron-provider/tests/fixtures/usage/*.json`

**Data shape:** `Usage` grows two optional fields and one transient flag; no
existing field changes type or meaning. `MessageUpdate::Usage` flattens `Usage`
(`crates/intron-core/src/event.rs:29-32`), so the new optional fields are
additive and a client that ignores unknown fields is unaffected. Old session
files load with `cache_write = None`, `cache_miss = None`,
`cache_reported = false`.

**Exit criteria:** every fixture decodes to the expected values; a
`message_start` + `message_delta` pair preserves input and cached; old session
JSON round-trips.

### Phase 2 — pure fingerprint and observation model

**Files:**

- new `crates/intron-core/src/cache.rs`
  - `CacheFingerprint`, `CacheChanges`, `CacheObservation`,
    `CacheThresholds`, `CacheClass`, `CacheCause`, `CacheChain`;
  - `CacheFingerprint::from_request` (semantic fallback) and
    `CacheFingerprint::from_wire_body` (used by the provider override);
  - `CacheChain::observe(...)` with injected timestamps;
  - tests from §5.1 and §5.2.
- `crates/intron-core/src/lib.rs` — `pub mod cache;`
- `crates/intron-core/src/provider.rs`
  - plan-only addition:
    `fn cache_fingerprint(&self, request: &ProviderRequest) -> Option<CacheFingerprint>`
    with a default `Some(CacheFingerprint::from_request(request))`;
- `crates/intron-provider/src/opencode.rs`
  - override `cache_fingerprint` to build `chat_body` and hash the wire fields.

**Data shape:** `CacheFingerprint` as in §3.1; `CacheObservation` as in §2.2.

**Exit criteria:** the state-machine table is green; the fingerprint is stable
under internal `Message` field edits and changes under tool order, model,
effort, system or message edits; no I/O in `intron-core::cache`.

### Phase 3 — record and expose the summary

The hook is one place in `Agent::run_turn`, after the request is final:

```
build request (context_messages, tools, temperature, max_tokens, effort)
hooks.prepare_request(&mut request)
let fp = provider.cache_fingerprint(&request)
let message = provider.stream(request, tx).await?
metrics.record(CacheSample {
    session_id, provider: provider.name(), model, effort,
    stop_reason: message.stop_reason, fingerprint: fp, usage: message.usage,
})
```

The fingerprint is taken after `prepare_request`, so a plugin mutation is
included; the usage is taken from the final message, so it is the accumulated
value rather than an intermediate frame.

**Files:**

- new `crates/intron-server/src/cache_metrics.rs`
  - `CacheMetrics` holds `Mutex<HashMap<String, CacheChain>>` plus a summary per
    session, capped at `max_chains`;
  - implements `CacheSink`; appends one JSONL line per observation;
  - rotation and bad-path handling copied from `http_log` or extracted into a
    shared `jsonl` helper;
  - `summary(session_id) -> Option<CacheSummary>`;
  - tests for rotation, privacy and bad paths.
- `crates/intron-provider/src/mock.rs`
  - set `cache_reported = true` on any `MockTurn.usage` in `new` and after
    `from_json` deserialization, so the offline integration test exercises the
    observer rather than the `Unsupported` branch. The field is
    `#[serde(skip)]`, so the script cannot set it directly.
- `crates/intron-core/src/cache.rs`
  - `CacheSink` trait and `CacheSample<'a>` (if the sink lives in the server,
    the trait can live in core so `intron-agent` only depends on core);
- `crates/intron-agent/src/lib.rs`
  - `Agent.cache: Option<Arc<dyn CacheSink>>`;
  - in `run_turn`, after `prepare_request`, call
    `self.provider.cache_fingerprint(&request)`;
  - after the provider stream returns, call `sink.record(CacheSample { ... })`
    with `message.usage`, `stop_reason`, timestamps and metadata.
- `crates/intron-server/src/lib.rs`
  - `Inner.cache_metrics: Arc<CacheMetrics>`;
  - construct it from `settings.cache_metrics` and
    `config::cache_metrics_file()`;
  - pass `Some(metrics.clone())` to `Agent` in `run`;
  - `Worker::cache_summary()`;
  - `state_json()["cache"]`.
- `crates/intron-server/src/subagent.rs`
  - pass the parent's `cache_metrics` to both child-Agent construction sites
    (`subagent.rs` around the two `Agent { ... }` blocks).
- `crates/intron-core/src/config.rs` — `cache_metrics_file()`.
- `crates/intron-core/src/settings.rs` — `cache_metrics: bool` default `true`;
  add it to the settings JSON and, if it should be live-configurable, to the
  `Settings::get` and `,set` key table. No `normalize` change is needed for a
  plain boolean.
- `crates/intron-server/tests/cache_metrics.rs` — the integration test.

**Data shape:** the JSONL line in §4.2; the `state_json` summary in §4.7.

**Exit criteria:** a four-turn mock run reports one suspected invalidation;
the JSONL has no message content; rotation passes; a disabled setting writes
nothing and skips fingerprinting.

### Phase 4 — surfacing (optional, plan-only)

**Files:**

- `crates/intron-ui/src/statusline.rs` — add the `cache` composer item and its
  truncation/visibility tests.
- `crates/intron-ui/src/lib.rs` — add `cache: Option<CacheSummary>` to the
  `SchemeSnapshot` and `App` state; pass `cache_status(...)` into the composer
  line; add a `CacheSummary` display helper and tests.
- `crates/intron-server/src/lib.rs` — `Worker::cache_summary()` is already
  phase 3; this phase only wires it to the UI.
- `crates/intron/src/main.rs` and the TUI command table — optional `/cache`
  and `intron cache` summary commands.
- Optional pricing: read `cost.cache_read`/`cost.cache_write` from `/models`,
  estimate list-price savings, label the source.

**Exit criteria:** the status item appears only when a cache observation exists,
does not shift the existing items at narrow widths, and a suspected miss is
visible without reading the log.

### Non-goals

- Sending `cache_control`, choosing breakpoints, or changing the prompt to make
  the cache hit more often.
- Claiming a server-side invalidation reason.
- Storing prompts, messages, tool arguments or tool results in the metrics file.
- A SQLite ledger or a cross-machine aggregation service.
- Changing any existing session wire shape in a breaking way.

## 7. Open questions and risks

1. **What exactly does OpenCode Go return?** The observed session proves
   `prompt_tokens_details.cached_tokens`; it does not prove
   `cache_write_tokens`, `prompt_cache_hit_tokens` or
   `prompt_cache_miss_tokens`. Phase 0 must settle this before relying on a
   write/miss classification.
1. **What is OpenCode Go's cache TTL?** The 52 m gap produced a miss, but that
   does not distinguish 5 min from 1 h. A controlled experiment (1, 5, 10, 60
   min idle with an identical prefix) would answer it. It is a live, billable
   experiment; not part of CI.
1. **Does `x-opencode-session` affect routing or cache affinity?** The header is
   sent (`opencode.rs:222`). If the gateway uses it for sticky routing, a
   session switch can cause a miss that is neither a prompt change nor a TTL.
   The observation records the session id, so the correlation is visible, but
   causation is not.
1. **Does `reasoning_effort` change the cache key?** Intron sends it only when
   the model advertises levels (`chat_body:300-306`). The plan treats an effort
   change as expected; if the gateway ignores effort for caching, this is a
   false attribution, not a false alarm.
1. **Partial usage frames.** The merge uses per-field maxima. That is correct
   for cumulative OpenAI usage and for Anthropic's `message_start` +
   `message_delta`, but wrong for a provider that sends per-iteration deltas.
   No such provider is in tree; document the assumption and add a fixture if one
   appears.
1. **Provider-side prompt rewriting.** If the gateway injects cache markers or
   normalizes tool schemas after intron's body, the hash can differ from the
   provider's actual prefix. The resulting miss is `MissUnexplained`; do not
   "fix" it by adding the hidden fields to the request.
1. **Hash cost.** Hashing the whole wire body per request is extra CPU. A
   100k-token conversation is a few hundred KB; SHA-256 is sub-millisecond to a
   few milliseconds, comparable to the JSON serialization the provider already
   does. If it shows up in profiles, hash per message incrementally and cache
   message hashes; do not skip the hash, or attribution is lost.
1. **Memory.** One `CacheChain` per active session, capped at 128; each stores
   the previous observation and up to 4,096 message hashes (128 KB at worst per
   chain). That is bounded but not tiny; adjust `max_chains` and
   `max_message_hashes` after measuring real sessions.
1. **Multi-process writes.** The append mutex is process-local. Two processes
   can interleave lines in theory. Use `flock` or per-process files if that
   becomes real; for now, document and keep lines small.
1. **Privacy of hashes.** SHA-256 of a known system prompt is a fingerprint.
   The file is local and contains no preimage. If the file is ever shared, add
   a per-install salt or hash the section hashes again with a random key.
1. **False negatives at the start.** After a process restart the first request
   is a baseline, even if the provider cache is warm. A drop on that first
   request cannot be measured because there is no previous chain. This is
   acceptable; the alternative (persisting the chain across restarts) adds
   state and stale-hash risk.
1. **Concurrent children.** A child can evict a parent's cache. The per-session
   chains show the drop; the provider cache is shared, so the cause is not
   local. Label `MissUnexplained`, not a harness bug.

## Appendix: code map

| Concern | Location |
|---|---|
| `Usage` fields | `crates/intron-core/src/message.rs:39-52` |
| `Message` non-wire fields | `crates/intron-core/src/message.rs:116-137` |
| Usage decode | `crates/intron-provider/src/opencode.rs:629-652` |
| Usage frame replacement | `crates/intron-provider/src/opencode.rs:504-510` |
| Final message usage | `crates/intron-provider/src/opencode.rs:595-626` |
| Chat body | `crates/intron-provider/src/opencode.rs:281-308` |
| OpenAI message projection | `crates/intron-provider/src/opencode.rs:394-462` |
| SSE parser | `crates/intron-provider/src/opencode.rs:654-678` |
| Agent request assembly | `crates/intron-agent/src/lib.rs:217-265` |
| System prompt assembly | `crates/intron-agent/src/lib.rs:293-310` |
| Tool schema filter | `crates/intron-agent/src/lib.rs:59-79` |
| Worker run and Agent construction | `crates/intron-server/src/lib.rs:905-1003` |
| Context window status sample | `crates/intron-server/src/lib.rs:335-369`; `crates/intron-ui/src/lib.rs:739-750` |
| `state_json` | `crates/intron-server/src/lib.rs:1511` |
| Session append/context | `crates/intron-core/src/session.rs:381-385, 409-418, 456-462` |
| XDG state dir | `crates/intron-core/src/config.rs:35-38, 105-111, 160-167` |
| HTTP error JSONL rotation | `crates/intron-provider/src/http_log.rs:17-24, 241-290` |
| Status items | `crates/intron-ui/src/statusline.rs:75-166` |
| TUI usage consumption | `crates/intron-ui/src/lib.rs:3142-3144, 3343-3345, 3851-3866` |
| Mock usage injection | `crates/intron-provider/src/mock.rs:20-28, 240-255` |
| Worker test isolation | `crates/intron-server/tests/worker.rs:1-40` |
