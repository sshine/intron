# Rate limits and subagents

Status: design plan, 2026-12-06. Code read: intron-rs `a9822f4`, OpenCode
`045e9e3a23`.

This plan covers the two features together because they share one scarce
resource: a provider key. A subagent is another consumer of the same key, and a
retry is another request against the same window. Building a ledger without a
governor produces statistics nobody can act on; building subagents without a
governor multiplies 429s.

## Maintainer decisions (2026-12-06)

- **A 429 may be either a short throttle or a 5-hour / 7-day plan window.** One
  machine handles both: classify the failure, then wait for the window to
  reset. The maintainer is currently at 86% of the 7-day window with about ten
  hours left, so the real response can be observed by deliberately exhausting
  it.
- **Observe before inferring.** Every failed provider HTTP response must be
  logged with its status, headers (`Retry-After`, `x-ratelimit-*`, request
  ids), endpoint and a body excerpt. A separate change adds
  `$XDG_STATE_HOME/intron/http-errors.jsonl`; the inference in Part A is
  written against that log, not against guesses.
- **Sleep through a quota window; do not fail.** A 5-hour or 7-day reset is a
  dormant state: the UI shows the agent as dormant with the reset time. Only
  failures where waiting is pointless (invalid or expired key, account closed,
  permission denied) fail immediately.
- **Mid-stream retry billing** is restated below; the maintainer wants the
  trade-off explained rather than decided yet.
- **Subagents inherit the parent's model** until agent profiles exist.
- **Registration ownership is `Init`, `Plugin`, `Agent(id)`, `Turn{agent,
  turn}`.** `Agent` replaces `Session` as the default ephemeral scope. The root
  conversation agent uses the session id as its agent id; a child gets
  `Agent(child)`, so it cannot rewrite the parent's registrations. There is no
  separate "when do I use Session instead" decision: every eval belongs to an
  agent.
- **Subagents are full actors, not just request/response children.** They are
  first-class agents with their own session, focusable in the UI, a parent link
  that is the default communication relation rather than a containment
  restriction, and the ability to run for purposes other than replying to the
  parent. Depth is configurable (`maxDepth`), not fixed at one.
- **Child sessions appear** in the session list and index like any other
  session.

### Restated: mid-stream retry billing

Suppose the provider has already streamed some tokens and then the request
fails with a 429 or a dropped connection. The provider may still bill for the
partial generation. A retry from scratch sends the whole prompt again and is
billed again. The question is whether that duplicate cost is acceptable, or
whether intron should keep the partial answer and leave the retry to the user.
The plan currently keeps the partial answer and only retries before the first
SSE frame.

## Recommendation

1. Ship visible retry first. A 429 currently ends the run because
   `OpenCodeProvider::stream` turns every non-success status into
   `ProviderEvent::Error` plus a synthetic assistant message
   (`crates/intron-provider/src/opencode.rs`, `stream`). Retry a 429/503 before
   the first SSE frame, honour `Retry-After`, and show "retrying in Ns".
1. Do not auto-retry after the first token. intron streams deltas straight into
   the transcript; a mid-stream retry would duplicate text or require a new
   reset event. In v1 the partial answer stays, the run ends with
   `StopReason::Error`, and the user retries.
1. Reuse `ProviderEvent::Retry` and the existing `MessageUpdate::Unknown`
   payload for the first slice. No protocol bump, no new event variant.
1. Record usage in SQLite via a small `intron-ledger` crate (`rusqlite`,
   bundled) at `$XDG_STATE_HOME/intron/usage.db`, one row per attempt. Keep the
   row types and `UsageSink` in `intron-core`; keep `rusqlite` out of core and
   the provider. Hash the API key with the `sha2` dependency intron-core already
   has; never write the key.
1. Put one concurrency governor per `Worker`, shared by the parent turn, plugin
   `generate_text`, and child agents. Gate per `(provider, key fingerprint)`,
   not per model, because advertised limits are key-scoped.
1. Define a subagent as a first-class child agent: its own `Session` with
   `parentId`, a fresh context, its own `Agent` loop, its own registration
   scope and a restricted `ToolRegistry`. The parent is the default
   communication edge, not a containment boundary. `maxDepth` is configurable.
1. The first subagent slice is still synchronous: a `task` tool with the
   parent's tools minus `task`, filtered by a deny-list permission policy. The
   data model and session records are actor-shaped from day one, so background
   children, steering and focus in the overview arrive without a rewrite.
1. Use promptui's existing `AgentOverview` widget for the overview instead of
   inventing tabs. It already has a tree, statuses, per-agent message lists,
   token counts, and `Ctrl+A` mode cycling. Use `Ctrl+D` for interrupt (the app
   already intercepts control keys before `Input::from`), and a separate filter
   key for inactive children because `Ctrl+A` is taken by the widget.
1. Make registration lifetime explicit: `Init`, `Plugin(id)`, `Agent(id)`,
   `Turn{agent,turn}`. `Agent` is the default ephemeral scope; the root agent
   uses the session id and a child has its own id. REPL `,expr` registrations
   are agent-scoped and do not auto-persist. A child's registrations are
   cleared when the child ends and never touch the parent's.
1. Keep the parent of zero children behaviourally identical. Every new session
   field is optional; a new `subagent` entry kind is ignored by
   `Session::context_messages` and `RecapFacts`.

## Part A: token ledger and rate-limit inference

### A.1 What intron tracks today

`Usage` (`crates/intron-core/src/message.rs`) has `input`, `output`, `cached`,
`cost`, and `reasoning`. The provider decodes it from any chunk that carries a
`usage` object (`decode_usage` in `opencode.rs`) and sends `ProviderEvent::Usage`; the agent
forwards it as `MessageUpdate::Usage`; the worker persists it on the assistant
message via `on_message`; the TUI reads it for the context counter
(`crates/intron-ui/src/lib.rs`, `on_update` and `MessageEnd`).

What is missing:

- No request-level record. A successful `Message` has usage, but a failed
  attempt has none: the synthetic error message from `error_message` has no
  usage, no status, no duration, and no headers.
- No key identity. `OpenCodeProvider` holds the raw key; `AuthStore::resolve_key`
  returns it; `mask_key` exists only for display.
- No 429 count, no `Retry-After`, no observed concurrency, no request duration.
- `Worker::state_json` reports the context window but not spend or rate.
- `Session` is per conversation, not per key, and has no columns for status,
  headers, or observed concurrency. The ledger is a separate store from the
  transcript, even though both are append-oriented.

The ledger is therefore a new, separate store, keyed by credential rather than
by conversation.

### A.2 Identity: provider, endpoint, key, model

A limit is attached to a credential, not to a conversation. The identity tuple
is:

```
(provider, endpoint, key_id, model)
```

`key_id` is the first 16 hex characters of SHA-256 over the key bytes. `sha2`
is already a workspace dependency and `intron-core` already depends on it, so
this costs nothing. BLAKE3 would be faster, but the hash runs once per provider
construction, not per token; a new dependency buys nothing.

```rust
pub struct KeyId(String);

impl KeyId {
    pub fn of(key: &str) -> Self {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(key.as_bytes());
        let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        Self(hex)
    }
}
```

`endpoint` is the configured base URL with the trailing slash removed
(`https://opencode.ai/zen/go/v1`), not just the origin: two routes on one host
can have different quotas. The same key through a proxy or a different gateway
has a different quota, so it must not aggregate with the direct endpoint. The
URL is not secret. Add it to
`ProviderRequest`? No: the provider knows its own `base_url`, and the ledger
record is written by the provider, so it can fill the field itself.

Compute `KeyId` in `build_provider` in `crates/intron-server/src/lib.rs`, next
to `AuthStore::require_key`. Keep `OpenCodeProvider::new(key)` for `auth login`
validation and add `OpenCodeProvider::with_usage(key, key_id, sink, endpoint)`
for the worker; otherwise the two validation call sites in
`crates/intron/src/main.rs` have to invent a ledger. The mock provider can no-op
the sink, or use a fixed `KeyId::of("mock")` if offline tests need records; a
no-op is simpler. Never log the key; add a unit test
that writes a record and asserts the file does not contain the key, the string
`Authorization`, or a `Bearer ` prefix.

### A.3 Storage: SQLite in a small `intron-ledger` crate

The maintainer chose SQLite. Recommendation: a new `intron-ledger` crate built
on `rusqlite` with the `bundled` feature. Keep the row types and the
`UsageSink` trait in `intron-core::usage`, and keep the provider depending only
on those types. The server constructs the ledger and passes an
`Arc<dyn UsageSink>` to the provider. This keeps SQLite out of `intron-core`
(the contract hub) and out of the provider.

Why `rusqlite` and not `sqlx`:

- One writer thread and one connection are enough. `sqlx` brings an async
  runtime, a connection pool, and a macro/tooling story we will not use.
- `rusqlite` with `bundled` compiles the same SQLite on every target and does
  not require a system `libsqlite3`. The musl targets in `rust-toolchain.toml`
  need a C compiler in the devshell, which the Nix shell already has.
