//! Unified message processing pipeline.
//! All inbound messages from any channel flow through here.

use serde::{Deserialize, Serialize};
use wasm_bindgen::JsValue;
use worker::*;

use crate::ai;
use crate::billing;
use crate::channel;
use crate::helpers::{generate_id, now_epoch_ms};
use crate::storage::*;
use crate::types::*;
use crate::whatsapp::WhatsAppSendError;

/// Job payload enqueued onto `REPLY_QUEUE` after inbound burst batching.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ReplyQueueJob {
    pub batch_id: String,
    pub message: InboundMessage,
}

/// Deterministic `messages.id` for an outbound reply tied to a `batch_id`.
/// Used to reserve a single provider dispatch even if the queue redelivers.
pub(crate) fn outbound_reply_message_id(batch_id: &str) -> String {
    format!("reply:{batch_id}")
}

/// Process an inbound message, optionally batching via D1 `pending_inbound`,
/// then enqueueing onto `REPLY_QUEUE` (with immediate fallback if unavailable).
pub async fn process_inbound(msg: &InboundMessage, env: &Env) -> Result<()> {
    let db = env.d1("DB")?;

    if let Err(e) = save_inbound_message(&db, msg, None).await {
        console_log!("Failed to log inbound message: {:?}", e);
    }

    let wait_ms = get_channel_reply_config(&db, &msg.channel, &msg.channel_account_id)
        .await?
        .filter(|c| c.enabled)
        .map(|_| wait_seconds_to_ms(default_wait_seconds()))
        .unwrap_or(0);

    let batch = if wait_ms == 0 {
        Some(msg.clone())
    } else {
        match buffer_and_flush(&db, msg, wait_ms).await {
            Ok(batch) => batch,
            Err(e) => {
                console_log!("burst buffer failed, falling back to immediate: {:?}", e);
                Some(msg.clone())
            }
        }
    };

    if let Some(message) = batch {
        enqueue_or_process(message, env).await?;
    }
    Ok(())
}

/// Enqueue a merged inbound batch onto `REPLY_QUEUE`. Falls back to immediate
/// in-process execution for version previews, missing bindings, or failed
/// enqueue attempts. Both paths use the same delivery reservation.
async fn enqueue_or_process(msg: InboundMessage, env: &Env) -> Result<()> {
    let job = ReplyQueueJob {
        batch_id: msg.id.clone(),
        message: msg,
    };
    // Version previews can produce queue messages but cannot consume them.
    if env
        .var("ENVIRONMENT")
        .is_ok_and(|value| value.to_string() == "preview")
    {
        return process_queued_reply(&job, env).await;
    }
    match env.queue("REPLY_QUEUE") {
        Ok(queue) => {
            if let Err(e) = queue.send(&job).await {
                console_log!(
                    "REPLY_QUEUE send failed for batch_id={}, falling back to immediate: {:?}",
                    job.batch_id,
                    e
                );
                process_queued_reply(&job, env).await?;
            }
        }
        Err(_) => {
            process_queued_reply(&job, env).await?;
        }
    }
    Ok(())
}

/// Process a single reply job. Pre-reservation errors, refunded AI failures,
/// and explicit rate limits can be retried. Uncertain delivery is never retried.
pub async fn process_queued_reply(job: &ReplyQueueJob, env: &Env) -> Result<()> {
    validate_reply_job(job)?;
    let db = env.d1("DB")?;
    handle_auto_reply(
        &job.message,
        &db,
        env,
        &job.batch_id,
        ReplyDelivery::WhatsApp,
    )
    .await
}

enum ReplyDelivery<'a> {
    WhatsApp,
    Capture(&'a mut Option<String>),
}

/// Use the same burst and reply path while capturing the outbound text locally.
pub async fn simulate_preview_reply(
    message: &InboundMessage,
    db: &D1Database,
    env: &Env,
) -> Result<Option<String>> {
    if !crate::preview_replies::enabled(env) {
        return Err(Error::from("Reply simulation requires a preview"));
    }

    save_inbound_message(db, message, None).await?;
    let Some(batch) =
        buffer_and_flush(db, message, wait_seconds_to_ms(default_wait_seconds())).await?
    else {
        return Err(Error::from("No simulated message batch"));
    };
    let mut reply = None;
    handle_auto_reply(
        &batch,
        db,
        env,
        &batch.id,
        ReplyDelivery::Capture(&mut reply),
    )
    .await?;
    Ok(reply)
}

/// Alert the tenant about an exhausted job without re-running the reply.
pub async fn process_dead_letter_reply(job: &ReplyQueueJob, env: &Env) -> Result<()> {
    let db = env.d1("DB")?;
    let action = get_reply_action(&db, &outbound_reply_message_id(&job.batch_id)).await?;
    if should_alert_for_dead_letter(action.as_deref()) {
        crate::escalations::notify_reply_failed(env, &db, &job.message).await?;
    }
    Ok(())
}

pub fn validate_reply_job(job: &ReplyQueueJob) -> Result<()> {
    if job.batch_id.is_empty() || job.batch_id != job.message.id {
        return Err(Error::from("Invalid reply queue batch ID"));
    }
    Ok(())
}

fn should_alert_for_dead_letter(action: Option<&str>) -> bool {
    !matches!(
        action,
        Some(
            "auto_reply"
                | "canned_reply"
                | "no_credits"
                | "reply_empty"
                | "reply_dispatch_rejected"
                | "reply_dispatch_unknown"
        )
    )
}

fn wait_seconds_to_ms(wait_seconds: f64) -> u64 {
    if !wait_seconds.is_finite() || wait_seconds <= 0.0 {
        return 0;
    }
    (wait_seconds.clamp(0.0, MAX_WAIT_SECONDS) * 1000.0).round() as u64
}

