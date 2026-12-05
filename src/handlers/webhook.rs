//! Webhook handlers for incoming WhatsApp and Instagram messages

use worker::*;

use crate::channel;
use crate::helpers::{generate_id, now_iso};
use crate::pipeline;
use crate::storage::*;
use crate::types::*;

fn build_user_initiated_session(recipient: &str, now: String, conversation_id: String) -> Session {
    Session {
        last_inbound_at: now,
        handoff: None,
        conversation_id,
        messages: Vec::new(),
        customer_phone: Some(recipient.to_string()),
        customer_name: None,
        ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
        safety_human_responded: false,
    }
}

fn apply_human_echo_to_session<F>(
    existing: Option<&Session>,
    recipient: &str,
    now: String,
    new_id: F,
) -> (Session, &'static str)
where
    F: FnOnce() -> String,
{
    match existing {
        Some(prev) if prev.ignored_reason == Some(ConversationIgnoreReason::SafetyViolation) => {
            let mut next = prev.clone();
            if next.conversation_id.is_empty() {
                next.conversation_id = new_id();
            }
            if next
                .customer_phone
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                next.customer_phone = Some(recipient.to_string());
            }
            next.safety_human_responded = true;
            (next, "updated")
        }
        Some(prev) if prev.ignored_reason == Some(ConversationIgnoreReason::UserInitiated) => {
            let mut next = prev.clone();
            if next.conversation_id.is_empty() {
                next.conversation_id = new_id();
            }
            next.last_inbound_at = now;
            if next
                .customer_phone
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                next.customer_phone = Some(recipient.to_string());
            }
            (next, "updated")
        }
        Some(prev) => {
            let conversation_id = if prev.conversation_id.is_empty() {
                new_id()
            } else {
                prev.conversation_id.clone()
            };
            let next = Session {
                last_inbound_at: now.clone(),
                handoff: Some(HandoffState {
                    signaled_at: now,
                    notified: true,
                    holding_replies_sent: crate::prompt::HANDOFF_HOLDING_REPLIES,
                    customer_phone: Some(recipient.to_string()),
                    customer_name: prev.customer_name.clone(),
                    reason: Some("human_replied".to_string()),
                }),
                conversation_id,
                messages: prev.messages.clone(),
                customer_phone: Some(recipient.to_string()),
                customer_name: prev.customer_name.clone(),
                ignored_reason: None,
                safety_human_responded: false,
            };
            (next, "handover")
        }
        None => {
            let session = build_user_initiated_session(recipient, now, new_id());
            (session, "new_conversation")
        }
    }
}