- Synchronous calls are fine because they run on a dedicated thread, not on a
  Tokio worker. The async side only sends a message.

Schema, version 1 (`PRAGMA user_version = 1`):

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE attempts (
    id             INTEGER PRIMARY KEY,
    ts_ms          INTEGER NOT NULL,
    dur_ms         INTEGER NOT NULL,
    provider       TEXT    NOT NULL,
    endpoint       TEXT    NOT NULL,
    key_id         TEXT    NOT NULL,
    model          TEXT    NOT NULL,
    session_id     TEXT    NOT NULL,
    parent_id      TEXT,
    attempt        INTEGER NOT NULL,
    status         INTEGER,
    kind           TEXT    NOT NULL,
    input          INTEGER NOT NULL DEFAULT 0,
    output         INTEGER NOT NULL DEFAULT 0,
    cached         INTEGER NOT NULL DEFAULT 0,
    reasoning      INTEGER NOT NULL DEFAULT 0,
    cost           REAL,
    retry_after_ms INTEGER,
    inflight       INTEGER NOT NULL,
    error          TEXT
);

CREATE INDEX attempts_key_ts   ON attempts(provider, key_id, ts_ms);
CREATE INDEX attempts_model_ts ON attempts(provider, key_id, model, ts_ms);
CREATE INDEX attempts_kind_ts  ON attempts(kind, ts_ms);

CREATE TABLE limit_buckets (
    attempt_id  INTEGER NOT NULL REFERENCES attempts(id) ON DELETE CASCADE,
    metric      TEXT    NOT NULL,
    window_ms   INTEGER,
    limit_value INTEGER,
    remaining   INTEGER,
    reset_ms    INTEGER,
    PRIMARY KEY (attempt_id, metric)
);
```

`ts_ms` is Unix milliseconds, `dur_ms` is wall-clock duration, `status` is the
HTTP status or `NULL` for a transport failure. `kind` is the classification
(`ok`, `rate_limited`, `quota_exceeded`, `server_error`, `transport`,
`stream_error`, `aborted`). `limit_buckets` is normalized so a query can ask
"which bucket did the provider advertise" without parsing JSON; cap it at eight
rows per attempt.

Write path:

- The ledger opens the database at `$XDG_STATE_HOME/intron/usage.db` (add
  `config::usage_db()` and `ensure_layout`). Set file mode 0600; WAL and SHM
  inherit.
- `Ledger::record(AttemptRecord)` does a bounded `try_send` to a dedicated
  `std::thread` that owns the `Connection`. The thread drains the channel,
  writes up to 64 rows in one transaction, commits, and repeats. A full channel
  drops the row and increments a counter exposed in `state_json`; losing a
  telemetry row is better than blocking a provider request.
- Reads go through the same thread as `Query(UsageQuery, oneshot)` so a
  `/usage` query cannot race the writer. The CLI (`intron usage`) opens the
  database read-only in its own process.
- `synchronous=NORMAL` plus WAL commits to the OS without an fsync per row; a
  power loss can lose the last transactions but cannot corrupt the database.
  That is the right trade for a ledger.
- Retention: at startup, `DELETE FROM attempts WHERE ts_ms < now - 30 days`;
  the cascade removes buckets. Do not `VACUUM` on every boot; the file grows
  slowly and `PRAGMA auto_vacuum=INCREMENTAL` (set when the database is created)
  plus an occasional `PRAGMA incremental_vacuum(1000)` keeps it reasonable.
- Multiple intron processes can write the same database: WAL allows one writer
  and many readers, and `busy_timeout=5000` makes the second writer wait. This
  replaces the append-interleaving problem a plain JSONL ledger would have, and
  is the main reason SQLite is the better choice here.
- Migrations: a `user_version` check at open; a version newer than the binary
  is an error ("this ledger was written by a newer intron"), not a silent
  downgrade. Each migration is a numbered SQL string in `intron-ledger`.

Queries for the windows in A.5 are simple and indexed:

```sql
SELECT count(*), sum(input), sum(output), sum(cached), sum(cost)
FROM attempts
WHERE provider = ?1 AND key_id = ?2 AND ts_ms >= ?3;
```

and for a trend, group by `ts_ms / 60000`. At two requests per second an hour
is 7,200 rows; even a laptop scans that instantly with the index.

### A.4 Record shape

One row per HTTP attempt, success or failure. Attempts, not logical requests: a
retry is a second row with `attempt: 2`, which is exactly what a 429 count
needs. The logical record is:

```json
{
  "ts_ms": 1796558400123,
  "dur_ms": 842,
  "provider": "opencode-go",
  "endpoint": "https://opencode.ai/zen/go/v1",
  "key_id": "a1b2c3d4e5f60718",
  "model": "opencode-go/glm-5.3",
  "session_id": "intr_...",
  "parent_id": null,
  "attempt": 1,
  "status": 200,
  "kind": "ok",
  "input": 1200,
  "output": 340,
  "cached": 800,
  "reasoning": 0,
  "cost": 0.004,
  "retry_after_ms": null,
  "inflight": 1,
  "limits": {
    "requests": {"limit": 60, "remaining": 59, "reset_ms": 1000}
  },
  "error": null
}
```

Rules:

- `inflight` is sampled from the governor at request start. With `dur_ms` it
  also allows interval-overlap queries.
- `limits` keeps only parsed buckets, at most eight, never a raw header dump.
  A raw dump can contain request ids and account details and grows without
  bound.
- `error` is the provider's message shortened to 200 characters. Do not store
  the response body by default: error bodies sometimes echo the request, and
  intron prompts contain user code. Add a `--debug-headers` switch later if a
  provider needs diagnosis.
- Cost is whatever the provider reported (`Usage.cost`); do not estimate for
  providers that do not report it.
- `parent_id` is the parent session id when the record comes from a child
  agent, `null` otherwise. The provider does not open session files to find it:
  add `parent_id: Option<String>` to `ProviderRequest` (with `#[serde(skip)]`,
  like `abort`) and let the child `Agent` carry the value the manager gave it.

The provider records at the end of the attempt, so a crashed attempt is absent.
That is preferable to a start/end pair that needs repair on boot, and the
missing row is visible as a gap in `inflight` overlap.

### A.5 Aggregates: in-memory ring plus SQL windows

SQLite is the event log and the source of truth. Do not maintain a second
persisted aggregate that can disagree with it.

- A 1-second ring of 300 samples (5 minutes) in memory, per
  `(provider, key_id, model)`, for the live sparkline and instantaneous rate.
  `Sample { requests: u16, input: u32, output: u32 }` is 16 bytes; 4.8 KB per
  model. Seeded from the last five minutes of `attempts` when the TUI opens, so
  a restart does not show an empty sparkline.
- 1m, 5m, 1h, and 24h are SQL queries over `attempts`, using the
  `(provider, key_id, model, ts_ms)` index. No minute-bucket table: at
  realistic volumes the index scan is cheaper than keeping a rollup correct.
  If a 30-day trend becomes slow, add an hourly rollup then, not now.
- `intron usage --since 30d` groups by day in SQL. `--all` is the same query
  with no lower bound.
- Inference queries are cached in memory for the 400 ms UI sample or for the
  duration of a `/usage` command; do not run a query per draw.

Granularity is one second for the live view and one minute for inference;
sub-second buckets cost memory and answer no question a human asks. The
`attempts.dur_ms` and `inflight` columns let a future query compute observed
concurrency by interval overlap, but the first `/usage` only needs
`max(inflight)` per window.

This is the "event log with on-demand aggregation" option, with SQLite as the
log. The only in-memory aggregate is the 5-minute ring; it is a cache and may
be dropped at any time without losing data.

### A.6 Inferring limits

There are three sources, in descending confidence.

**Advertised.** Parse `x-ratelimit-limit-*`, `x-ratelimit-remaining-*`,
`x-ratelimit-reset-*`, and `anthropic-ratelimit-<bucket>-{limit,remaining,reset}`
into `LimitBucket { metric, window, limit, remaining, reset }`. These are the
only numbers we should present as a limit. OpenCode's
`packages/ai/src/route/executor.ts` (`rateLimitDetails`) is the reference for the
header families; it deliberately uses `Retry-After` only for the delay and
keeps the buckets as data.

OpenCode avoids inference for its own product because the server returns the
budgets: `packages/schema/src/usage-limits.ts` models rolling/weekly/monthly Go
meters and per-model or pooled budgets, and
`packages/tui/src/util/usage-limits.ts` takes the tightest limit, computes
`left`, and labels it `low` when it covers fewer than three context-filling
requests and `out` when it covers fewer than one. That is a good presentation
rule to borrow once intron has a number: express headroom in requests, not in
tokens, because the next request's size is what matters.

**Refused.** A 429 at time `t` is evidence. For a window `W` and a metric `M`:

```
lower(W) = max over observed t of M((t - W, t])
upper(W) = M((refusal - W, refusal)) + c
```

where `c` is 1 request for a request limit, or the refused request's
input+output tokens for a token limit. So `lower <= limit < upper`. A refusal at
a rate far below the observed peak means the window is longer, the metric is
different (daily budget), or the limit is per-model; lower the confidence.