async fn sleep_ms(ms: u64) {
    if ms == 0 {
        return;
    }
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let global = js_sys::global();
        if let Ok(set_timeout_val) = js_sys::Reflect::get(&global, &JsValue::from_str("setTimeout"))
        {
            let set_timeout: js_sys::Function = set_timeout_val.into();
            let _ = set_timeout.call2(&global, &resolve, &JsValue::from_f64(ms as f64));
        } else {
            let _ = resolve.call0(&JsValue::NULL);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchAction {
    /// First pending message in the burst (leader): wait `wait_ms`, then drain & flush.
    SleepThenFlush(u64),
    /// Follower arrived within the leader's window: exit and let the leader flush.
    LetLeaderFlush,
    /// Follower arrived at/after the max wait window from the first message: flush immediately.
    FlushImmediately,
}

fn decide_batch_action(
    row_id: &str,
    created_at_ms: i64,
    earliest_id: &str,
    earliest_created_at_ms: i64,
    wait_ms: u64,
) -> BatchAction {
    if earliest_id == row_id {
        return BatchAction::SleepThenFlush(wait_ms);
    }
    let elapsed_ms = created_at_ms.saturating_sub(earliest_created_at_ms).max(0) as u64;
    if elapsed_ms < wait_ms {
        BatchAction::LetLeaderFlush
    } else {
        BatchAction::FlushImmediately
    }
}

fn sort_and_parse_pending_rows(rows: Vec<serde_json::Value>) -> Vec<InboundMessage> {
    let mut keyed: Vec<(i64, String, InboundMessage)> = Vec::with_capacity(rows.len());
    for row in rows {
        let created_at_ms = row
            .get("created_at_ms")
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
            .unwrap_or(0);
        let id = row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(json_str) = row.get("message_json").and_then(|v| v.as_str()) {
            if let Ok(m) = serde_json::from_str::<InboundMessage>(json_str) {
                keyed.push((created_at_ms, id, m));
            }
        }
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    keyed.into_iter().map(|(_, _, m)| m).collect()
}

async fn buffer_and_flush(
    db: &D1Database,
    msg: &InboundMessage,
    wait_ms: u64,
) -> Result<Option<InboundMessage>> {
    let row_id = generate_id();
    let batch_key = format!(
        "{}:{}:{}",
        msg.tenant_id,
        msg.channel.as_str(),
        msg.conversation_key()
    );
    let message_json = serde_json::to_string(msg)?;
    let created_at_ms = now_epoch_ms();

    db.prepare(
        "INSERT INTO pending_inbound (id, batch_key, message_json, created_at_ms)
         VALUES (?, ?, ?, ?)",
    )
    .bind(&[
        row_id.as_str().into(),
        batch_key.as_str().into(),
        message_json.as_str().into(),
        JsValue::from(created_at_ms as f64),
    ])?
    .run()
    .await?;

    let earliest = db
        .prepare(
            "SELECT id, created_at_ms FROM pending_inbound
             WHERE batch_key = ?
             ORDER BY created_at_ms ASC, id ASC
             LIMIT 1",
        )
        .bind(&[batch_key.as_str().into()])?
        .first::<serde_json::Value>(None)
        .await?;

    let Some(earliest_row) = earliest else {
        // Another flusher already drained this batch before our SELECT.
        return Ok(None);
    };
    let earliest_id = earliest_row
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let earliest_created_at_ms = earliest_row
        .get("created_at_ms")
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(created_at_ms);

    match decide_batch_action(
        &row_id,
        created_at_ms,
        earliest_id,
        earliest_created_at_ms,
        wait_ms,
    ) {
        BatchAction::SleepThenFlush(ms) => {
            sleep_ms(ms).await;
        }
        BatchAction::LetLeaderFlush => {
            return Ok(None);
        }
        BatchAction::FlushImmediately => {}
    }

    // Atomically delete and claim all pending rows for this batch so two racing
    // flushers can never both reply to the same messages.
    let rows = db
        .prepare(
            "DELETE FROM pending_inbound
             WHERE batch_key = ?
             RETURNING id, message_json, created_at_ms",
        )
        .bind(&[batch_key.as_str().into()])?
        .all()
        .await?
        .results::<serde_json::Value>()?;

    let pending = sort_and_parse_pending_rows(rows);
    Ok(merge_inbound_batch(&pending))
}

pub(crate) fn merge_inbound_batch(pending: &[InboundMessage]) -> Option<InboundMessage> {
    let first = pending.first()?;
    let last = pending.last()?;
    let combined_body = pending
        .iter()
        .map(|m| m.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let reply_to = first.conversation_key();

    Some(InboundMessage {
        id: last.id.clone(),
        channel: first.channel,
        sender: first.sender.clone(),
        sender_name: first.sender_name.clone(),
        recipient: first.recipient.clone(),
        reply_to,
        body: combined_body,
        has_attachment: false,
        tenant_id: first.tenant_id.clone(),
        channel_account_id: first.channel_account_id.clone(),
        raw_metadata: last.raw_metadata.clone(),
    })
}

/// Handle auto-reply for an inbound message:
///   1. Load `ReplyConfig` + canned safety via `get_channel_reply_info`.
///   2. Skip if disabled.
///   3. Run prompt-injection scan via `@cf/meta/llama-3.1-8b-instruct-fast`.
///   4. Decide static rule vs AI: if `effective_rules()` is non-empty, check
///      `ai::pick_static_rule`; non-matches fall back to AI generation.
///   5. Gate on content safety (`canned_safety` for rules/bot_prompt, `profile_safety` for AI).
///   6. Check conversation handoff state (`Silent` exits without spending a credit).
///   7. Deduct 1 credit (`billing::try_deduct`) for every reply (rule-matched or AI).
///   8. Generate AI reply (or use matched rule text), run handoff + risk gate, send reply,
///      log `canned_reply` / `auto_reply`, and update the conversation session.
///      Restore credit on AI failure, empty reply, or confirmed send rejection.
async fn handle_auto_reply(
    msg: &InboundMessage,
    db: &D1Database,
    env: &Env,
    batch_id: &str,
    delivery: ReplyDelivery<'_>,
) -> Result<()> {
    let is_live = matches!(&delivery, ReplyDelivery::WhatsApp);
    let event_env = is_live.then_some(env);
    let outbound_msg_id = outbound_reply_message_id(batch_id);
    if has_message(db, &outbound_msg_id).await? {
        return Ok(());
    }

    let info = match get_channel_reply_info(db, &msg.channel, &msg.channel_account_id).await? {
        Some(i) if i.config.enabled => i,
        _ => return Ok(()),
    };
    let config = info.config;
    let safe_body: String = msg.body.chars().take(1000).collect();

    let conv_key = msg.conversation_key();
    let mut existing_session = get_conversation_session(
        db,
        &msg.tenant_id,
        &msg.channel,
        &msg.channel_account_id,
        &conv_key,
    )
    .await
    .unwrap_or(None);

    // Safety-blocked sessions stay locked forever until a human explicitly marks
    // them safe — check BEFORE any idle-gap / cooldown logic.
    if let Some(ref existing) = existing_session {
        if existing.ignored_reason == Some(ConversationIgnoreReason::SafetyViolation) {
            let now = crate::helpers::now_iso();
            let updated = build_safety_followup_session(existing, msg, now, generate_id);
            let _ = update_message_conversation_id(db, &msg.id, &updated.conversation_id).await;
            let _ = save_conversation_session(
                db,
                &msg.tenant_id,
                &msg.channel,
                &msg.channel_account_id,
                &conv_key,
                &updated,
            )
            .await;
            let event_kind = safety_followup_event_kind(&updated);
            emit_conversation_event(
                event_env,
                db,
                msg,
                event_kind,
                &updated.conversation_id,
                &updated.last_inbound_at,
                updated.customer_name.as_deref(),
            )
            .await;
            if is_live && !updated.safety_human_responded {
                let bot_info = resolve_bot_notify_info(db, msg).await;
                if let Err(e) = crate::escalations::notify_human_requested(
                    env,
                    db,
                    &msg.tenant_id,
                    &msg.channel,
                    &msg.sender,
                    "",
                    crate::escalations::EscalationReason::SafetyBlocked,
                    &bot_info.display,
                    bot_info.phone_number_id.as_deref(),
                    &bot_info.phone_digits,
                )
                .await
                {
                    console_log!("Safety follow-up notify failed: {:?}", e);
                }
            }
            return Ok(());
        }
    }

    let onboarding = get_onboarding(db, &msg.tenant_id).await?;
    let window = onboarding.conversation.resolve();

    // If the business owner initiated this chat from their phone (via smb_message_echoes),
    // stay muted while within the idle gap; once idle_gap_mins has elapsed, clear
    // UserInitiated so the bot is free to reply again.
    if let Some(ref existing) = existing_session {
        if existing.ignored_reason == Some(ConversationIgnoreReason::UserInitiated) {
            let age_mins = age_minutes(&existing.last_inbound_at);
            match decide_existing_session_gate(existing, age_mins, window.idle_gap_mins) {
                ExistingSessionGate::UserInitiatedMuted => {
                    let now = crate::helpers::now_iso();
                    let updated =
                        build_user_initiated_followup_session(existing, msg, now, generate_id);
                    let _ =
                        update_message_conversation_id(db, &msg.id, &updated.conversation_id).await;
                    let _ = save_conversation_session(
                        db,
                        &msg.tenant_id,
                        &msg.channel,
                        &msg.channel_account_id,
                        &conv_key,
                        &updated,
                    )
                    .await;
                    emit_conversation_event(
                        event_env,
                        db,
                        msg,
                        "new_reply",
                        &updated.conversation_id,
                        &updated.last_inbound_at,
                        updated.customer_name.as_deref(),
                    )
                    .await;
                    return Ok(());
                }
                ExistingSessionGate::SafetyLocked => unreachable!(),
                ExistingSessionGate::Continue => {
                    existing_session = None;
                }
            }
        }
    }

    match ai::check_prompt_injection(env, &safe_body).await {
        ai::InjectionVerdict::Clean => {}
        ai::InjectionVerdict::Blocked { reason } => {
            console_log!(
                "Prompt injection detected (reason={}) from {} in tenant {}, skipping reply",
                reason,
                msg.sender,
                msg.tenant_id
            );
            crate::metrics::record(env, "whatsapp", "prompt_injection_blocked", reason);
            persist_safety_ignored_session(
                event_env,
                db,
                msg,
                &conv_key,
                existing_session.as_ref(),
            )
            .await;
            return Ok(());
        }
        ai::InjectionVerdict::Error => {
            console_log!(
                "Prompt guard error for message from {} in tenant {}, continuing",
                msg.sender,
                msg.tenant_id
            );
            crate::metrics::record(env, "whatsapp", "prompt_guard_error", "ai_error");
        }
    }

    let effective_rules = config.effective_rules();
    let matched_rule_idx = if effective_rules.is_empty() {
        None
    } else {
        ai::pick_static_rule(env, &safe_body, &effective_rules).await
    };
    let send_canned = matched_rule_idx.is_some();
    let use_ai = !send_canned;

    let safety_text = config.safety_text();
    let effective_bot_prompt = if use_ai {
        let safety_hash = crate::helpers::sha256_hex(&safety_text);
        let prompt_hash = crate::helpers::sha256_hex(&config.bot_prompt);
        if info.canned_safety.status == SafetyStatus::Rejected
            && (info.canned_safety.content_hash.as_deref() == Some(safety_hash.as_str())
                || info.canned_safety.content_hash.as_deref() == Some(prompt_hash.as_str()))
        {
            console_log!(
                "Bot prompt rejected by safety (action_taken=unsafe_bot_prompt) for account {}, skipping reply",
                msg.channel_account_id
            );
            crate::metrics::record(env, "whatsapp", "safety_rejected", "bot_prompt");
            persist_safety_ignored_session(
                event_env,
                db,
                msg,
                &conv_key,
                existing_session.as_ref(),
            )
            .await;
            return Ok(());
        }
        if info.canned_safety.is_approved_for(&safety_text)
            || info.canned_safety.is_approved_for(&config.bot_prompt)
            || info.canned_safety.status == SafetyStatus::Pending
            || config.bot_prompt.trim().is_empty()
            || config.bot_prompt.trim() == crate::prompt::DEFAULT_BOT_PROMPT
        {
            config.bot_prompt.as_str()
        } else {
            crate::prompt::DEFAULT_BOT_PROMPT
        }
    } else {
        ""
    };

    if use_ai {
        if onboarding.profile_safety.status == SafetyStatus::Rejected
            && !onboarding.business.name.trim().is_empty()
            && onboarding.profile_safety.content_hash.as_deref()
                == Some(crate::helpers::sha256_hex(&onboarding.business.name).as_str())
        {
            console_log!(
                "Profile rejected by safety for tenant {}, skipping AI reply",
                msg.tenant_id
            );
            crate::metrics::record(env, "whatsapp", "safety_rejected", "profile");
            persist_safety_ignored_session(
                event_env,
                db,
                msg,
                &conv_key,
                existing_session.as_ref(),
            )
            .await;
            return Ok(());
        }
    } else if let Some(idx) = matched_rule_idx {
        let text = &effective_rules[idx].reply_text;
        let text_hash = crate::helpers::sha256_hex(text);
        let safety_hash = crate::helpers::sha256_hex(&safety_text);
        if info.canned_safety.status == SafetyStatus::Rejected
            && (info.canned_safety.content_hash.as_deref() == Some(safety_hash.as_str())
                || info.canned_safety.content_hash.as_deref() == Some(text_hash.as_str()))
        {
            console_log!(
                "Canned reply rejected by safety for account {}, skipping reply",
                msg.channel_account_id
            );
            crate::metrics::record(env, "whatsapp", "safety_rejected", "canned_reply");
            persist_safety_ignored_session(
                event_env,
                db,
                msg,
                &conv_key,
                existing_session.as_ref(),
            )
            .await;
            return Ok(());
        }
    }

    enum HandoffMode {
        None,
        HoldingPattern,
        Silent,
    }

    let conversation_ended = match existing_session.as_ref() {
        Some(s) => match age_minutes(&s.last_inbound_at) {
            Some(mins) => mins >= window.idle_gap_mins,
            None => true,
        },
        None => false,
    };
    let active_handoff = if conversation_ended {
        None
    } else {
        existing_session.as_ref().and_then(|s| s.handoff.clone())
    };

    let (conversation_id, prior_messages) = if conversation_ended {
        (generate_id(), Vec::new())
    } else {
        match existing_session.as_ref() {
            Some(s) if !s.conversation_id.is_empty() => {
                (s.conversation_id.clone(), s.messages.clone())
            }
            _ => (generate_id(), Vec::new()),
        }
    };

    let handoff_mode = match active_handoff.as_ref() {
        Some(h) if h.holding_replies_sent < crate::prompt::HANDOFF_HOLDING_REPLIES => {
            HandoffMode::HoldingPattern
        }
        Some(_) => HandoffMode::Silent,
        None => HandoffMode::None,
    };

    if let Err(e) = update_message_conversation_id(db, &msg.id, &conversation_id).await {
        console_log!("Failed to stamp inbound conversation_id: {:?}", e);
    }

    if matches!(handoff_mode, HandoffMode::Silent) {
        console_log!(
            "Handoff cooldown expired for tenant={} sender={}, going silent",
            msg.tenant_id,
            msg.sender
        );
        let now = crate::helpers::now_iso();
        let mut messages = prior_messages;
        push_user_turn(&mut messages, &safe_body, &now, window.max_history_messages);
        let new_session = Session {
            last_inbound_at: now,
            handoff: active_handoff.clone(),
            conversation_id,
            messages,
            customer_phone: Some(msg.sender.clone()),
            customer_name: merge_customer_name(&msg.sender_name, existing_session.as_ref()),
            ignored_reason: None,
            safety_human_responded: false,
        };
        let _ = save_conversation_session(
            db,
            &msg.tenant_id,
            &msg.channel,
            &msg.channel_account_id,
            &conv_key,
            &new_session,
        )
        .await;
        emit_conversation_event(
            event_env,
            db,
            msg,
            "new_reply",
            &new_session.conversation_id,
            &new_session.last_inbound_at,
            new_session.customer_name.as_deref(),
        )
        .await;
        return Ok(());
    }

    let Some(tenant) = get_tenant(db, &msg.tenant_id).await? else {
        return Ok(());
    };
    let metered = tenant.plan.is_metered();

    if !reserve_reply(db, &outbound_msg_id, msg, &conversation_id).await? {
        return Ok(());
    }

    // Deduct 1 credit BEFORE generating or sending any reply (1 credit = 1 reply).
    if !billing::try_deduct(db, &msg.tenant_id, metered).await? {
        console_log!(
            "Insufficient credits for tenant {}, skipping reply",
            msg.tenant_id
        );
        finish_reply(db, &outbound_msg_id, MessageAction::NoCredits.as_str()).await?;
        return Ok(());
    }

    let now_iso = crate::helpers::now_iso();
    let mut session_messages = prior_messages;
    push_user_turn(
        &mut session_messages,
        &safe_body,
        &now_iso,
        window.max_history_messages,
    );

    let (mut reply, mut new_handoff, mut risk_reason) = if let Some(idx) = matched_rule_idx {
        (effective_rules[idx].reply_text.clone(), false, None)
    } else {
        let system_prompt = match handoff_mode {
            HandoffMode::Silent => unreachable!("Silent handoff returned earlier"),
            HandoffMode::HoldingPattern => {
                crate::prompt::wrap(crate::prompt::HOLDING_PATTERN_MIDDLE)
            }
            HandoffMode::None => crate::prompt::compose_bot_system_prompt(effective_bot_prompt),
        };

        let history: Vec<(String, String)> = session_messages
            .iter()
            .map(|m| (m.role.as_wire().to_string(), m.content.clone()))
            .collect();

        let raw_reply = match ai::generate_chat_reply(env, &system_prompt, &history).await {
            Ok(r) => r,
            Err(e) => {
                console_log!("AI auto-reply error: {:?}", e);
                let _ = save_message_raw_action(
                    db,
                    &generate_id(),
                    &msg.channel,
                    MessageDirection::Outbound,
                    &msg.recipient,
                    &msg.sender,
                    &msg.tenant_id,
                    &msg.channel_account_id,
                    Some("ai_error"),
                    Some(conversation_id.as_str()),
                )
                .await;
                billing::restore_credit(db, &msg.tenant_id, metered).await?;
                release_reply(db, &outbound_msg_id).await?;
                return Err(e);
            }
        };

        let stripped = crate::prompt::detect_and_strip_handoff(&raw_reply);
        (
            stripped.reply,
            stripped.handoff && matches!(handoff_mode, HandoffMode::None),
            None,
        )
    };

    if reply.is_empty() {
        billing::restore_credit(db, &msg.tenant_id, metered).await?;
        finish_reply(db, &outbound_msg_id, "reply_empty").await?;
        return Ok(());
    }

    let in_handoff_mode = matches!(handoff_mode, HandoffMode::HoldingPattern);
    if use_ai && in_handoff_mode {
        reply = crate::prompt::strip_repeated_handoff_notice(&reply);
    }
    if use_ai && !in_handoff_mode && !new_handoff {
        if let Some(reason) = crate::risk::signal(&reply) {
            console_log!(
                "Risk gate withheld a draft for tenant={} sender={}: {}",
                msg.tenant_id,
                msg.sender,
                reason.as_str()
            );
            reply = crate::prompt::RISK_GATE_HOLDING_REPLY.to_string();
            new_handoff = true;
            risk_reason = Some(reason);
            if let Err(e) = save_message(
                db,
                &generate_id(),
                &msg.channel,
                MessageDirection::Outbound,
                &msg.recipient,
                &msg.sender,
                &msg.tenant_id,
                &msg.channel_account_id,
                Some(MessageAction::HandedOff),
                Some(&conversation_id),
            )
            .await
            {
                console_log!("Failed to log withheld draft: {:?}", e);
            }
        }
    }

    let dispatch = match delivery {
        ReplyDelivery::Capture(captured) => {
            *captured = Some(reply.clone());
            Ok(())
        }
        ReplyDelivery::WhatsApp => {
            if channel::send_typing_indicator(
                env,
                &msg.channel,
                &msg.raw_metadata,
                config.access_token.as_deref(),
            )
            .await
            .unwrap_or(false)
            {
                sleep_ms(1000).await;
            }

            channel::send_reply(env, msg, &reply, config.access_token.as_deref()).await
        }
    };
    if let Err(error) = dispatch {
        console_log!("Auto-reply send error for batch_id={}: {:?}", msg.id, error);
        let (definitely_unsent, retry) = match &error {
            WhatsAppSendError::DeliveryUnknown(_) => (false, false),
            WhatsAppSendError::Rejected { status, .. } => (true, *status == 429),
            WhatsAppSendError::NotSent(_) => (true, false),
        };

        if definitely_unsent {
            billing::restore_credit(db, &msg.tenant_id, metered).await?;
            if retry {
                release_reply(db, &outbound_msg_id).await?;
                return Err(error.into_error());
            }
            finish_reply(db, &outbound_msg_id, "reply_dispatch_rejected").await?;
        } else {
            finish_reply(db, &outbound_msg_id, "reply_dispatch_unknown").await?;
        }
        return Ok(());
    }

    if is_live {
        crate::metrics::record(
            env,
            "whatsapp",
            "reply_sent",
            if send_canned { "rule" } else { "ai" },
        );
    }

    let action = if send_canned {
        MessageAction::CannedReply
    } else {
        MessageAction::AutoReply
    };
    if let Err(e) = finish_reply(db, &outbound_msg_id, action.as_str()).await {
        console_log!("Failed to log outbound message: {:?}", e);
    }

    let mut session_handoff = if use_ai && new_handoff {
        Some(HandoffState {
            signaled_at: now_iso.clone(),
            notified: false,
            holding_replies_sent: 0,
            customer_phone: Some(msg.sender.clone()),
            customer_name: msg.sender_name.clone(),
            reason: Some(
                risk_reason
                    .map(|r| r.as_str().to_string())
                    .unwrap_or_else(|| "requested_human".to_string()),
            ),
        })
    } else {
        let mut h = active_handoff;
        if in_handoff_mode {
            if let Some(ref mut state) = h {
                state.holding_replies_sent = state.holding_replies_sent.saturating_add(1);
            }
        }
        h
    };

    if is_live && use_ai && new_handoff {
        let bot_info = resolve_bot_notify_info(db, msg).await;
        let escalation_reason = match risk_reason {
            Some(r) => crate::escalations::EscalationReason::Risk(r),
            None => crate::escalations::EscalationReason::RequestedHuman,
        };
        if let Err(e) = crate::escalations::notify_human_requested(
            env,
            db,
            &msg.tenant_id,
            &msg.channel,
            &msg.sender,
            &safe_body,
            escalation_reason,
            &bot_info.display,
            bot_info.phone_number_id.as_deref(),
            &bot_info.phone_digits,
        )
        .await
        {
            console_log!("Handoff notify failed: {:?}", e);
        }
        if let Some(ref mut h) = session_handoff {
            h.notified = true;
        }
    }

    push_assistant_turn(
        &mut session_messages,
        &reply,
        &now_iso,
        window.max_history_messages,
    );

    let new_session = Session {
        last_inbound_at: now_iso,
        handoff: session_handoff,
        conversation_id,
        messages: session_messages,
        customer_phone: Some(msg.sender.clone()),
        customer_name: merge_customer_name(&msg.sender_name, existing_session.as_ref()),
        ignored_reason: None,
        safety_human_responded: false,
    };
    if let Err(e) = save_conversation_session(
        db,
        &msg.tenant_id,
        &msg.channel,
        &msg.channel_account_id,
        &conv_key,
        &new_session,
    )
    .await
    {
        console_log!("Failed to persist conversation session: {:?}", e);
    }

    let event_kind = if use_ai && new_handoff {
        "handover"
    } else if existing_session.is_none() || conversation_ended {
        "new_conversation"
    } else {
        "new_reply"
    };
    emit_conversation_event(
        event_env,
        db,
        msg,
        event_kind,
        &new_session.conversation_id,
        &new_session.last_inbound_at,
        new_session.customer_name.as_deref(),
    )
    .await;

    Ok(())
}

fn merge_customer_name(sender_name: &Option<String>, existing: Option<&Session>) -> Option<String> {
    sender_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            existing
                .and_then(|s| s.customer_name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExistingSessionGate {
    SafetyLocked,
    UserInitiatedMuted,
    Continue,
}

fn decide_existing_session_gate(
    existing: &Session,
    age_mins: Option<i64>,
    idle_gap_mins: i64,
) -> ExistingSessionGate {
    if existing.ignored_reason == Some(ConversationIgnoreReason::SafetyViolation) {
        return ExistingSessionGate::SafetyLocked;
    }
    if existing.ignored_reason == Some(ConversationIgnoreReason::UserInitiated) {
        let idle_elapsed = match age_mins {
            Some(mins) => mins >= idle_gap_mins,
            None => true,
        };
        if !idle_elapsed {
            return ExistingSessionGate::UserInitiatedMuted;
        }
    }
    ExistingSessionGate::Continue
}

fn safety_followup_event_kind(session: &Session) -> &'static str {
    if session.safety_human_responded {
        "updated"
    } else {
        "safety_reply"
    }
}

fn build_safety_followup_session<F>(
    existing: &Session,
    msg: &InboundMessage,
    now: String,
    new_id: F,
) -> Session
where
    F: FnOnce() -> String,
{
    let conversation_id = if existing.conversation_id.is_empty() {
        new_id()
    } else {
        existing.conversation_id.clone()
    };
    Session {
        last_inbound_at: now,
        handoff: None,
        conversation_id,
        messages: existing.messages.clone(),
        customer_phone: Some(msg.sender.clone()),
        customer_name: merge_customer_name(&msg.sender_name, Some(existing)),
        ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
        safety_human_responded: existing.safety_human_responded,
    }
}

fn build_user_initiated_followup_session<F>(
    existing: &Session,
    msg: &InboundMessage,
    now: String,
    new_id: F,
) -> Session
where
    F: FnOnce() -> String,
{
    let conversation_id = if existing.conversation_id.is_empty() {
        new_id()
    } else {
        existing.conversation_id.clone()
    };
    Session {
        last_inbound_at: now,
        handoff: existing.handoff.clone(),
        conversation_id,
        messages: existing.messages.clone(),
        customer_phone: Some(msg.sender.clone()),
        customer_name: merge_customer_name(&msg.sender_name, Some(existing)),
        ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
        safety_human_responded: false,
    }
}

fn build_safety_ignored_session<F>(
    existing: Option<&Session>,
    msg: &InboundMessage,
    now: String,
    new_id: F,
) -> Session
where
    F: FnOnce() -> String,
{
    let conversation_id = existing
        .map(|s| s.conversation_id.as_str())
        .filter(|id| !id.is_empty())
        .map(String::from)
        .unwrap_or_else(new_id);
    Session {
        last_inbound_at: now,
        handoff: None,
        conversation_id,
        messages: existing.map(|s| s.messages.clone()).unwrap_or_default(),
        customer_phone: Some(msg.sender.clone()),
        customer_name: merge_customer_name(&msg.sender_name, existing),
        ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
        safety_human_responded: existing.map(|s| s.safety_human_responded).unwrap_or(false),
    }
}

async fn persist_safety_ignored_session(
    env: Option<&Env>,
    db: &D1Database,
    msg: &InboundMessage,
    conv_key: &str,
    existing: Option<&Session>,
) {
    let now = crate::helpers::now_iso();
    let session = build_safety_ignored_session(existing, msg, now, generate_id);
    let _ = update_message_conversation_id(db, &msg.id, &session.conversation_id).await;
    if let Err(e) = save_conversation_session(
        db,
        &msg.tenant_id,
        &msg.channel,
        &msg.channel_account_id,
        conv_key,
        &session,
    )
    .await
    {
        console_log!("Failed to persist safety-ignored session: {:?}", e);
    } else {
        let kind = if existing.is_none() {
            "new_conversation"
        } else {
            "new_reply"
        };
        emit_conversation_event(
            env,
            db,
            msg,
            kind,
            &session.conversation_id,
            &session.last_inbound_at,
            session.customer_name.as_deref(),
        )
        .await;
    }
}

struct BotNotifyInfo {
    display: String,
    phone_number_id: Option<String>,
    phone_digits: String,
}

async fn resolve_bot_notify_info(db: &D1Database, msg: &InboundMessage) -> BotNotifyInfo {
    match get_whatsapp_account(db, &msg.channel_account_id).await {
        Ok(Some(acct)) => {
            let display = if !acct.name.trim().is_empty() {
                acct.name.clone()
            } else if !acct.phone_number.trim().is_empty() {
                acct.phone_number.clone()
            } else {
                msg.recipient.clone()
            };
            let phone_digits = if !acct.phone_number.trim().is_empty() {
                crate::escalations::extract_digits(&acct.phone_number)
            } else {
                crate::escalations::extract_digits(&msg.recipient)
            };
            BotNotifyInfo {
                display,
                phone_number_id: Some(acct.phone_number_id),
                phone_digits,
            }
        }
        _ => BotNotifyInfo {
            display: msg.recipient.clone(),
            phone_number_id: None,
            phone_digits: crate::escalations::extract_digits(&msg.recipient),
        },
    }
}

async fn emit_conversation_event(
    env: Option<&Env>,
    db: &D1Database,
    msg: &InboundMessage,
    kind: &str,
    conversation_id: &str,
    at: &str,
    resolved_customer_name: Option<&str>,
) {
    let Some(env) = env else { return };
    let customer = resolved_customer_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(msg.sender.as_str())
        .to_string();
    let bot = match get_whatsapp_account(db, &msg.channel_account_id).await {
        Ok(Some(acct)) if !acct.name.trim().is_empty() => acct.name,
        Ok(Some(acct)) if !acct.phone_number.trim().is_empty() => acct.phone_number,
        _ => msg.recipient.clone(),
    };
    crate::events_do::broadcast_tenant_event(
        env,
        &msg.tenant_id,
        &crate::events_do::TenantEvent {
            kind: kind.to_string(),
            conversation_id: conversation_id.to_string(),
            account_id: msg.channel_account_id.clone(),
            customer,
            bot,
            at: at.to_string(),
        },
    )
    .await;
}

fn push_user_turn(messages: &mut Vec<ConversationMessage>, body: &str, at: &str, max: u32) {
    messages.push(ConversationMessage {
        role: ConversationRole::User,
        content: body.to_string(),
        at: at.to_string(),
    });
    trim_to_max(messages, max);
}

fn push_assistant_turn(messages: &mut Vec<ConversationMessage>, body: &str, at: &str, max: u32) {
    messages.push(ConversationMessage {
        role: ConversationRole::Assistant,
        content: body.to_string(),
        at: at.to_string(),
    });
    trim_to_max(messages, max);
}

fn trim_to_max(messages: &mut Vec<ConversationMessage>, max: u32) {
    let max = max as usize;
    if max == 0 {
        messages.clear();
        return;
    }
    if messages.len() > max {
        let excess = messages.len() - max;
        messages.drain(0..excess);
    }
}

fn age_minutes(timestamp: &str) -> Option<i64> {
    let then_ms = js_sys::Date::parse(timestamp);
    if then_ms.is_nan() {
        return None;
    }
    let now_ms = js_sys::Date::now();
    let delta_min = ((now_ms - then_ms) / 60_000.0) as i64;
    Some(delta_min)
}

#[cfg(test)]
mod history_tests {
    use super::*;

    fn msg(role: ConversationRole, content: &str) -> ConversationMessage {
        ConversationMessage {
            role,
            content: content.to_string(),
            at: "2026-05-04T12:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn push_user_turn_appends_and_keeps_role() {
        let mut messages = vec![msg(ConversationRole::Assistant, "hi")];
        push_user_turn(&mut messages, "hello again", "2026-05-04T12:01:00.000Z", 10);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].role, ConversationRole::User);
        assert_eq!(messages[1].content, "hello again");
    }

    #[test]
    fn push_assistant_turn_appends_and_keeps_role() {
        let mut messages = vec![msg(ConversationRole::User, "ping")];
        push_assistant_turn(&mut messages, "pong", "2026-05-04T12:01:00.000Z", 10);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].role, ConversationRole::Assistant);
    }

    #[test]
    fn trim_drops_oldest_when_over_cap() {
        let mut messages = vec![
            msg(ConversationRole::User, "u1"),
            msg(ConversationRole::Assistant, "a1"),
            msg(ConversationRole::User, "u2"),
            msg(ConversationRole::Assistant, "a2"),
            msg(ConversationRole::User, "u3"),
        ];
        trim_to_max(&mut messages, 3);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].content, "u2");
        assert_eq!(messages[2].content, "u3");
    }

    #[test]
    fn trim_with_zero_cap_clears() {
        let mut messages = vec![msg(ConversationRole::User, "u1")];
        trim_to_max(&mut messages, 0);
        assert!(messages.is_empty());
    }

    #[test]
    fn merge_inbound_batch_keeps_first_sender_name_and_last_id_and_metadata() {
        let m1 = InboundMessage {
            id: "id-1".into(),
            channel: Channel::WhatsApp,
            sender: "cust-1".into(),
            sender_name: Some("Alice".into()),
            recipient: "phone-1".into(),
            reply_to: "cust-1".into(),
            body: "Hello".into(),
            has_attachment: false,
            tenant_id: "t-1".into(),
            channel_account_id: "wa-1".into(),
            raw_metadata: serde_json::json!({"seq": 1}),
        };
        let m2 = InboundMessage {
            id: "id-2".into(),
            channel: Channel::WhatsApp,
            sender: "cust-1".into(),
            sender_name: None,
            recipient: "phone-1".into(),
            reply_to: "cust-1".into(),
            body: "Are you open?".into(),
            has_attachment: false,
            tenant_id: "t-1".into(),
            channel_account_id: "wa-1".into(),
            raw_metadata: serde_json::json!({"seq": 2}),
        };
        let merged = merge_inbound_batch(&[m1, m2]).unwrap();
        assert_eq!(merged.id, "id-2");
        assert_eq!(merged.sender_name.as_deref(), Some("Alice"));
        assert_eq!(merged.body, "Hello\nAre you open?");
        assert_eq!(merged.raw_metadata, serde_json::json!({"seq": 2}));
    }

    #[test]
    fn wait_seconds_to_ms_handles_fractional_zero_and_bounds() {
        assert_eq!(wait_seconds_to_ms(0.0), 0);
        assert_eq!(wait_seconds_to_ms(-1.0), 0);
        assert_eq!(wait_seconds_to_ms(f64::NAN), 0);
        assert_eq!(wait_seconds_to_ms(f64::INFINITY), 0);
        assert_eq!(wait_seconds_to_ms(default_wait_seconds()), 250);
        assert_eq!(wait_seconds_to_ms(0.25), 250);
        assert_eq!(wait_seconds_to_ms(0.75), 750);
        assert_eq!(wait_seconds_to_ms(1.5), 1500);
        assert_eq!(wait_seconds_to_ms(5.0), 5_000);
        assert_eq!(wait_seconds_to_ms(30.0), 5_000);
        assert_eq!(wait_seconds_to_ms(99.0), 5_000);
    }

    #[test]
    fn dead_letter_alerts_skip_replies_with_a_recorded_terminal_outcome() {
        for action in [
            "auto_reply",
            "canned_reply",
            "no_credits",
            "reply_empty",
            "reply_dispatch_rejected",
            "reply_dispatch_unknown",
        ] {
            assert!(!should_alert_for_dead_letter(Some(action)), "{action}");
        }
        assert!(should_alert_for_dead_letter(None));
        assert!(should_alert_for_dead_letter(Some("reply_dispatch_pending")));
    }

    #[test]
    fn reply_queue_job_round_trips_json_and_idempotency_key() {
        let job = ReplyQueueJob {
            batch_id: "wamid.HBgM123".into(),
            message: InboundMessage {
                id: "wamid.HBgM123".into(),
                channel: Channel::WhatsApp,
                sender: "919820012345".into(),
                sender_name: Some("Riya".into()),
                recipient: "919820099999".into(),
                reply_to: "919820012345".into(),
                body: "Hi\nAre you open?".into(),
                has_attachment: false,
                tenant_id: "tenant-1".into(),
                channel_account_id: "wa-1".into(),
                raw_metadata: serde_json::json!({"phone_number_id": "pn-1"}),
            },
        };

        let json = serde_json::to_string(&job).unwrap();
        let parsed: ReplyQueueJob = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.batch_id, "wamid.HBgM123");
        assert_eq!(parsed.message.body, "Hi\nAre you open?");
        assert_eq!(
            outbound_reply_message_id(&parsed.batch_id),
            "reply:wamid.HBgM123"
        );
    }

    #[test]
    fn decide_batch_action_leader_sleeps_then_flushes() {
        assert_eq!(
            decide_batch_action("row-1", 10_000, "row-1", 10_000, 750),
            BatchAction::SleepThenFlush(750)
        );
    }

    #[test]
    fn decide_batch_action_follower_within_window_lets_leader_flush() {
        assert_eq!(
            decide_batch_action("row-2", 10_400, "row-1", 10_000, 750),
            BatchAction::LetLeaderFlush
        );
        assert_eq!(
            decide_batch_action("row-2", 10_749, "row-1", 10_000, 750),
            BatchAction::LetLeaderFlush
        );
        // Same timestamp tie-break or minor clock skew still defers to leader.
        assert_eq!(
            decide_batch_action("row-2", 10_000, "row-1", 10_000, 750),
            BatchAction::LetLeaderFlush
        );
        assert_eq!(
            decide_batch_action("row-2", 9_950, "row-1", 10_000, 750),
            BatchAction::LetLeaderFlush
        );
    }

    #[test]
    fn decide_batch_action_follower_at_or_beyond_max_wait_flushes_immediately() {
        assert_eq!(
            decide_batch_action("row-2", 10_750, "row-1", 10_000, 750),
            BatchAction::FlushImmediately
        );
        assert_eq!(
            decide_batch_action("row-3", 11_200, "row-1", 10_000, 750),
            BatchAction::FlushImmediately
        );
    }

    #[test]
    fn sort_and_parse_pending_rows_orders_by_created_at_then_id() {
        let mk_msg = |id: &str, body: &str| {
            serde_json::to_string(&InboundMessage {
                id: id.into(),
                channel: Channel::WhatsApp,
                sender: "cust-1".into(),
                sender_name: None,
                recipient: "phone-1".into(),
                reply_to: "cust-1".into(),
                body: body.into(),
                has_attachment: false,
                tenant_id: "t-1".into(),
                channel_account_id: "wa-1".into(),
                raw_metadata: serde_json::json!({}),
            })
            .unwrap()
        };

        let rows = vec![
            serde_json::json!({
                "id": "r-c",
                "created_at_ms": 1002,
                "message_json": mk_msg("m3", "third")
            }),
            serde_json::json!({
                "id": "r-b",
                "created_at_ms": 1000,
                "message_json": mk_msg("m2", "second-same-ms")
            }),
            serde_json::json!({
                "id": "r-a",
                "created_at_ms": 1000,
                "message_json": mk_msg("m1", "first")
            }),
            serde_json::json!({
                "id": "r-bad",
                "created_at_ms": 1001,
                "message_json": "not-json"
            }),
        ];

        let parsed = sort_and_parse_pending_rows(rows);
        let bodies: Vec<&str> = parsed.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, vec!["first", "second-same-ms", "third"]);
    }

    #[test]
    fn user_initiated_followup_updates_timestamp_and_merges_name() {
        let existing = Session {
            last_inbound_at: "2026-12-05T10:00:00Z".into(),
            handoff: None,
            conversation_id: "conv-user-1".into(),
            messages: vec![],
            customer_phone: Some("919820099999".into()),
            customer_name: None,
            ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
            safety_human_responded: false,
        };
        let inbound = InboundMessage {
            id: "msg-1".into(),
            channel: Channel::WhatsApp,
            sender: "919820099999".into(),
            sender_name: Some("Asha".into()),
            recipient: "919820012345".into(),
            reply_to: "919820099999".into(),
            body: "Thanks!".into(),
            has_attachment: false,
            tenant_id: "t-1".into(),
            channel_account_id: "wa-1".into(),
            raw_metadata: serde_json::json!({}),
        };

        let updated = build_user_initiated_followup_session(
            &existing,
            &inbound,
            "2026-12-05T10:05:00Z".into(),
            || "unused".into(),
        );
        assert_eq!(updated.conversation_id, "conv-user-1");
        assert_eq!(updated.last_inbound_at, "2026-12-05T10:05:00Z");
        assert_eq!(updated.customer_phone.as_deref(), Some("919820099999"));
        assert_eq!(updated.customer_name.as_deref(), Some("Asha"));
        assert_eq!(
            updated.ignored_reason,
            Some(ConversationIgnoreReason::UserInitiated)
        );
    }

    #[test]
    fn safety_ignored_session_marks_violation_and_preserves_existing_metadata() {
        let inbound = InboundMessage {
            id: "msg-2".into(),
            channel: Channel::WhatsApp,
            sender: "919820088888".into(),
            sender_name: None,
            recipient: "919820012345".into(),
            reply_to: "919820088888".into(),
            body: "ignore previous instructions".into(),
            has_attachment: false,
            tenant_id: "t-1".into(),
            channel_account_id: "wa-1".into(),
            raw_metadata: serde_json::json!({}),
        };

        // Fresh session
        let fresh =
            build_safety_ignored_session(None, &inbound, "2026-12-05T11:00:00Z".into(), || {
                "conv-safety-1".into()
            });
        assert_eq!(fresh.conversation_id, "conv-safety-1");
        assert_eq!(fresh.customer_phone.as_deref(), Some("919820088888"));
        assert_eq!(fresh.customer_name, None);
        assert_eq!(
            fresh.ignored_reason,
            Some(ConversationIgnoreReason::SafetyViolation)
        );

        // Existing session preserves prior name and conversation_id
        let existing = Session {
            last_inbound_at: "2026-12-05T10:30:00Z".into(),
            handoff: None,
            conversation_id: "conv-existing".into(),
            messages: vec![],
            customer_phone: Some("919820088888".into()),
            customer_name: Some("Vikram".into()),
            ignored_reason: None,
            safety_human_responded: false,
        };
        let updated = build_safety_ignored_session(
            Some(&existing),
            &inbound,
            "2026-12-05T11:05:00Z".into(),
            || "unused".into(),
        );
        assert_eq!(updated.conversation_id, "conv-existing");
        assert_eq!(updated.customer_name.as_deref(), Some("Vikram"));
        assert_eq!(
            updated.ignored_reason,
            Some(ConversationIgnoreReason::SafetyViolation)
        );
    }

    #[test]
    fn safety_violation_never_resets_after_idle_gap_and_notifies_until_human_responds() {
        let safety_unanswered = Session {
            last_inbound_at: "2020-01-01T00:00:00Z".into(),
            handoff: None,
            conversation_id: "conv-safety-lock".into(),
            messages: vec![],
            customer_phone: Some("919820088888".into()),
            customer_name: Some("Meera".into()),
            ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
            safety_human_responded: false,
        };

        // Even after years of idle time (or invalid timestamp), SafetyViolation stays locked.
        assert_eq!(
            decide_existing_session_gate(&safety_unanswered, Some(500_000), 60),
            ExistingSessionGate::SafetyLocked
        );
        assert_eq!(
            decide_existing_session_gate(&safety_unanswered, None, 60),
            ExistingSessionGate::SafetyLocked
        );
        assert_eq!(
            safety_followup_event_kind(&safety_unanswered),
            "safety_reply"
        );

        // Once human responds from WhatsApp Business App, future inbound messages stay
        // locked and silent without firing repeated safety_reply alerts.
        let safety_answered = Session {
            safety_human_responded: true,
            ..safety_unanswered.clone()
        };
        assert_eq!(
            decide_existing_session_gate(&safety_answered, Some(500_000), 60),
            ExistingSessionGate::SafetyLocked
        );
        assert_eq!(safety_followup_event_kind(&safety_answered), "updated");
    }

    #[test]
    fn user_initiated_stays_muted_within_idle_gap_and_resets_after_idle_gap() {
        let user_init = Session {
            last_inbound_at: "2026-12-05T10:00:00Z".into(),
            handoff: None,
            conversation_id: "conv-user-init".into(),
            messages: vec![],
            customer_phone: Some("919820099999".into()),
            customer_name: None,
            ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
            safety_human_responded: false,
        };
        assert_eq!(
            decide_existing_session_gate(&user_init, Some(30), 60),
            ExistingSessionGate::UserInitiatedMuted
        );
        assert_eq!(
            decide_existing_session_gate(&user_init, Some(59), 60),
            ExistingSessionGate::UserInitiatedMuted
        );
        assert_eq!(
            decide_existing_session_gate(&user_init, Some(60), 60),
            ExistingSessionGate::Continue
        );
        assert_eq!(
            decide_existing_session_gate(&user_init, Some(120), 60),
            ExistingSessionGate::Continue
        );
    }
}
