# Architecture

`replybots` compiles to a single WebAssembly Worker (`src/lib.rs`) paired with static assets (`public/`) served from Cloudflare's edge.

## Storage

Application records are stored in Cloudflare D1 (`migrations/0001_create_schema.sql`):

- **Single-database storage on Cloudflare D1** — burst debouncing, conversation sessions, rate limits, and billing ledgers all run on atomic D1 queries.
- **Metadata-only `messages` table** — stores `channel`, `direction`, `sender`, `recipient`, `action_taken`, `conversation_id`, and `created_at`, never message bodies.

## Inbound Reply Pipeline

1. **Webhook verification & dispatch** (`src/handlers/webhook.rs`) — verifies `X-Hub-Signature-256` with `META_APP_SECRET` and parses inbound WhatsApp events.
2. **Burst batching (`pending_inbound`)** (`src/pipeline.rs`) — buffers rapid consecutive customer messages within a 250ms window from the first message so multiple short texts receive a single coherent reply.
3. **Asynchronous processing (`REPLY_QUEUE`)** (`src/pipeline.rs`, `src/lib.rs`) — sends the merged burst to `replybots-replies`. The consumer retries errors before reservation, AI failures after refund, and explicit Meta rate limits up to twice before sending the job to `replybots-replies-dlq`. Preview Workers, absent queue bindings, and failed enqueue calls use the same pipeline in-process.
4. **Prompt-injection screening** (`src/ai.rs`) — runs via `@cf/meta/llama-3.1-8b-instruct-fast` on inbound text.
5. **Static rule matching & reply generation** (`src/ai.rs`) — if any optional static `rules` (`{ match_rule, reply_text }`, up to 10) are configured, `@cf/meta/llama-3.1-8b-instruct-fast` selects the best matching rule (`matched_index` with `confidence >= 0.85`). Confident matches send that rule's `reply_text` verbatim; uncertain or non-matching messages (or configs with no rules) fall back to AI generation via `@cf/meta/llama-4-scout-17b-16e-instruct` with the single built-in core persona, custom `bot_prompt`, and recent conversation context (`conversation_sessions`). Every reply (static-rule or AI-generated) costs 1 credit.
6. **Safety & risk gate** (`src/safety.rs`, `src/risk.rs`) — vets output via `@cf/meta/llama-guard-3-8b` and `risk::signal` checks (unauthorized prices, commitments, or `[[HANDOFF]]` markers). Conversations blocked for safety stay locked indefinitely until a human explicitly marks them safe in the dashboard.
7. **Handoff & escalation** (`src/escalations.rs`) — when handed off (by the AI, risk gate, or a human replying from the WhatsApp Business App via `smb_message_echoes`), pauses automated replies until resolved or the conversation idle gap (default 60 minutes; history cap 4–50 messages) elapses, and optionally sends an alert email via Cloudflare `send_email`.

A queue job contains inbound message text and routing metadata. These are present in the main queue and dead-letter queue until delivery or expiry. The D1 message history stores metadata only.

The Worker consumes `replybots-replies-dlq` separately. It drops malformed jobs, checks account ownership and the existing reply outcome, and uses the tenant's notification preferences to alert configured email, registered WhatsApp, and open-dashboard browser destinations. Alerts use the customer phone number so the owner can find the conversation. Alerts omit message text and never rerun the failed reply. An atomic D1 claim limits each job to one best-effort alert fan-out. The consumer retries setup errors up to twice. Provider failures after the claim are logged and can leave alerts undelivered. This alert handles jobs delivered to the dead-letter queue. Outcomes acknowledged on the main queue do not trigger it.

An atomic D1 reservation before billing and WhatsApp dispatch prevents repeat sends for the same job, even when an enqueue error triggers inline fallback. A transport timeout or upstream failure can leave delivery uncertain. The Worker keeps the reservation and records `reply_dispatch_unknown` without resending. An interruption after reservation can leave `reply_dispatch_pending`. Separate queue jobs can run out of order, and the existing atomic burst drain has a loss window if execution stops before the job is enqueued.

## Extending Channels

Outbound delivery and channel metadata are abstracted behind the `Channel` trait (`src/channel/`), allowing additional channels (such as Discord or Telegram) to plug into the same pipeline and D1 tables.