**Observed.** With no 429, the maximum sustained rate is a lower bound only:
"at least 42 requests/min; no refusal seen." Never present it as the limit.

Window selection: if the provider advertises a window, use it. Otherwise test
`W ∈ {60s, 300s, 3600s}` and pick the window with the tightest bracket across
refusals. If refusals repeat with period `P`, add `P` as a candidate. Store the
chosen window with the observation; do not let it silently change between
renders.

Confidence:

| Evidence | Confidence | Wording |
|---|---|---|
| Advertised limit header | high | "60 requests/min, 59 left" |
| >= 3 refusals, bracket \<= 1.25x lower | high | "refused at 58-61 requests/min" |
| 1 refusal, bracket \<= 2x lower | medium | "refused around 60 requests/min" |
| No refusal, peak only | low | "at least 42 requests/min observed" |
| Refusal far below peak | low | "refused at 42; window unknown" |

Per-provider versus per-model: OpenAI-compatible limit headers are normally
key-scoped, so an advertised bucket is a key observation. Observed rates exist
per model and in aggregate. Report both: "glm-5.3: at least 30 req/min;
all models: at least 42 req/min". A model-level cap can be inferred only when
model A refuses while model B keeps succeeding at the same aggregate rate; that
is a heuristic, label it "possibly model-specific". Do not build a classifier.

Hedging is not optional. The provider may change limits without notice, the
window may be a rolling 5-hour budget rather than a minute, and a shared
workspace can consume the same key. The UI should say "observed", "refused",
or "advertised", never "your limit".

### A.7 Presentation later

Do not build UI in the ledger milestone. Expose the data through two cheap
surfaces:

- `intron usage [--since 7d] [--model M] [--csv]` as a new `Command` variant in
  `crates/intron/src/main.rs`. It opens the ledger read-only, constructs no
  `Worker`, and prints either a fixed-width table or CSV to stdout. This is the
  export path and the debugging path in one command.
- A `get_usage` protocol command in `crates/intron-server/src/serve.rs` returning
  `UsageSummary` JSON, so a client does not need filesystem access to the state
  dir.

The TUI's `/usage` command can render the summary with `note()` or a pane first;
a popup is a later polish item. A sparkline needs a width-safe glyph set:
`▁▂▃▄▅▆▇█` is usually one cell but not guaranteed in every terminal font.
Provide an ASCII fallback (`.:-=+*#`) and take a screenshot with the
`agentic-tui-capture-nix` skill before claiming it works. Never read the ledger
on the draw path; refresh the in-memory summary on the existing 400 ms slot
timer or on command.

## Part B: retry and pacing

### B.1 What OpenCode does

OpenCode separates the HTTP facts from the retry policy:

- `packages/ai/src/route/executor.ts` parses `retry-after-ms`, numeric
  `retry-after` and HTTP-date `retry-after`, then parses
  `x-ratelimit-{limit,remaining,reset}-<bucket>` and
  `anthropic-ratelimit-<bucket>-<limit|remaining|reset>`. `httpFailure` attaches
  the result to an `AIError`.
- `packages/ai/src/provider-error.ts` classifies 429 as a throttle unless the
  body carries a quota code (`insufficient_quota`, `gousagelimiterror`,
  `budgetlimiterror`, ...), and reads `x-should-retry`.
- `packages/core/src/model-retry.ts` retries buffered calls from scratch:
  exponential from 2 s capped at 10 s per gap, 10 retries, jitter, and a server
  `retry-after` raises the gap, capped at 15 minutes. It has a separate budget
  for unreachable hosts and a three-retry limit for timeouts. Failed attempts
  do not contribute output.
- `packages/core/src/session/runner/retry.ts` publishes `RetryScheduled` with
  `attempt` and `at`, then sleeps; the assistant message schema stores
  `retry {attempt, at, error}` (`packages/schema/src/session-message.ts`).
- `packages/tui/src/routes/session/index.tsx` (`AssistantRetry`) renders
  "Retrying in Ns · attempt N · error"; `packages/session-ui/src/timeline/turn-phase-machine.ts`
  makes `retrying` a non-live phase that hides Copy.

The relevant difference: OpenCode retries a buffered call and discards the
failed attempt's output. intron streams straight to the UI, so it cannot discard
silently without a reset event. OpenCode also gets advertised budgets from its
server (`packages/server/src/handlers/usage.ts`,
`packages/schema/src/usage-limits.ts`); intron has to infer.

No provider-level concurrency semaphore was found in the OpenCode paths
inspected; its concurrency unit is the subagent job. intron needs a governor
because a single process can have a parent turn, plugin generation, and several
children.

### B.2 Parsing `Retry-After` and rate-limit headers

Put this in `crates/intron-provider/src/retry.rs`. Input is a `reqwest::HeaderMap`;
output is:

```rust
pub struct RetryHint {
    pub after: Option<Duration>,
    pub should_retry: Option<bool>,
    pub limits: Vec<LimitBucket>,
}

pub struct LimitBucket {
    pub metric: String,      // "requests", "tokens", "input-tokens", ...
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    pub reset: Option<Duration>,
}
```

Parse order and rules:

| Header | Parse |
|---|---|
| `retry-after-ms` | decimal milliseconds, clamp to `[0, 15 min]` |
| `retry-after` | decimal seconds if numeric; otherwise RFC 2822/3339 HTTP-date, `max(0, date - now)` |
| `x-ratelimit-limit-<bucket>` | `u64` |
| `x-ratelimit-remaining-<bucket>` | `u64` |
| `x-ratelimit-reset-<bucket>` | `1s`/`6m0s` duration; a number above 1e12 is epoch ms, above 1e9 epoch s, otherwise seconds |
| `anthropic-ratelimit-<bucket>-reset` | RFC 3339 timestamp |
| `x-should-retry` | `true`/`false` |

The duration parser is small: repeatedly take digits, then `ms`, `s`, `m`, or
`h`, and sum. Do not add a crate for it.

Keep two values: the raw hint (for the ledger and the UI) and the clamped wait.
A provider can ask for six hours; we must not sleep six hours inside a turn.

`x-ratelimit-remaining-* == 0` on a successful response is a proactive signal.
It does not change the request that just finished, but the governor can lower
its effective concurrency before the next one. Treat it as a soft refusal.

### B.3 Where the retry loop lives

Recommendation: classification and parsing in the provider; the retry loop in
the provider for the first slice, then in the agent once mid-stream recovery
exists.

First slice, inside `OpenCodeProvider::stream`, before any frame is emitted:

```
for attempt in 1..=MAX_ATTEMPTS {
    let _permit = governor.acquire(key).await;   // released before sleeping
    let started = Instant::now();
    let response = send().await?;
    if response.status().is_success() {
        stream_and_record(response, attempt, started).await?;
        return Ok(message);
    }
    let hint = RetryHint::from(response.headers());
    ledger.record(failure(...));
    if !retryable(status, body) || attempt == MAX_ATTEMPTS {
        break;
    }
    let delay = choose_delay(attempt, hint.after);
    if delay > MAX_WAIT {
        break;                                    // fail with the reset time
    }
    tx.send(ProviderEvent::Retry { attempt, after_ms: delay.as_millis() });
    if sleep_interruptible(delay, abort).await == Aborted {
        return Ok(aborted_message(model));
    }
}
```

Why the provider for this slice:

- Nothing has been emitted, so there is no message id and no partial text to
  reconcile.
- `ProviderEvent::Retry` already exists and the agent already forwards it; only
  the UI needs a match arm.
- There is no signature change: exhausted retries still return the synthetic
  error message, and the agent's `StopReason::Error` path is unchanged.

Why the agent later:

- After the first `Delta`, only the agent knows the partial message and whether
  a retry can replace it.
- The agent owns abort, attempt accounting per turn, and the visible status.
- `stream` becomes `stream_once`; the provider returns a typed
  `ProviderError { class, hint }` instead of folding failures into a message.
  The agent loops, sends `Retry`, and either restarts a fresh message or emits a
  reset event.

Do not put the loop in the worker: the worker never sees the stream, and a
worker-level retry would have to re-enter the agent loop with a new turn, which
changes `max_turns` accounting and the transcript.

Retryable classes:

| Failure | Retry | Notes |
|---|---|---|
| 429 throttle | yes | honour `Retry-After`; no jitter below the hint |
| 429 quota code | no | `insufficient_quota`, `gousagelimiterror`, `budgetlimiterror` |
| 402 | no | billing |
| 500, 502, 503, 504, 529 | yes | same backoff |
| 408 | yes | request timeout before a response |
| connect/DNS failure | yes | no request was sent |
| timeout after send | no in v1 | the provider may have run and billed it |
| 401, 403, 400, 404, 422 | no | configuration errors |
| SSE error frame mid-stream | no in v1 | partial text exists |

### B.4 Partial text, abort, attempts