/// Handle /webhook/* routes
pub async fn handle_webhook(
    mut req: Request,
    env: Env,
    ctx: &Context,
    path: &str,
    method: Method,
) -> Result<Response> {
    let stripped = path
        .strip_prefix("/api/webhook")
        .or_else(|| path.strip_prefix("/webhooks"))
        .or_else(|| path.strip_prefix("/webhook"))
        .unwrap_or("");
    let path_parts: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();

    match (method, path_parts.as_slice()) {
        // Meta webhook verification (GET /webhook/whatsapp or /webhook)
        (Method::Get, []) | (Method::Get, ["whatsapp"]) => {
            let url = req.url()?;
            let query_pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();

            let verify_token = env
                .secret("WHATSAPP_VERIFY_TOKEN")
                .map(|s| s.to_string().trim().to_string())
                .unwrap_or_default();

            let mode = query_pairs.get("hub.mode").map(|s| s.trim().to_string());
            let token = query_pairs
                .get("hub.verify_token")
                .map(|s| s.trim().to_string());
            let challenge = query_pairs
                .get("hub.challenge")
                .map(|s| s.to_string())
                .unwrap_or_default();

            if mode.as_deref() == Some("subscribe")
                && !verify_token.is_empty()
                && token.as_deref() == Some(verify_token.as_str())
            {
                return Response::ok(challenge);
            }

            Response::error("Forbidden", 403)
        }

        // Incoming WhatsApp messages (POST /webhook/whatsapp or /webhook)
        (Method::Post, []) | (Method::Post, ["whatsapp"]) => {
            let sig_header = req
                .headers()
                .get("X-Hub-Signature-256")
                .ok()
                .flatten()
                .unwrap_or_default();
            let body_text = req.text().await?;

            let app_secret = env
                .secret("META_APP_SECRET")
                .map(|s| s.to_string().trim().to_string())
                .unwrap_or_default();

            let db = env.d1("DB")?;

            if app_secret.is_empty()
                || !crate::crypto::verify_meta_signature(
                    &app_secret,
                    body_text.as_bytes(),
                    sig_header.trim(),
                )
            {
                console_log!("WhatsApp webhook signature verification failed");
                let _ = save_message_raw_action(
                    &db,
                    &generate_id(),
                    &Channel::WhatsApp,
                    MessageDirection::Inbound,
                    "webhook",
                    "signature_check",
                    "system",
                    "system",
                    Some("sig_failed"),
                    None,
                )
                .await;
                return Response::error("Unauthorized", 401);
            }

            let body: WhatsAppWebhook = match serde_json::from_str(&body_text) {
                Ok(b) => b,
                Err(e) => {
                    console_log!("Failed to parse webhook body: {:?}", e);
                    return Response::ok("OK");
                }
            };

            if body.object != "whatsapp_business_account" {
                return Response::ok("OK");
            }

            for entry in &body.entry {
                for change in &entry.changes {
                    let is_messages =
                        change.field == "messages" && !change.value.messages.is_empty();
                    let is_echoes = change.field == "smb_message_echoes"
                        && !change.value.message_echoes.is_empty();
                    if !is_messages && !is_echoes {
                        continue;
                    }

                    let phone_number_id = &change.value.metadata.phone_number_id;

                    let account_id =
                        match get_whatsapp_account_by_phone(&db, phone_number_id).await? {
                            Some(id) => id,
                            None => match get_whatsapp_account_by_waba(&db, &entry.id).await? {
                                Some(id) => id,
                                None => {
                                    let _ = save_message_raw_action(
                                        &db,
                                        &generate_id(),
                                        &Channel::WhatsApp,
                                        MessageDirection::Inbound,
                                        "webhook",
                                        phone_number_id,
                                        "system",
                                        "unmatched_phone",
                                        Some("unmatched_phone"),
                                        None,
                                    )
                                    .await;
                                    continue;
                                }
                            },
                        };

                    let mut account = match get_whatsapp_account(&db, &account_id).await? {
                        Some(a) => a,
                        None => continue,
                    };

                    if account.phone_number_id != *phone_number_id && !phone_number_id.is_empty() {
                        account.phone_number_id = phone_number_id.clone();
                        let display = change.value.metadata.display_phone_number.trim();
                        if !display.is_empty() {
                            account.phone_number = display.to_string();
                        }
                        let _ = save_whatsapp_account(&db, &account).await;
                    }

                    if is_echoes {
                        for echo in &change.value.message_echoes {
                            let recipient = echo.to.trim();
                            if recipient.is_empty() {
                                continue;
                            }
                            let existing = get_conversation_session(
                                &db,
                                &account.tenant_id,
                                &Channel::WhatsApp,
                                &account.id,
                                recipient,
                            )
                            .await
                            .unwrap_or(None);
                            let now = now_iso();
                            let (session, event_kind) = apply_human_echo_to_session(
                                existing.as_ref(),
                                recipient,
                                now.clone(),
                                generate_id,
                            );
                            if let Err(e) = save_conversation_session(
                                &db,
                                &account.tenant_id,
                                &Channel::WhatsApp,
                                &account.id,
                                recipient,
                                &session,
                            )
                            .await
                            {
                                console_log!(
                                    "Failed to persist echo session for {}: {:?}",
                                    recipient,
                                    e
                                );
                            } else {
                                let bot_label = if !account.name.trim().is_empty() {
                                    account.name.clone()
                                } else {
                                    account.phone_number.clone()
                                };
                                let customer_label = session
                                    .customer_name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(recipient)
                                    .to_string();
                                crate::events_do::broadcast_tenant_event(
                                    &env,
                                    &account.tenant_id,
                                    &crate::events_do::TenantEvent {
                                        kind: event_kind.to_string(),
                                        conversation_id: session.conversation_id.clone(),
                                        account_id: account.id.clone(),
                                        customer: customer_label,
                                        bot: bot_label,
                                        at: now,
                                    },
                                )
                                .await;
                            }
                        }
                        continue;
                    }

                    // Parse into unified messages via channel adapter
                    let messages = channel::whatsapp::parse_inbound(change, &account);

                    // Dispatch each through the unified pipeline asynchronously via wait_until
                    for msg in messages {
                        let env_clone = env.clone();
                        ctx.wait_until(async move {
                            if let Err(e) = pipeline::process_inbound(&msg, &env_clone).await {
                                console_log!("Pipeline error (WhatsApp): {:?}", e);
                            }
                        });
                    }
                }
            }

            Response::ok("OK")
        }

        _ => Response::error("Not Found", 404),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_user_initiated_session_marks_ignored_and_sets_customer_phone() {
        let session = build_user_initiated_session(
            "919820099999",
            "2026-12-05T12:00:00.000Z".to_string(),
            "conv-echo-1".to_string(),
        );
        assert_eq!(
            session.ignored_reason,
            Some(ConversationIgnoreReason::UserInitiated)
        );
        assert_eq!(session.customer_phone.as_deref(), Some("919820099999"));
        assert_eq!(session.customer_name, None);
        assert_eq!(session.last_inbound_at, "2026-12-05T12:00:00.000Z");
        assert_eq!(session.conversation_id, "conv-echo-1");
        assert!(session.handoff.is_none());
        assert!(session.messages.is_empty());
        assert!(!session.safety_human_responded);
    }

    #[test]
    fn human_echo_on_active_session_hands_over_and_mutes_immediately() {
        let active = Session {
            last_inbound_at: "2026-12-05T11:30:00.000Z".to_string(),
            handoff: None,
            conversation_id: "conv-active-1".to_string(),
            messages: vec![ConversationMessage {
                role: ConversationRole::User,
                content: "Hi".to_string(),
                at: "2026-12-05T11:30:00.000Z".to_string(),
            }],
            customer_phone: Some("919820099999".to_string()),
            customer_name: Some("Asha".to_string()),
            ignored_reason: None,
            safety_human_responded: false,
        };

        let (next, kind) = apply_human_echo_to_session(
            Some(&active),
            "919820099999",
            "2026-12-05T12:00:00.000Z".to_string(),
            || "unused".to_string(),
        );
        assert_eq!(kind, "handover");
        assert_eq!(next.conversation_id, "conv-active-1");
        assert_eq!(next.last_inbound_at, "2026-12-05T12:00:00.000Z");
        assert_eq!(next.ignored_reason, None);
        assert_eq!(next.customer_name.as_deref(), Some("Asha"));
        let handoff = next.handoff.expect("handoff must be set");
        assert!(handoff.notified);
        assert_eq!(
            handoff.holding_replies_sent,
            crate::prompt::HANDOFF_HOLDING_REPLIES
        );
        assert_eq!(handoff.reason.as_deref(), Some("human_replied"));
        assert_eq!(handoff.signaled_at, "2026-12-05T12:00:00.000Z");
    }

    #[test]
    fn human_echo_on_safety_session_preserves_lock_and_sets_responded() {
        let safety = Session {
            last_inbound_at: "2026-12-05T10:00:00.000Z".to_string(),
            handoff: None,
            conversation_id: "conv-safety-1".to_string(),
            messages: vec![],
            customer_phone: Some("919820088888".to_string()),
            customer_name: Some("Meera".to_string()),
            ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
            safety_human_responded: false,
        };

        let (next, kind) = apply_human_echo_to_session(
            Some(&safety),
            "919820088888",
            "2026-12-05T12:00:00.000Z".to_string(),
            || "unused".to_string(),
        );
        assert_eq!(kind, "updated");
        assert_eq!(
            next.ignored_reason,
            Some(ConversationIgnoreReason::SafetyViolation)
        );
        assert!(next.safety_human_responded);
        assert!(next.handoff.is_none());
    }

    #[test]
    fn human_echo_without_session_creates_user_initiated() {
        let (next, kind) = apply_human_echo_to_session(
            None,
            "919820077777",
            "2026-12-05T12:00:00.000Z".to_string(),
            || "conv-new-1".to_string(),
        );
        assert_eq!(kind, "new_conversation");
        assert_eq!(next.conversation_id, "conv-new-1");
        assert_eq!(
            next.ignored_reason,
            Some(ConversationIgnoreReason::UserInitiated)
        );
        assert!(next.handoff.is_none());
    }
}