**Partial text.** `stream` checks `request.abort` between chunks and returns the
partial `Message` with `StopReason::Aborted`. A transport error mid-stream
currently propagates as `Err`, which the agent turns into `RunEndReason::Error`
without persisting the partial text. That is a separate bug worth fixing before
retry: on a mid-stream error, return the accumulated `StreamState::finish()`
with `StopReason::Error` instead of `Err`, so the transcript keeps what arrived.
The plan's retry does not change this behaviour; it only retries before the
first byte.

**Abort.** `abort` is an `Arc<AtomicBool>`, not a future. Sleep in 250 ms slices
and check it. On abort during backoff, return an aborted message so the agent
reports `RunEndReason::Aborted`, not `Error`. Release the governor permit before
sleeping; a retry wait must not hold a concurrency slot.

**Attempts.** Five attempts per request, base 1 s, factor 2, 30 s cap, full
jitter when there is no hint. A hint is a floor: add 0-20% jitter, never
subtract. Total budget 120 s across attempts; if a hint exceeds the budget, do
not sleep, fail with "rate limited until 14:32" and record the refusal. Make the
budget a setting (`retryBudgetMs`) because a laptop user may prefer to wait ten
minutes and a CI user may prefer to fail fast.

**Idempotency.** A chat completion has no external side effect, and intron
executes tools only after `run_turn` returns a complete `Message`
(`Agent::execute_tool_calls` runs after `run_turn`), so a retry cannot re-run a
tool. It can double-bill input tokens for the failed attempt. That is why every
attempt is a ledger line and why a mid-stream retry is not automatic.

### B.5 Making a retry visible

`ProviderEvent::Retry` exists but `Agent::forward_update` maps it to
`MessageUpdate::Unknown { value: {"retry": attempt, "afterMs": after} }`
(`crates/intron-agent/src/lib.rs`), and `on_update` ignores `Unknown`
(`crates/intron-ui/src/lib.rs`). So today a retry would be silent.

First slice:

- In `on_update`, match `MessageUpdate::Unknown` and read the `retry` key;
  ignore every other unknown payload.
- Add `retry: Option<RetryState { attempt: u32, until: Instant }>` to `App`.
  Draw "retrying in 12s (attempt 2)" in the second status row, in the warning
  colour, and use it as the activity text so the spinner does not claim
  "thinking".
- Clear it on `Delta`, `MessageEnd`, `StopReason`, `Error`, and `RunEnd`. The
  countdown is `until.saturating_duration_since(Instant::now())`, recomputed on
  each draw; do not spawn a timer per retry.
- Do not send `MessageStart` for a retry. The UI must not create an empty
  assistant block.

Second slice: add `MessageUpdate::Retry { attempt, after_ms, reason }` and
`RunEndReason::RateLimited`, bump `PROTOCOL_VERSION` to 2, and render the retry
as a transcript row if the run ultimately fails. Until then, `Unknown` keeps
external clients working.

### B.6 The concurrency governor

One governor per `Worker`, constructed before the provider and passed to
`OpenCodeProvider` (and to `generate_text`, which goes through the same
provider). It survives `/model` and `/provider`; `install_selection` rebuilds the
provider, so pass the same `Arc<Governor>` in `build_provider`.

Shape:

```rust
pub struct Governor {
    global: Semaphore,
    // The provider is part of the map key: the same bytes used for two
    // providers are two quotas, and a KeyId collision must not merge them.
    keys: Mutex<HashMap<(String, KeyId), Arc<KeyGate>>>,
}

struct KeyGate {
    permits: Semaphore,                 // max configured concurrency
    blockers: Mutex<Vec<OwnedSemaphorePermit>>,
    limit: AtomicUsize,                 // effective limit
    last_refusal: AtomicU64,            // millis since process start
}
```

- Acquire global first, then key. Fixed order avoids deadlock. `Semaphore` is
  FIFO, so waiters are served in arrival order; the parent does not starve a
  child or vice versa.
- On 429, halve the effective limit (minimum 1). `Semaphore` has no "shrink",
  so acquire `old - new` permits from the same semaphore and hold them in
  `blockers`. Do this in a spawned task so the response path does not wait for
  in-flight requests; the limit takes effect as those requests finish. There is
  a brief overshoot; document it rather than pretending it is exact.
- On each successful request, if `now - last_refusal > 60s`, drop one blocker
  permit. Stop at the configured maximum. Recovery needs traffic, which is fine:
  no traffic means no pressure.
- A permit guard lives for the HTTP request and the body read, and is dropped
  before a backoff sleep.
- `acquire` is cancellation-safe: `Semaphore::acquire` is; dropping the future
  loses no permit.
- Defaults: global 8, per key 4. Four is enough for a parent, a plugin
  generation, and two children, while staying low enough that a 429 shrink has
  somewhere to go. Settings: `maxConcurrentGlobal`, `maxConcurrentPerKey`.

Per key, not per model: a key can have model-specific limits, but governing the
sum is conservative and always correct. If a model-level 429 recurs while other
models are idle, a later refinement can add a second gate; do not start there.

Observability: the governor reports `{limit, active, blocked, last_refusal_ms}`
in `state_json`, and each ledger record carries `inflight`. The governor's
effective limit is a prior for inference, not evidence; never call it a provider
limit.

## Part C: subagents

### C.1 Definition and invariants

A subagent is:

- a child `Session` with its own messages, tool results, and `run_end`;
- a fresh context, not a fork of the parent transcript;
- its own `Agent` loop and its own `ToolContext` (same cwd, same project focus);
- its own `ToolRegistry` view: `Init`, `Plugin`, its own `Session`/`Turn`,
  minus `task`, filtered by the permission policy;
- linked to the parent by `parentId` in the session header and index;
- a consumer of the same provider, governor, and Scheme host.

Invariants:

- The parent sees only the `task` tool call and its result. Child prose and
  reasoning never enter the parent transcript.
- A child may spawn another child up to `maxDepth` (default 1). Enforce by
  removing `task` from the registry at the leaf, not by a prompt the model can
  argue with.
- A child gets the same tool access as the parent by default. A permission
  policy can deny individual tools; a denial is enforced before execution, not
  by prompt.
- The child is a real session file. It can be opened, inspected, forked, and
  resumed with existing tools after the fact.
- Parent abort reaches children. Parent crash kills them, because they are
  tasks in the same process; recovery marks them interrupted.

#### What OpenCode does

OpenCode is the reference for the shape, not for the implementation:

- `packages/core/src/tool/plugin/subagent.ts` is the tool. Input is `agent`,
  `description`, `prompt`, optional `model`, optional `sessionID` to continue an
  existing child. It checks the depth limit, asserts permission, creates a
  child session with `parentID`, and returns immediately with
  `{sessionID, status: "running", output}`. A background result is injected
  when the child goes idle; the parent is told not to poll.
- `packages/core/src/session/subagent-job.ts` runs the child as a job with a
  recovery record and `background: true`. Only an explicit caller cancel
  releases the child's claim; a server shutdown leaves it resumable.
- `packages/core/src/session/subagent-depth.ts` defaults
  `experimental.subagent_depth` to 1 and walks the parent chain.
- `packages/tui/src/mini/stream-v2.subagent.ts` builds the tracker. It discovers
  children from four sources: the `sessionID` in the subagent tool's metadata,
  `session.list({parentID})`, the process-local active-session map, and live
  events from unknown sessions whose `parentID` matches. It keeps a per-child
  status (`running`, `completed`, `cancelled`, `error`), a frame ring capped at
  80, per-child tool state, and per-child permission/form blockers. Detail is
  rebuilt from `message.list` on selection and reconnects.
- `packages/tui/src/routes/session/composer/subagents-tab.tsx` is the list the
  user sees. Entries come from `data.session.list()` + `sessionFamily`, status
  from `data.session.status(id)`, and job state from `data.job.list(root)`.
  `ctrl+a` toggles the active/inactive filter, `ctrl+d` interrupts the selected
  child, `enter` navigates to it.
- `packages/tui/src/mini/footer.subagent.tsx` is the detail view: one tab per
  child, `tab` cycles, `esc` goes back, the header shows status and an
  interrupt hint.
- `packages/tui/src/config/keybind.ts` defines `session.child.first` (down) and
  `composer.subagent.interrupt` (ctrl+d).

intron has no session list UI, no job service, and no separate shell/terminal
tabs, so copying the tab structure would import infrastructure we do not have.
The useful parts are: a child is a session; the parent tool returns an id; the
overview is derived from records plus live events; and a per-child interrupt is
a session-level operation. promptui's `AgentOverview` already provides the
tree-and-detail presentation; C.7 maps the records onto it.

### C.2 Data model and crate boundaries

New `crates/intron-core/src/subagent.rs`:

```rust
pub struct SubagentSpec {
    pub description: String,
    pub prompt: String,
    pub agent: Option<String>,       // reserved; no agent registry in v1
    pub model: Option<String>,
    pub permissions: PermissionPolicy,
}

// In intron-core::permission. The parent's policy is the ceiling; a child
// policy may only subtract.
pub struct PermissionPolicy {
    pub default: Access,
    pub tools: BTreeMap<String, Access>,  // "bash", "write", "eval", ...
}

pub enum Access { Allow, Deny }

pub enum SubagentStatus {
    Queued,
    Running,
    WaitingOnTool { name: String },
    Completed,
    Failed { message: String },
    Cancelled,
    Interrupted,
}

pub struct SubagentRecord {
    pub id: String,
    pub parent_id: String,
    pub description: String,
    pub status: SubagentStatus,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub usage: Usage,
    pub turns: u32,
    pub error: Option<String>,
    pub session_file: PathBuf,
}

pub struct SubagentOutcome {
    pub status: SubagentStatus,
    pub text: String,
    pub usage: Usage,
    pub turns: u32,
    pub session_id: String,
}

#[async_trait]
pub trait SubagentHost: Send + Sync {
    fn spawn(&self, spec: SubagentSpec, parent: &ToolContext) -> Result<String>;
    async fn wait(&self, id: &str, timeout: Duration) -> Result<SubagentOutcome>;
    fn cancel(&self, id: &str);
    fn list(&self, parent_id: &str) -> Vec<SubagentRecord>;
}
```

`ToolContext` gains `subagents: Option<Arc<dyn SubagentHost>>` and
`permissions: PermissionPolicy`. The host is a trait in core, not a dependency
on the server.

Crate split:

| Crate | Owns |
|---|---|
| `intron-core` | ids, spec, status, record, outcome, `PermissionPolicy`, `SubagentHost`, session header fields |
| `intron-server` | `SubagentManager`, child session lifecycle, provider/model choice, abort tree, recovery |
| `intron-agent` | unchanged loop; a child is another `Agent`; add the permission check in `execute_tool_calls` |
| `intron-tools` | `TaskTool`; no new tools required, because the child inherits the parent's |
| `intron-ui` | `AgentOverview` wiring, `/subagents`, status segment, cancel key |
| `intron-scheme` | `agent_event` mapping, scope-aware registrations, `subagent/list` and `subagent/cancel` bridges |

Circular construction: `Worker::new` builds tools before `Inner`, but the
manager needs the worker to read the live provider and model. Use an
`OnceLock<Arc<dyn SubagentHost>>` in `Inner`, build the manager after the worker,
then register `TaskTool` late. `ToolRegistry::register` is live and bumps the
generation, so late registration is already supported.

### C.3 Spawn, wait, cancel

`SubagentManager::spawn`:

1. Check `maxSubagents` (default 2) and the per-parent cap; queue if full.
1. Create the child session with `SessionIndex::create`, then write the header
   with `parentId`, `agent`, and `description`. `Session::create` writes
   `SessionHeader::new` immediately, so add `Session::create_child` (or a
   header parameter) instead of mutating the header after the first line is on
   disk. Set the index title to the description; `SessionIndex::create` always
   writes "new session". Adding optional fields to `SessionHeader` is backward
   compatible for readers.
1. Append a `subagent` entry to the parent session with
   `detail: {id, description, status: "queued", model}`. `Session::context_messages`
   filters `kind == "message"`, and `RecapFacts::from_path` skips entries with no
   message, so this is invisible to the model and to recaps.
1. Give the child a scoped view over the live registry
   (`ToolRegistry::for_scope(Agent(child))`), not the parent's view. The view
   exposes `Init`, every `Plugin`, the child's own `Agent`, and its current
   `Turn`, and hides `task` at `maxDepth`. It is live, so a plugin tool
   registered after the child starts is visible; a parent `Agent`-scoped tool
   is not. The permission policy is intersected with the parent's and carried
   in the child's `ToolContext`; remove denied tools from the view as well.
1. Build the child prompt: the parent's `PromptSections` plus a `subagent`
   section at order 5, and the child's own session id. Keep the project root and
   cwd. Give the child a fixed cwd (`ctx.current_dir()` at spawn), not the
   parent's `cwd_override`: a focus change must not move a running child
   mid-task. Use a `ChildHooks` that delegates `before_tool_call`,
   `after_tool_call`, and `finish_turn` to `SchemeHooks`, but returns no
   steering or follow-up. `WorkerHooks` owns the parent's queues; a plugin that
   wants to steer a child should address the child session, not every run.
1. Append the task prompt as the child's first user message, then spawn a task
   that runs `Agent::run`. Do not call `Worker::prompt` for a child: it sets the
   parent's `busy` flag and queues steering into the parent. Build the `Agent`
   directly, as `Worker::run` does. Capture the child's event receiver for
   status and usage; do not forward raw child events to the parent transcript.
1. On completion: append the child `run_end`, update the record, append the
   parent `subagent` entry with `status`, `turns`, `usage`, and `sessionId`,
   touch the index, release the child slot, and emit a flat
   `AgentEvent::Subagent` update.

`TaskTool` arguments:

```json
{
  "description": "Explore the parser",
  "prompt": "Find where SSE frames are split...",
  "model": "opencode-go/glm-5.3",
  "permissions": {"deny": ["eval"]},
  "run_in_background": false,
  "timeout_ms": 110000
}
```

Only `description` and `prompt` are required. `model` only changes the child's
`Agent.model`; the provider and key stay the parent's, so the ledger and governor
still see one identity. `permissions` can only subtract from the parent's
policy, and the manager intersects it again; the model cannot grant a tool the
parent does not have. intron has no agent registry, so `SubagentSpec.agent` is
reserved and unused in v1; do not put an `agent` field in the schema until there
is something to resolve it against. `run_in_background` is accepted in the
schema but returns `unsupported` in v1; do not add a flag that silently does
nothing. `task` returns:

```
subagent intr_... completed · 4 turns · 12.3k in / 2.1k out
<final text, capped at 8 KiB>
```

and a structured `ToolResult.details` with `sessionId`, `status`, `turns`, and
`usage`. Map `RunOutcome.reason` to status: `Done` and `Terminated` are
`Completed`; `Limit`, `Error`, and `Hook` are `Failed` (return the partial text
anyway); `Aborted` is `Cancelled`. On failure, return `ToolResult::error` with
the child's last error.

Wait: poll the child record, or await a `oneshot` stored in the manager. Use a
`oneshot` per child; `wait` selects on it, the timeout, and the parent abort
flag (250 ms slices). On parent abort, cancel the child and return an error
result promptly; the agent is already aborting and will not issue another turn.

The synchronous path has a hard ceiling: `Agent::execute_tool_calls` wraps every
tool in `tokio::time::timeout(settings.tool_timeout_ms, ...)`, 120 s by default.
A `task` call cannot outlive that, and when the outer timeout fires the tool
future is dropped while the child task keeps running. Set the default child
timeout to `tool_timeout_ms - 10 s`, cancel the child explicitly on that inner
timeout, and return a clear "subagent timed out; it may still be running" error.
Longer delegations need background children (milestone 5) or a per-tool timeout
override; do not promise a 10-minute synchronous child under a 2-minute tool
budget.

Cancel: set the child's abort flag, do not kill the task. The provider stops at
the next frame boundary and tools see `ctx.abort`. Append `run_end` with
`cancelled` when the child returns. A hard abort after a grace period is a
later concern.

### C.4 State machine, persistence, recovery

```
Queued -> Running -> WaitingOnTool -> Running -> Completed
  |         |             |             |
  |         +-------------+-------------+--> Cancelled
  |         +---------------------------> Failed
  +-------------------------------------> Cancelled (before start)
                (process restart) -------> Interrupted
```

`WaitingOnTool` is derived from `ToolExecutionStart`/`ToolExecutionEnd` and is
not persisted. Everything else is in memory plus the session file.

Persisted:

- Child `SessionHeader`: `parentId`, `agent`, `description`.
- Child messages and `run_end`, exactly like a normal session.
- Parent `subagent` entry at spawn and completion, with `detail`.
- `SessionIndex` gains `parentId` and `agent` (both `Option`, `serde(default)`)
  so listing children does not open every file.

Recovery: when a parent session is opened, list index entries with
`parentId == current`. For each child whose path does not end in a terminal
`run_end`:

1. If the last assistant message has tool calls without matching tool results,
   append a `ToolResult` message with `is_error: true` and "interrupted by a
   process restart" for each call. Otherwise the next request has an assistant
   `tool_calls` message with no `tool` reply, which providers reject.
1. Append `run_end` with reason `interrupted`.
1. Mark the record `Interrupted`.

Do not auto-resume. Do not scan the whole index at boot; recovery is per parent
open, which keeps startup cheap.

Parent abort: `Worker::abort` sets the parent flag and calls
`manager.cancel_children(parent)`. Each child flag is set; children finish with
`StopReason::Aborted`, `RunEndReason::Aborted`, and status `Cancelled` (or
`Interrupted`; pick one and use it consistently: `Cancelled` for an explicit
abort, `Interrupted` for a crash). Record the distinction because it matters
when the user asks what happened.

### C.5 Rate limits, concurrency, backpressure

- Children share the governor. Every provider request from every child acquires
  a permit, so two children cannot exceed the key's limit together.
- `maxSubagents` (2) is a separate slot: a child holds it for its whole
  lifetime, including tool execution. This stops a child that runs fifty shell
  commands from occupying the slot budget forever? It does occupy it; that is
  the intent. Raise it deliberately.
- Queueing: the third spawn waits in the manager's FIFO. The `task` tool waits;
  the parent turn blocks. That is acceptable for a synchronous first slice and
  is why background children are a later milestone.
- A child 429 goes through the same retry path. If it exhausts, the child fails
  with a rate-limit message, the parent's `task` result is an error, and the
  governor has already shrunk. Do not auto-respawn: a retry storm from children
  is exactly what the governor exists to prevent.
- A child's tokens count against the parent's ledger under `parent` in the
  record. Per-key aggregation sees them; per-session aggregation can attribute
  them.

### C.6 Tools, permissions, budget

The first implementation gives a child the parent's tools, not a read-only
subset. The child registry is the scoped view from C.8 minus `task`; it includes
`read`, `write`, `edit`, `bash`, the skill tools, the project/session tools, and
`eval` if the parent has it. This is a deliberate trust decision: `bash` and
`eval` can do anything the user can, and a child prompt can be influenced by
file contents. The permission policy is the control, not a smaller tool set.

Permission model:

```rust
// intron-core::permission
pub enum Access { Allow, Deny }

pub struct PermissionPolicy {
    pub default: Access,
    pub tools: BTreeMap<String, Access>,
}

impl PermissionPolicy {
    pub fn allows(&self, tool: &str) -> bool { ... }
    pub fn intersect(&self, child: &PermissionPolicy) -> PermissionPolicy { ... }
}
```

- The parent's policy is the ceiling. A child policy may only turn `Allow` into
  `Deny`; `intersect` never widens. `TaskTool` accepts a `deny` list from the
  model, but the manager intersects it with the parent's, so the model cannot
  grant itself a tool the parent lacks.
- `ToolContext` carries the policy. `Agent::execute_tool_calls` checks
  `ctx.permissions.allows(name)` after emitting `ToolExecutionStart` and before
  `hooks.before_tool_call`. A denied call returns `ToolResult::error("permission denied: <tool>; ask the parent to run it")`; the UI shows the attempt and the
  denial, which is better than a tool that vanishes.
- Remove denied tools from the child registry as well. Two layers: the schema
  does not advertise what cannot run, and a stale or Scheme-registered tool
  still hits the runtime check.
- There is no `Ask`/approval UI in v1; the enum deliberately has only `Allow`
  and `Deny`. `Ask` would be the right default for `bash`, `write`, `edit`, and
  `eval`, but without a prompt it would either block forever or silently allow.
  Treat it as a follow-up; a deny-list is the v1 surface.
- Defaults: allow everything the parent allows. A user who wants a safer child
  sets `subagent.deny = ["bash", "eval"]` in settings, or passes a `deny` list
  in the `task` call.

This is not a sandbox. `ToolContext::resolve` returns an absolute path unchanged
and `bash` has the user's whole environment. Full access is exactly what the
maintainer asked for; the plan should not pretend the child is confined.

Budget:

- `max_turns` for a child: `min(20, settings.max_turns)`. A child that needs
  more is a sign the task was too broad.
- `max_tokens`: same as the parent.
- `tool_timeout_ms`: same as the parent.
- overall `timeout_ms`: `tool_timeout_ms - 10 s` by default (110 s at the
  defaults). The schema accepts a smaller value, not a larger one, until the
  agent can override the per-tool timeout. On timeout, cancel and return an
  error result; the child becomes `Cancelled`.
- output cap: 8 KiB in the tool result, truncate with a marker. The full text
  remains in the child session. The parent context should grow by a summary, not
  by a report.
- child prompt: "You are a subagent. Work only on the task. Do not ask
  questions. Return a concise answer and the file paths that matter." Keep the
  parent's project context; do not include the parent's conversation.

### C.7 TUI overview

promptui already ships `widgets::agent_overview::AgentOverview` (pinned 0.4.0),
with:

- a tree with `AgentEntry { label, status, duration, input_tokens, output_tokens, activity, checked, depth }`;
- `AgentStatus::{Active, Done, Error, Cancelled}`;
- per-agent `MessageList` and `ScrollBox` (`push_agent_message`);
- three modes (`Collapsed`, `Summary`, `Full`) cycled by `Ctrl+A`;
- `Focusable::handle_input` for Up/Down/Enter/Space/Esc/PageUp/PageDown.

Do not build tabs from scratch. Map:

| intron | promptui |
|---|---|
| parent | `AgentEntry` depth 0 |
| child | `AgentEntry` depth 1, label = description, activity = current tool |
| `Queued` | `Active`, activity "queued" |
| `Running` / `WaitingOnTool` | `Active` |
| `Completed` | `Done` |
| `Failed` | `Error` |
| `Cancelled` / `Interrupted` | `Cancelled` |

Per-child events: feed `AgentEvent::MessageStart/Update/End` for the selected
child into `push_agent_message`; do not rebuild the whole list per delta. Cap
retained frames per child (e.g. 80 messages) like OpenCode's tracker does.

Keys:

- `Ctrl+A`: already cycle mode in the widget; the app must intercept it before
  `Input::from` and call `cycle_mode`.
- `Ctrl+D`: interrupt the selected child. Intercept the crossterm key before
  `Input::from` (which maps an unhandled control chord such as `Ctrl+D` to
  `Input::Unknown`), exactly as the app already does for `Ctrl+L` and `Ctrl+Y`.
  Call `manager.cancel(id)` only when
  `mode == Full` and the overview is focused.
- `Space`: toggle the checked flag (already in the widget).
- `f`: toggle a UI-side `show_inactive` filter. Rebuild the entries instead of
  teaching the widget a filter. Do not overload `Ctrl+A`; it is taken.
- `Esc`: `Full -> Summary`; a second `Esc` returns to the composer.

Status segment: `2 subagents · 1 running` in the second status row, with
`SchemeStatus` as the precedent. Clicking is not required.

A `/subagents` command that prints a table is the fallback if the widget
integration slips; both read the same `SubagentRecord` list.

### C.8 Scheme and plugins

Add one flat event:

```rust
AgentEvent::Subagent {
    id: String,
    parent_id: String,
    status: String,
    description: String,
    usage: Usage,
    error: Option<String>,
}
```

`intron_core::plugin::agent_event` maps it to `"subagent"`. A plugin can audit
spawns or draw a status segment without touching the manager. The event is flat
(no recursive `Box<AgentEvent>`) to keep serde and clients simple.

Bridges:

- `(subagent/list)` returns the records for the current session.
- `(subagent/cancel id)` cancels a child.
- Do not add `(subagent/spawn ...)` in v1. The model tool carries the permission
  policy and the budget; a Scheme spawn would need the same arguments and could
  bypass the permission decision.

#### Registration scopes

All plugins share the process-wide `HostState`, and today only some registries
record an owner at all. Commands, keys, status segments, panes, events, and
slots store `plugin: String`; hooks, tools, prompt sections, and providers store
nothing. `reload_plugins` retains entries whose plugin is `"init"` and clears
the rest, but it does not clear tools or hooks, so a plugin-owned tool survives
a reload. The scope hierarchy fixes the lifetime model and the gaps.

Define in `intron-core::plugin` (the extension contract already lives there):

```rust
pub enum ScopeId {
    Init,
    Plugin(String),
    Session(String),
    Turn { session: String, turn: u32 },
}

pub struct RegistrationOwner {
    pub scope: ScopeId,
    /// Provenance, for `/plugins` and for reload. `None` for init/session/turn
    /// registrations made by the user's own Scheme.
    pub plugin: Option<String>,
}
```

Every registration carries a `RegistrationOwner`:

| Registry | Today | Change |
|---|---|---|
| commands, keys, status, panes, events, slots | `plugin: String` | replace with `owner` |
| hooks | bare `Procedure` | `HookEntry { owner, procedure }` |
| tools | no owner (`ToolRegistry`) | `register_scoped(tool, owner)`, `for_scope`, `remove_scope` |
| prompt sections | no owner | add `owner` |
| providers | no owner | add `owner` |
| spinner, model, settings | single slots | not scoped; document as exceptions |

`ToolRegistry` stores `{ tool, owner }` per entry. `for_scope(scope)` returns a
cheap clone that shares the `Arc` inner data and adds a scope filter; `offered()`
filters by owner visibility. That is what makes a child view live without
copying the registry, and it is also how an `Agent`-scoped REPL tool stays out
of a child.

Scope entry and clearing:

| Scope | Entered | Cleared | Examples |
|---|---|---|---|
| `Init` | boot, `init.scm`, prelude | never (process lifetime) | the user's `define-tool` in init.scm |
| `Plugin(id)` | plugin file load and setup | `,plugins-reload`, plugin teardown | a plugin's tool, command, status segment |
| `Agent(id)` | `,expr` / `(host/...)`, agent-scoped plugin work | agent end; `,scope clear agent` | a REPL experiment, a child-specific tool |
| `Turn { agent, turn }` | one agent turn, including hooks and the `eval` tool | turn end (`TurnEnd`) | a hook that registers a temporary tool |

The worker calls `kernel.clear_turn(agent, turn)` on `TurnEnd`; the subagent
manager calls `kernel.clear_agent(child_id)` when a child ends. The kernel
already serializes `eval` with `plugin_scope`; rename that guard to a scope
guard and hold both `current_plugin` and `current_scope` across the call.
`call_as(plugin, procedure, args)` becomes `call_as(owner, procedure, args)`.
`run_comma` enters `Agent(self.host.session_id())`; plugin loading enters
`Plugin(id)`; `initialize_with_init` enters `Init`. `load_plugins` currently
calls `self.eval` directly, so a top-level `register-tool!` would be Init-owned;
enter `Plugin(id)` around each file's forms (the file stem until
`register-plugin!` declares the id, and the declared id for setup). The worker
enters `Turn` around each agent turn; the event loop enters the scope named by
the event payload, not the scope that happened to be current on another task.

`EvalTool::execute` ignores its `ToolContext` today. With `Turn` scope it must
use it: add `turn: u32` to `ToolContext` (the `Agent` updates it before each
tool batch) and call the kernel inside
`Turn { agent: ctx.agent_id.clone(), turn: ctx.turn }`. A model's `eval`
call is Turn-scoped; a `,expr` line is Agent-scoped. Do not let the model's
eval register an Init tool.

Clearing is by scope prefix:

- `clear_scope(Plugin(id))` removes every entry whose scope is `Plugin(id)`, plus
  every entry whose `owner.plugin == Some(id)` regardless of scope. The second
  clause cleans up a plugin that registered during an agent and is then
  reloaded.
- `clear_agent(id)` removes `Agent(id)` and every `Turn { agent: id, .. }`.
- `clear_turn(agent, turn)` removes only that turn's entries.

The subagent link: a child is an `Agent`-scoped child. Its plugin/Scheme
registrations use `Agent(child_id)` and its turns use `Turn { child_id, .. }`.
When the child ends, `clear_agent(child_id)` removes everything it registered.
The child's `ToolRegistry` is a scoped view over the live registry, filtered to
the scopes visible to it: `Init`, every `Plugin`, `Agent(child)`, and the
current `Turn`. A plugin can add a tool for a specific child by evaluating under
the child's scope, and another agent's registrations never leak in. A parent's
`Agent`-scoped REPL tool is not visible to a child; a `Plugin` tool is.

Persistence changes with the scope. Today `run_comma` appends a changed form to
`init.scm` when `autoPersist` is on. An `Agent`-scoped registration must not be
silently promoted to `Init` on the next boot, or the scope is a lie. Make
persistence explicit: `,expr` does not auto-append; a new `,persist` command
re-evaluates the form in `Init` scope and writes it. The `eval` tool is
`Turn`-scoped and does not persist unless it passes `persist: true`. Call this
out in the changelog; it is a user-visible change.

Ephemeral tokens (capabilities that survive exactly one call) are a later
layer. The scope model is the foundation: a token would be a `Turn`-scope entry
with a nonce, not a new registry.

Tests:

- Register one command, hook, and tool in each scope, clear the parent scope,
  and assert only the descendants disappear.
- A plugin tool and hook disappear on `,plugins-reload`; today neither does.
- A `,expr` tool survives `,plugins-reload` until the agent ends, and is not
  written to init.scm.
- A child's `Agent`-scoped tool is visible to that child and absent from the
  parent and from a sibling child; it disappears when the child ends.
- A `Turn`-scoped tool disappears after the turn.

### C.9 Migration and back-compatibility

- Zero children is the current code path. `Worker::prompt`, `Agent::run`,
  `Session`, and the transcript do not change.
- `SessionHeader` and `SessionInfo` gain optional fields; old files load because
  the fields have defaults. New files are readable by old binaries because the
  extra JSON keys are ignored by serde (`SessionHeader` does not deny
  unknown fields).
- `Entry` already tolerates new `kind` values and keeps `detail` as `Value`, so
  `subagent` entries do not need a schema version bump.
- `AgentEvent::Subagent` breaks a strict serde client that does not know the
  tag. Bump `PROTOCOL_VERSION` to 2. The in-tree TUI and CLI are updated
  together; the `ping` response already carries the version, so external clients
  can refuse to attach.
- The `task` tool is registered only when a `SubagentHost` is installed. A
  worker built without one (a future embedding, or a test) behaves exactly as
  today.
- Keep `task` out of `register_defaults`' unconditional set; register it after
  the manager exists, owned by `Session(parent)`. A child's scoped view then
  cannot see it by construction, which is what enforces depth 1.
  `ToolRegistry::generation` makes late registration visible to the next turn.
- Scope migration: init.scm and prelude registrations become `Init` and behave
  as today. Plugin tools and hooks now disappear on `,plugins-reload`; before,
  they leaked. `,expr` registrations become `Session`-scoped and stop being
  auto-appended to init.scm; a user who relied on `autoPersist` must use the new
  explicit persist command. That is the one user-visible break; document it in
  the README and the changelog.

## Part D: phased implementation

Each milestone is independently shippable and testable. Stop after any of them.

### Milestone 1: retry with `Retry-After` and a visible status

Goal: a 429 no longer ends the run immediately, and the user sees why the turn
is waiting.

Touched:

- `crates/intron-provider/src/http_log.rs` (new): the JSONL error record and
  redaction, wired into every HTTP failure path. This is the instrument the
  rest of the plan is written against and should ship with the first slice.
- `crates/intron-provider/src/retry.rs` (new): header parsing, classification.
- `crates/intron-provider/src/opencode.rs`: attempt loop before the first frame;
  record status; emit `ProviderEvent::Retry`; keep the synthetic error on
  exhaustion.
- `crates/intron-ui/src/lib.rs`: interpret the `Unknown` retry payload; status
  row and activity text; clear on completion; a dormant state for a long quota
  reset.
- `crates/intron-core/src/provider.rs`: no change (Retry already exists).
- `crates/intron-core/src/settings.rs`: `retryBudgetMs`, `retryMaxAttempts`.

Tests:

- A local TCP server returns 429 with `Retry-After: 0`, then 200; assert two
  requests, one `Retry` event, and the final message.
- HTTP-date `Retry-After`; malformed header falls back to backoff.
- 401 is not retried; a permanent quota error is not retried; 503 is retried.
- A 429 whose reset is hours away parks the agent as dormant and reports the
  reset time rather than sleeping inside the request loop.
- Abort during a 1 s wait returns `StopReason::Aborted` promptly.
- UI unit test: an `Unknown` retry payload sets the status and clears on
  `MessageEnd`.
- The HTTP error log records status, headers, request id and body excerpt, and
  never the bearer token.

Risks: a long `Retry-After` blocks a turn; the abort slice must be right. The
existing provider test uses `INTRON_OPENCODE_BASE_URL` and `unsafe set_var`,
which races with parallel tests; add a constructor that takes `base_url` for
tests instead of expanding that pattern.

### Milestone 2: SQLite ledger and `/usage`

Goal: every attempt is recorded, two intron processes can share the ledger, and
the user can answer "what did this key do today?"

Touched:

- `crates/intron-ledger/` (new crate): `rusqlite` with `bundled`, schema and
  migrations, writer thread, batched transactions, retention, queries,
  `UsageSummary`.
- `crates/intron-core/src/usage.rs` (new): `KeyId`, `AttemptRecord`,
  `UsageSink`, `UsageQuery`, `UsageSummary`; no SQLite dependency.
- `crates/intron-core/src/config.rs`: `usage_db()`, add to `ensure_layout`.
- `Cargo.toml`: workspace member, `rusqlite` dependency, `intron-ledger`
  workspace dependency.
- `crates/intron-provider/src/opencode.rs`: take `KeyId`, `UsageSink`, and the
  endpoint; record success and every failure.
- `crates/intron-server/src/lib.rs`: compute the key id in `build_provider`;
  construct the ledger; `usage_summary()`.
- `crates/intron-server/src/serve.rs`: `get_usage`.
- `crates/intron/src/main.rs`: `intron usage [--since] [--model] [--csv]`.
- `crates/intron-ui/src/lib.rs`: `/usage` prints the summary.

Tests:

- Schema creation from empty, migration from version 0, and a newer
  `user_version` failing loudly.
- Insert/query round-trip for success, 429, quota, and stream error.
- The database never contains the raw key or `Bearer `.
- Fingerprint is stable and 16 hex characters.
- Retention deletes old rows and cascades `limit_buckets`.
- 1m/5m/1h sums against synthetic rows.
- Two connections writing concurrently with WAL and `busy_timeout` do not
  corrupt or drop rows; the writer thread drains on shutdown.
- A full channel drops rows and increments the counter instead of blocking.
- No-refusal inference reports only a lower bound.

Risks: `bundled` SQLite adds C build time and needs a compiler in every dev
shell; the writer thread must flush on shutdown or the last batch is lost; a
clock jump backwards can reorder `ts_ms` (use `dur_ms` for durations and
`ts_ms` only for ordering); the state dir may not exist (call
`ensure_layout`); schema migrations are forever once users have a database.

### Milestone 3: governor

Goal: one key is not hammered by a parent, a plugin, and children at once; a 429
slows everyone down.

Touched:

- `crates/intron-core/src/limit.rs` (new): `Governor`, `KeyId` gate, permit
  guard.
- `crates/intron-provider/src/opencode.rs`: acquire around the request; record
  `inflight`; shrink on 429.
- `crates/intron-server/src/lib.rs`: construct once, share across provider
  rebuilds; expose in `state_json`.
- `crates/intron-core/src/settings.rs`: `maxConcurrentGlobal`,
  `maxConcurrentPerKey`.

Tests:

- A fake provider holds permits; assert the configured concurrency is never
  exceeded.
- 429 halves the limit; a held-permit test asserts the shrink takes effect as
  in-flight requests finish.
- Recovery adds one permit after the quiet window; it never exceeds the max.
- Cancelling a waiter does not leak a permit.
- A retry releases its permit during backoff.

Risks: held blocker permits can deadlock if recovery is wrong; cover the
minimum-one case. Shrinking by holding permits overshoots briefly; document it.

### Milestone 4: registration scopes and full-access synchronous subagents

Goal: the model can delegate work to a child that has the parent's tools, and a
plugin can register something for one agent or one child without leaking it.

This milestone includes the scope hierarchy because child registrations depend
on it. Ship the scope work first inside the milestone; it is independently
testable.

Touched:

- `crates/intron-core/src/subagent.rs` (new): types, `SubagentHost`,
  `ToolContext.subagents`.
- `crates/intron-core/src/permission.rs` (new): `PermissionPolicy`, `Access`.
- `crates/intron-core/src/plugin.rs` / `tool.rs`: `ScopeId`,
  `RegistrationOwner`, scoped tool registration and removal.
- `crates/intron-core/src/session.rs`: header fields `parentId`, `agent`,
  `description`.
- `crates/intron-core/src/session_index.rs`: `parentId`, `agent`.
- `crates/intron-agent/src/lib.rs`: permission check in `execute_tool_calls`.
- `crates/intron-tools/src/lib.rs`: `TaskTool`; no new search tools.
- `crates/intron-scheme/src/host.rs`, `kernel.rs`, `plugin.rs`, `bridges.rs`:
  owner on every registry, scope-aware `call_as`, `clear_scope` /
  `clear_agent`, plugin reload by provenance, `,expr` Agent scope and explicit
  persist.
- `crates/intron-server/src/lib.rs`: `SubagentManager`, spawn/wait/cancel,
  abort propagation, recovery, child entries, `clear_agent` on child end.
- `crates/intron-server/src/serve.rs`: `get_subagents`.
- `crates/intron-ui/src/lib.rs`: `/subagents` table and status segment.

Tests:

- A mock child returns text; `task` result contains it and `details.sessionId`.
- A child's registry is the parent's minus `task`; `write`, `edit`, `bash`, and
  `eval` are present by default.
- A deny policy blocks `bash` at runtime and returns a permission error; a
  model-supplied deny cannot widen the parent's policy.
- Parent abort cancels the child and returns promptly.
- Child 429 exhausts and produces an error tool result; the governor saw it.
- The parent session has `subagent` entries and no child prose.
- Reopening a parent marks an unfinished child `Interrupted` and appends the
  missing tool results.
- At `maxDepth`, `task` is absent from the child registry; with a higher
  `maxDepth`, a nested child can spawn.
- Scope tests from C.8: clearing an agent removes its turns; a child-scoped
  tool is absent from the parent and a sibling; a plugin tool/hook disappears
  on reload; `,expr` is not written to init.scm.

Risks: full access means a child can run `bash` and `eval`; the permission
default is the whole safety story. The scope model touches every registry and
is the largest refactor in the plan. The `OnceLock` construction cycle; child
prompt quality; a child that loops until `max_turns`; recovery appending to a
file another process holds; `on_message` already rewrites the whole
`SessionIndex` on every message and children multiply that, so batch or move
the touch to run end if it shows up; the 120 s tool timeout is a hard ceiling on
synchronous children.

### Milestone 5: overview and background children

Goal: children are visible and interruptible while the parent keeps working.

Touched:

- `crates/intron-ui/src/lib.rs`: `AgentOverview`, event routing, `Ctrl+D`
  cancel, `f` filter, per-child message lists.
- `crates/intron-server/src/lib.rs`: background spawn, completion notification.
- `crates/intron-core/src/event.rs`: `AgentEvent::Subagent`; protocol 2.
- `crates/intron-core/src/agent.rs`: `RunEndReason::RateLimited` if milestone 1
  did not add it.
- `crates/intron-scheme/src/plugin.rs`, `host.rs`, `bridges.rs`: event mapping,
  `subagent/list`, `subagent/cancel`.

Tests:

- The tracker maps child events to entries and statuses.
- `Ctrl+D` cancels the selected running child and not a completed one.
- The filter hides inactive children and restores them.
- A background child completes while the parent is idle and its result is
  delivered as a steering/follow-up message.
- A screenshot at 120x40, 80x24, and 60x20 with the overview open; open the PNGs.

Risks: the focus stack work; background completion delivery re-entering the
agent loop; protocol versioning; long child transcripts in the widget.

### Non-goals

- No cross-process governor. SQLite handles shared storage; pacing is per
  process.
- No automatic mid-stream retry.
- No subagent steering or nested subagents. No `Ask`/approval prompt; permissions
  are a deny-list.
- No artifact store; the child session id and file paths are the contract.
- No model-specific limit inference beyond the heuristic in A.6.

## Open questions

1. Should `endpoint` be part of the key identity? The same key through
   `INTRON_OPENCODE_BASE_URL` and the direct endpoint may share or separate
   quotas; the plan assumes separate.
2. Is 30 days the right retention, and should the ledger be one database per
   user or one per project? A per-project ledger makes "what did this project
   cost" cheap and "what did this key do" expensive.
3. SQLite is shared across processes, but the governor is not. Are concurrent
   `intron -p` runs on one key expected enough to justify a cross-process
   governor (a lock file or a shared daemon), or is per-process pacing plus the
   ledger enough?
4. Is a bundled SQLite build acceptable for every target (musl, CI, Nix), or
   should the ledger link a system SQLite? The plan chooses bundled to avoid a
   version mismatch.
5. Should the database live in `$XDG_STATE_HOME` (the plan) or
   `$XDG_DATA_HOME` with the sessions? State says "derived and deletable"; data
   says "part of the user's history".
6. What exactly should `task` return: final text only, or a structured envelope
   with child session id, usage, and touched files? The parent may want to
   resume or fork the child.
7. Full access includes `eval` when the parent has it. Should `eval` be denied
   for children by default even though `write` and `bash` are allowed? It is the
   one tool that can rewrite the parent's own runtime.
8. Should dangerous tools default to `Ask`, and where would the approval prompt
   live (composer popup, transcript line, terminal prompt)? The plan ships a
   deny-list and no prompt.
9. Does a child see the parent's `Agent`-scoped Scheme tools? The plan says no:
   only `Init`, `Plugin`, the child's own `Agent`, and its `Turn`.
10. How does a plugin learn a child id and register something in its scope? The
    `subagent` event payload can carry the id; is that enough, or does the bridge
    need `(subagent/eval-in id source)`?
11. `,expr` registrations stop auto-persisting to init.scm. Is an explicit
    `,persist` acceptable, or should `autoPersist` promote an `Agent`
    registration to `Init` with a warning printed in the transcript?
12. Which calls enter a `Turn` scope: only the agent's `eval` tool, or every
    Scheme evaluation while a turn is running? The current implementation opens
    a turn in `Worker::prompt`, points the `eval` tool at it, and clears it on
    every exit; hooks still call their plugin scope. Confirm that boundary.
13. For background children, how should completion reach the parent: a steering
    message, a follow-up message, or a synthetic user message with a
    `<background-result>` envelope?
14. Can we bump `PROTOCOL_VERSION` to 2 and emit `AgentEvent::Agent`, or must
    external clients keep working? If the latter, the event needs a capability
    negotiation or a one-release `Unknown` encoding.
15. Should the ledger store the raw provider error body behind a debug flag? The
    new HTTP error log stores an 8 KiB excerpt; should the ledger copy it?
16. Should the governor gate per key or per `(key, model)`? Per key is
    conservative; per model is more parallel but can exceed a key-wide limit.

### Resolved on 2026-12-06

- A 429 may be a short throttle or a 5-hour/7-day window; handle both.
- Header availability is unknown; the HTTP error log is the instrument, and the
  maintainer will deliberately exhaust the window to observe it.
- Sleep through quota resets and show dormant agents; fail only on
  invalid/expired key, closed account and permission errors.
- Mid-stream retry: keep the partial answer and leave the retry manual until the
  duplicate-billing trade-off is settled.
- Child sessions appear in the session list and index.
- Children inherit the parent's model until agent profiles exist.
- Subagents are first-class actors; depth is configurable.
- `Agent(id)` replaces `Session(id)` as the default ephemeral scope; the REPL is
  agent-scoped and a child has its own scope.
