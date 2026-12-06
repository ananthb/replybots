use wasm_bindgen::JsValue;
use worker::*;

use crate::helpers::{now_epoch_secs, now_iso};
use crate::types::{
    Channel, ConversationIgnoreReason, CreditEntry, InboundMessage, MessageAction,
    MessageDirection, OnboardingState, ReplyConfig, SafetyState, Session, Tenant, TenantBilling,
    WhatsAppAccount,
};

// ============================================================================
// Tenant D1 Operations
// ============================================================================

fn row_to_tenant(row: &serde_json::Value) -> Tenant {
    Tenant {
        id: row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        email: row
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        name: row
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        facebook_id: row
            .get("facebook_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        plan: row
            .get("plan")
            .and_then(|v| v.as_str())
            .and_then(crate::types::Plan::from_wire)
            .unwrap_or_default(),
        locale: row
            .get("locale")
            .and_then(|v| v.as_str())
            .unwrap_or("en-IN")
            .to_string(),
        currency: row
            .get("currency")
            .and_then(|v| v.as_str())
            .map(crate::locale::Currency::parse)
            .unwrap_or_default(),
        created_at: row
            .get("created_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        updated_at: row
            .get("updated_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    }
}

pub async fn get_tenant(db: &D1Database, id: &str) -> Result<Option<Tenant>> {
    let row = db
        .prepare("SELECT * FROM tenants WHERE id = ?")
        .bind(&[id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.as_ref().map(row_to_tenant))
}

pub async fn get_tenant_by_email(db: &D1Database, email: &str) -> Result<Option<Tenant>> {
    let trimmed = email.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let row = db
        .prepare("SELECT * FROM tenants WHERE email = ? COLLATE NOCASE")
        .bind(&[trimmed.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.as_ref().map(row_to_tenant))
}

pub async fn get_tenant_by_facebook_id(
    db: &D1Database,
    facebook_id: &str,
) -> Result<Option<Tenant>> {
    let row = db
        .prepare("SELECT * FROM tenants WHERE facebook_id = ?")
        .bind(&[facebook_id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.as_ref().map(row_to_tenant))
}

pub async fn save_tenant(db: &D1Database, tenant: &Tenant) -> Result<()> {
    let email_val: JsValue = if tenant.email.trim().is_empty() {
        JsValue::NULL
    } else {
        tenant.email.trim().into()
    };
    let name_val: JsValue = match &tenant.name {
        Some(n) => n.as_str().into(),
        None => JsValue::NULL,
    };
    let fb_val: JsValue = match &tenant.facebook_id {
        Some(fb) => fb.as_str().into(),
        None => JsValue::NULL,
    };
    db.prepare(
        "INSERT INTO tenants (id, email, name, facebook_id, plan, locale, currency, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           email = excluded.email,
           name = excluded.name,
           facebook_id = excluded.facebook_id,
           plan = excluded.plan,
           locale = excluded.locale,
           currency = excluded.currency,
           updated_at = excluded.updated_at",
    )
    .bind(&[
        tenant.id.as_str().into(),
        email_val,
        name_val,
        fb_val,
        tenant.plan.as_str().into(),
        tenant.locale.as_str().into(),
        tenant.currency.as_str().into(),
        tenant.created_at.as_str().into(),
        tenant.updated_at.as_str().into(),
    ])?
    .run()
    .await?;
    Ok(())
}

/// Persist the Meta Facebook user ID on a tenant so `/data-deletion` can
/// locate and delete their data on Meta callback.
pub async fn set_tenant_facebook_id(
    db: &D1Database,
    tenant_id: &str,
    facebook_id: &str,
) -> Result<()> {
    db.prepare("UPDATE tenants SET facebook_id = ?, updated_at = datetime('now') WHERE id = ?")
        .bind(&[facebook_id.into(), tenant_id.into()])?
        .run()
        .await?;
    Ok(())
}

// ============================================================================
// Session D1 Operations
// ============================================================================

pub async fn save_session(
    db: &D1Database,
    token: &str,
    tenant_id: &str,
    ttl_seconds: u64,
) -> Result<()> {
    let now = now_epoch_secs();
    let expires_at = now + (ttl_seconds as i64);
    let created_at = now_iso();
    let _ = db
        .prepare("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(&[JsValue::from(now as f64)])?
        .run()
        .await;
    db.prepare(
        "INSERT INTO sessions (token, tenant_id, expires_at, created_at)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(token) DO UPDATE SET
           tenant_id = excluded.tenant_id,
           expires_at = excluded.expires_at,
           created_at = excluded.created_at",
    )
    .bind(&[
        token.into(),
        tenant_id.into(),
        JsValue::from(expires_at as f64),
        created_at.as_str().into(),
    ])?
    .run()
    .await?;
    Ok(())
}

pub async fn get_session(db: &D1Database, token: &str) -> Result<Option<String>> {
    let now = now_epoch_secs();
    let row = db
        .prepare("SELECT tenant_id FROM sessions WHERE token = ? AND expires_at > ?")
        .bind(&[token.into(), JsValue::from(now as f64)])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.and_then(|r| {
        r.get("tenant_id")
            .and_then(|v| v.as_str())
            .map(String::from)
    }))
}

pub async fn delete_session(db: &D1Database, token: &str) -> Result<()> {
    db.prepare("DELETE FROM sessions WHERE token = ?")
        .bind(&[token.into()])?
        .run()
        .await?;
    Ok(())
}

// ============================================================================
// WhatsApp Signup State D1 Operations
// ============================================================================

pub async fn save_signup_state(
    db: &D1Database,
    state: &str,
    tenant_id: &str,
    ttl_seconds: u64,
) -> Result<()> {
    let now = now_epoch_secs();
    let expires_at = now + (ttl_seconds as i64);
    let _ = db
        .prepare("DELETE FROM signup_states WHERE expires_at <= ?")
        .bind(&[JsValue::from(now as f64)])?
        .run()
        .await;
    db.prepare(
        "INSERT INTO signup_states (state, tenant_id, expires_at)
         VALUES (?, ?, ?)
         ON CONFLICT(state) DO UPDATE SET
           tenant_id = excluded.tenant_id,
           expires_at = excluded.expires_at",
    )
    .bind(&[
        state.into(),
        tenant_id.into(),
        JsValue::from(expires_at as f64),
    ])?
    .run()
    .await?;
    Ok(())
}

pub async fn take_signup_state(db: &D1Database, state: &str) -> Result<Option<String>> {
    let now = now_epoch_secs();
    let row = db
        .prepare("SELECT tenant_id FROM signup_states WHERE state = ? AND expires_at > ?")
        .bind(&[state.into(), JsValue::from(now as f64)])?
        .first::<serde_json::Value>(None)
        .await?;
    if row.is_some() {
        let _ = db
            .prepare("DELETE FROM signup_states WHERE state = ?")
            .bind(&[state.into()])?
            .run()
            .await;
    }
    Ok(row.and_then(|r| {
        r.get("tenant_id")
            .and_then(|v| v.as_str())
            .map(String::from)
    }))
}

// ============================================================================
// WhatsApp Account D1 Operations
// ============================================================================

fn row_to_whatsapp_account(row: &serde_json::Value) -> WhatsAppAccount {
    let created_at = row
        .get("created_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let reply_json = row
        .get("reply_json")
        .and_then(|v| v.as_str())
        .unwrap_or("{}");
    let auto_reply: ReplyConfig = serde_json::from_str(reply_json).unwrap_or_default();
    let canned_safety_json = row
        .get("canned_safety_json")
        .and_then(|v| v.as_str())
        .unwrap_or("{}");
    let canned_safety: SafetyState = serde_json::from_str(canned_safety_json).unwrap_or_default();

    WhatsAppAccount {
        id: row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        tenant_id: row
            .get("tenant_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        name: row
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        phone_number: row
            .get("display_phone_number")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        phone_number_id: row
            .get("phone_number_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        waba_id: row
            .get("waba_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        auto_reply,
        canned_safety,
        created_at: created_at.clone(),
        updated_at: created_at,
    }
}

pub async fn get_whatsapp_account(db: &D1Database, id: &str) -> Result<Option<WhatsAppAccount>> {
    let row = db
        .prepare("SELECT * FROM whatsapp_accounts WHERE id = ?")
        .bind(&[id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.as_ref().map(row_to_whatsapp_account))
}

pub async fn save_whatsapp_account(db: &D1Database, account: &WhatsAppAccount) -> Result<()> {
    let reply_json = serde_json::to_string(&account.auto_reply)
        .map_err(|e| Error::from(format!("JSON error: {e}")))?;
    let canned_safety_json = serde_json::to_string(&account.canned_safety)
        .map_err(|e| Error::from(format!("JSON error: {e}")))?;
    let waba_val: JsValue = match &account.waba_id {
        Some(w) if !w.is_empty() => w.as_str().into(),
        _ => JsValue::NULL,
    };
    let created_at = if account.created_at.is_empty() {
        now_iso()
    } else {
        account.created_at.clone()
    };

    db.prepare(
        "INSERT INTO whatsapp_accounts (id, tenant_id, name, phone_number_id, display_phone_number, waba_id, reply_json, canned_safety_json, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           tenant_id = excluded.tenant_id,
           name = excluded.name,
           phone_number_id = excluded.phone_number_id,
           display_phone_number = excluded.display_phone_number,
           waba_id = excluded.waba_id,
           reply_json = excluded.reply_json,
           canned_safety_json = excluded.canned_safety_json",
    )
    .bind(&[
        account.id.as_str().into(),
        account.tenant_id.as_str().into(),
        account.name.as_str().into(),
        account.phone_number_id.as_str().into(),
        account.phone_number.as_str().into(),
        waba_val,
        reply_json.as_str().into(),
        canned_safety_json.as_str().into(),
        created_at.as_str().into(),
    ])?
    .run()
    .await?;
    Ok(())
}

pub async fn delete_whatsapp_account(db: &D1Database, tenant_id: &str, id: &str) -> Result<()> {
    db.prepare("DELETE FROM whatsapp_accounts WHERE id = ? AND tenant_id = ?")
        .bind(&[id.into(), tenant_id.into()])?
        .run()
        .await?;
    Ok(())
}

pub async fn list_whatsapp_accounts(
    db: &D1Database,
    tenant_id: &str,
) -> Result<Vec<WhatsAppAccount>> {
    let rows = db
        .prepare("SELECT * FROM whatsapp_accounts WHERE tenant_id = ? ORDER BY created_at DESC")
        .bind(&[tenant_id.into()])?
        .all()
        .await?
        .results::<serde_json::Value>()?;
    Ok(rows.iter().map(row_to_whatsapp_account).collect())
}

pub async fn get_whatsapp_account_by_phone(
    db: &D1Database,
    phone_number_id: &str,
) -> Result<Option<String>> {
    let row = db
        .prepare("SELECT id FROM whatsapp_accounts WHERE phone_number_id = ?")
        .bind(&[phone_number_id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.and_then(|r| r.get("id").and_then(|v| v.as_str()).map(String::from)))
}

pub async fn get_waba_id_by_phone_number_id(
    db: &D1Database,
    phone_number_id: &str,
) -> Result<Option<String>> {
    if phone_number_id.trim().is_empty() {
        return Ok(None);
    }
    let row = db
        .prepare("SELECT waba_id FROM whatsapp_accounts WHERE phone_number_id = ? LIMIT 1")
        .bind(&[phone_number_id.trim().into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row
        .and_then(|r| r.get("waba_id").and_then(|v| v.as_str()).map(String::from))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

pub async fn get_whatsapp_account_by_waba(
    db: &D1Database,
    waba_id: &str,
) -> Result<Option<String>> {
    if waba_id.trim().is_empty() {
        return Ok(None);
    }
    let row = db
        .prepare(
            "SELECT id FROM whatsapp_accounts WHERE waba_id = ? ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&[waba_id.trim().into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.and_then(|r| r.get("id").and_then(|v| v.as_str()).map(String::from)))
}

// ============================================================================
// Channel Reply Config Abstraction
// ============================================================================

/// Reply config + safety verdict for any channel account.
pub struct ChannelReplyInfo {
    pub config: ReplyConfig,
    pub canned_safety: SafetyState,
}

/// Look up a channel account's `ReplyConfig` and canned-reply safety verdict.
pub async fn get_channel_reply_info(
    db: &D1Database,
    channel: &Channel,
    account_id: &str,
) -> Result<Option<ChannelReplyInfo>> {
    match channel {
        Channel::WhatsApp => {
            Ok(get_whatsapp_account(db, account_id)
                .await?
                .map(|a| ChannelReplyInfo {
                    config: a.auto_reply,
                    canned_safety: a.canned_safety,
                }))
        }
    }
}

/// Look up a channel account's `ReplyConfig` without leaking channel-specific
/// storage lookups into the pipeline.
pub async fn get_channel_reply_config(
    db: &D1Database,
    channel: &Channel,
    account_id: &str,
) -> Result<Option<ReplyConfig>> {
    Ok(get_channel_reply_info(db, channel, account_id)
        .await?
        .map(|info| info.config))
}

// ============================================================================
// Delete All Tenant Data
// ============================================================================

pub async fn delete_tenant_data(db: &D1Database, tenant_id: &str) -> Result<()> {
    for table in &[
        "whatsapp_accounts",
        "tenant_onboarding",
        "sessions",
        "signup_states",
        "messages",
        "tenant_billing",
    ] {
        let query = format!("DELETE FROM {} WHERE tenant_id = ?", table);
        let stmt = db.prepare(&query);
        if let Err(e) = stmt.bind(&[tenant_id.into()])?.run().await {
            console_log!("Failed to delete from {}: {:?}", table, e);
        }
    }

    let (lower, upper) = colon_prefix_range(&format!("convsession:{tenant_id}:"));
    if let Err(e) = db
        .prepare("DELETE FROM conversation_sessions WHERE session_key >= ? AND session_key < ?")
        .bind(&[lower.as_str().into(), upper.as_str().into()])?
        .run()
        .await
    {
        console_log!("Failed to delete from conversation_sessions: {:?}", e);
    }

    // Nullify tenant_id in payments. The row stays for dispute and tax records.
    if let Err(e) = db
        .prepare("UPDATE payments SET tenant_id = NULL WHERE tenant_id = ?")
        .bind(&[tenant_id.into()])?
        .run()
        .await
    {
        console_log!("Failed to nullify tenant in payments: {:?}", e);
    }

    db.prepare("DELETE FROM tenants WHERE id = ?")
        .bind(&[tenant_id.into()])?
        .run()
        .await?;

    Ok(())
}

// ============================================================================
// Unified Message Storage
// ============================================================================

/// Save a unified message to D1. No message content stored: metadata only.
#[allow(clippy::too_many_arguments)]
pub async fn save_message(
    db: &D1Database,
    id: &str,
    channel: &Channel,
    direction: MessageDirection,
    sender: &str,
    recipient: &str,
    tenant_id: &str,
    channel_account_id: &str,
    action_taken: Option<MessageAction>,
    conversation_id: Option<&str>,
) -> Result<()> {
    save_message_raw_action(
        db,
        id,
        channel,
        direction,
        sender,
        recipient,
        tenant_id,
        channel_account_id,
        action_taken.map(|a| a.as_str()),
        conversation_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn save_message_raw_action(
    db: &D1Database,
    id: &str,
    channel: &Channel,
    direction: MessageDirection,
    sender: &str,
    recipient: &str,
    tenant_id: &str,
    channel_account_id: &str,
    action_taken: Option<&str>,
    conversation_id: Option<&str>,
) -> Result<()> {
    let stmt = db.prepare(
        "INSERT INTO messages (id, channel, direction, sender, recipient, tenant_id, channel_account_id, action_taken, conversation_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    );
    stmt.bind(&[
        id.into(),
        channel.as_str().into(),
        direction.as_str().into(),
        sender.into(),
        recipient.into(),
        tenant_id.into(),
        channel_account_id.into(),
        action_taken.map(JsValue::from).unwrap_or(JsValue::null()),
        conversation_id
            .map(JsValue::from)
            .unwrap_or(JsValue::null()),
    ])?
    .run()
    .await?;
    Ok(())
}

pub async fn save_inbound_message(
    db: &D1Database,
    msg: &InboundMessage,
    action_taken: Option<MessageAction>,
) -> Result<()> {
    save_message(
        db,
        &msg.id,
        &msg.channel,
        MessageDirection::Inbound,
        &msg.sender,
        &msg.recipient,
        &msg.tenant_id,
        &msg.channel_account_id,
        action_taken,
        None,
    )
    .await
}

pub async fn update_message_conversation_id(
    db: &D1Database,
    message_id: &str,
    conversation_id: &str,
) -> Result<()> {
    let stmt = db.prepare("UPDATE messages SET conversation_id = ? WHERE id = ?");
    stmt.bind(&[conversation_id.into(), message_id.into()])?
        .run()
        .await?;
    Ok(())
}

/// Skip reply jobs whose reservation or final result already exists.
pub async fn has_message(db: &D1Database, id: &str) -> Result<bool> {
    let row = db
        .prepare("SELECT 1 AS found FROM messages WHERE id = ? LIMIT 1")
        .bind(&[id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.is_some())
}

pub async fn get_reply_action(db: &D1Database, id: &str) -> Result<Option<String>> {
    db.prepare("SELECT action_taken FROM messages WHERE id = ?")
        .bind(&[id.into()])?
        .first::<String>(Some("action_taken"))
        .await
}

/// Claim notification fan-out once without storing any additional customer metadata.
pub async fn claim_reply_failure_alert(db: &D1Database, message: &InboundMessage) -> Result<bool> {
    let alert_id = format!("reply-failure-alert:{}", message.id);
    let inserted = db
        .prepare(
            "INSERT INTO messages
                 (id, channel, direction, sender, recipient, tenant_id, channel_account_id, action_taken)
             VALUES (?, ?, 'outbound', '', '', ?, ?, 'reply_failure_alert')
             ON CONFLICT(id) DO NOTHING
             RETURNING id",
        )
        .bind(&[
            alert_id.into(),
            message.channel.as_str().into(),
            message.tenant_id.as_str().into(),
            message.channel_account_id.as_str().into(),
        ])?
        .first::<String>(Some("id"))
        .await?;
    Ok(inserted.is_some())
}

/// Reserve a reply before charging or dispatching. A duplicate job cannot
/// insert the same ID, even while the original delivery is still in progress.
pub async fn reserve_reply(
    db: &D1Database,
    id: &str,
    msg: &InboundMessage,
    conversation_id: &str,
) -> Result<bool> {
    let inserted = db
        .prepare(
            "INSERT INTO messages
                 (id, channel, direction, sender, recipient, tenant_id,
                  channel_account_id, action_taken, conversation_id)
             VALUES (?, ?, 'outbound', ?, ?, ?, ?, 'reply_dispatch_pending', ?)
             ON CONFLICT(id) DO NOTHING
             RETURNING id",
        )
        .bind(&[
            id.into(),
            msg.channel.as_str().into(),
            msg.recipient.as_str().into(),
            msg.sender.as_str().into(),
            msg.tenant_id.as_str().into(),
            msg.channel_account_id.as_str().into(),
            conversation_id.into(),
        ])?
        .first::<String>(Some("id"))
        .await?;
    Ok(inserted.is_some())
}

pub async fn release_reply(db: &D1Database, id: &str) -> Result<()> {
    db.prepare("DELETE FROM messages WHERE id = ? AND action_taken = 'reply_dispatch_pending'")
        .bind(&[id.into()])?
        .run()
        .await?;
    Ok(())
}

pub async fn finish_reply(db: &D1Database, id: &str, action: &str) -> Result<()> {
    db.prepare("UPDATE messages SET action_taken = ? WHERE id = ? AND action_taken = 'reply_dispatch_pending'")
        .bind(&[action.into(), id.into()])?
        .run()
        .await?;
    Ok(())
}

// ============================================================================
// Conversation Sessions (D1)
// ============================================================================

const SESSION_TTL: i64 = 24 * 60 * 60;
pub const SAFETY_LOCK_TTL: i64 = 100 * 365 * 24 * 60 * 60;

/// Compute the D1 `expires_at` epoch timestamp for a conversation session.
/// Safety-blocked sessions never expire automatically — they remain locked
/// until a human explicitly marks them safe.
pub fn session_expires_at(state: &Session, now_secs: i64) -> i64 {
    if state.ignored_reason == Some(ConversationIgnoreReason::SafetyViolation) {
        now_secs + SAFETY_LOCK_TTL
    } else {
        now_secs + SESSION_TTL
    }
}

fn conversation_session_key(
    tenant_id: &str,
    channel: &Channel,
    channel_account_id: &str,
    conversation_key: &str,
) -> String {
    let channel_str = channel.as_str();
    let key_hash = crate::helpers::sha256_hex(conversation_key);
    format!("convsession:{tenant_id}:{channel_str}:{channel_account_id}:{key_hash}")
}

/// Convert a colon-terminated key prefix into an inclusive lower bound and
/// exclusive upper bound for a `session_key >= ? AND session_key < ?` range
/// scan.
///
/// Cloudflare D1 enforces a 50-byte `SQLITE_MAX_LIKE_PATTERN_LENGTH` limit,
/// which causes `LIKE 'convsession:<uuid>:...'` queries to fail with
/// `LIKE or GLOB pattern too complex`. A B-tree range scan avoids `LIKE`
/// entirely and uses the `session_key` primary key index.
fn colon_prefix_range(prefix: &str) -> (String, String) {
    debug_assert!(prefix.ends_with(':'));
    let mut upper = prefix[..prefix.len() - 1].to_string();
    upper.push(';'); // ASCII ':' (0x3A) + 1 == ';' (0x3B)
    (prefix.to_string(), upper)
}

fn channel_account_session_range(
    tenant_id: &str,
    channel: &Channel,
    channel_account_id: &str,
) -> (String, String) {
    let channel_str = channel.as_str();
    colon_prefix_range(&format!(
        "convsession:{tenant_id}:{channel_str}:{channel_account_id}:"
    ))
}

/// Delete all conversation sessions (including active handoff cooldowns) for a
/// specific `(tenant_id, channel, channel_account_id)` without touching other
/// accounts or tenants.
pub async fn clear_channel_account_sessions(
    db: &D1Database,
    tenant_id: &str,
    channel: &Channel,
    channel_account_id: &str,
) -> Result<()> {
    let (lower, upper) = channel_account_session_range(tenant_id, channel, channel_account_id);
    db.prepare("DELETE FROM conversation_sessions WHERE session_key >= ? AND session_key < ?")
        .bind(&[lower.as_str().into(), upper.as_str().into()])?
        .run()
        .await?;
    Ok(())
}

pub async fn get_conversation_session(
    db: &D1Database,
    tenant_id: &str,
    channel: &Channel,
    channel_account_id: &str,
    conversation_key: &str,
) -> Result<Option<Session>> {
    let key = conversation_session_key(tenant_id, channel, channel_account_id, conversation_key);
    let now = now_epoch_secs();
    let row = db
        .prepare("SELECT session_json FROM conversation_sessions WHERE session_key = ? AND expires_at > ?")
        .bind(&[key.as_str().into(), JsValue::from(now as f64)])?
        .first::<serde_json::Value>(None)
        .await?;
    let Some(json_str) = row
        .as_ref()
        .and_then(|r| r.get("session_json"))
        .and_then(|v| v.as_str())
    else {
        return Ok(None);
    };
    let session = serde_json::from_str::<Session>(json_str)
        .map_err(|e| Error::from(format!("JSON error: {e}")))?;
    Ok(Some(session))
}

pub async fn save_conversation_session(
    db: &D1Database,
    tenant_id: &str,
    channel: &Channel,
    channel_account_id: &str,
    conversation_key: &str,
    state: &Session,
) -> Result<()> {
    let key = conversation_session_key(tenant_id, channel, channel_account_id, conversation_key);
    let json = serde_json::to_string(state).map_err(|e| Error::from(format!("JSON error: {e}")))?;
    let now = now_epoch_secs();
    let expires_at = session_expires_at(state, now);
    let updated_at = now_iso();
    let _ = db
        .prepare("DELETE FROM conversation_sessions WHERE expires_at <= ?")
        .bind(&[JsValue::from(now as f64)])?
        .run()
        .await;
    db.prepare(
        "INSERT INTO conversation_sessions (session_key, session_json, expires_at, updated_at)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(session_key) DO UPDATE SET
           session_json = excluded.session_json,
           expires_at = excluded.expires_at,
           updated_at = excluded.updated_at",
    )
    .bind(&[
        key.as_str().into(),
        json.as_str().into(),
        JsValue::from(expires_at as f64),
        updated_at.as_str().into(),
    ])?
    .run()
    .await?;
    Ok(())
}

/// Per-number activity counters derived from `conversation_sessions` and `messages`.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountStats {
    pub active_sessions: u64,
    pub credits_used: u64,
    pub pending_handovers: u64,
}

fn json_u64(row: &serde_json::Value, key: &str) -> u64 {
    row.get(key)
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_i64().map(|n| n.max(0) as u64))
                .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
        })
        .unwrap_or(0)
}

pub async fn get_account_stats(
    db: &D1Database,
    tenant_id: &str,
    channel: &Channel,
    channel_account_id: &str,
) -> Result<AccountStats> {
    let (lower, upper) = channel_account_session_range(tenant_id, channel, channel_account_id);
    let now = now_epoch_secs();
    let sess_row = db
        .prepare(
            "SELECT
               COUNT(*) AS active_sessions,
               COALESCE(SUM(CASE WHEN json_extract(session_json, '$.handoff') IS NOT NULL THEN 1 ELSE 0 END), 0) AS pending_handovers
             FROM conversation_sessions
             WHERE session_key >= ? AND session_key < ? AND expires_at > ?",
        )
        .bind(&[
            lower.as_str().into(),
            upper.as_str().into(),
            JsValue::from(now as f64),
        ])?
        .first::<serde_json::Value>(None)
        .await?;

    let (active_sessions, pending_handovers) = match sess_row.as_ref() {
        Some(r) => (
            json_u64(r, "active_sessions"),
            json_u64(r, "pending_handovers"),
        ),
        None => (0, 0),
    };

    let msg_row = db
        .prepare(
            "SELECT COUNT(*) AS credits_used
             FROM messages
             WHERE tenant_id = ?
               AND channel = ?
               AND channel_account_id = ?
               AND direction = 'outbound'
               AND action_taken = 'auto_reply'",
        )
        .bind(&[
            tenant_id.into(),
            channel.as_str().into(),
            channel_account_id.into(),
        ])?
        .first::<serde_json::Value>(None)
        .await?;

    let credits_used = msg_row
        .as_ref()
        .map(|r| json_u64(r, "credits_used"))
        .unwrap_or(0);

    Ok(AccountStats {
        active_sessions,
        credits_used,
        pending_handovers,
    })
}

/// Extract `(account_id, key_hash)` from a WhatsApp conversation session key
/// belonging to `tenant_id`.
pub fn parse_whatsapp_session_key<'a>(
    session_key: &'a str,
    tenant_id: &str,
) -> Option<(&'a str, &'a str)> {
    let prefix = format!("convsession:{tenant_id}:whatsapp:");
    let rest = session_key.strip_prefix(&prefix)?;
    let (account_id, key_hash) = rest.split_once(':')?;
    if account_id.is_empty() || key_hash.is_empty() || key_hash.contains(':') {
        return None;
    }
    Some((account_id, key_hash))
}

/// Metadata-only handover record loaded from `conversation_sessions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingHandoverRecord {
    pub id: String,
    pub account_id: String,
    pub customer_phone: Option<String>,
    pub customer_name: Option<String>,
    pub signaled_at: String,
    pub holding_replies_sent: u32,
    pub reason: Option<String>,
}

/// Metadata-only conversation record loaded from `conversation_sessions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationRecord {
    pub id: String,
    pub account_id: String,
    pub customer_phone: Option<String>,
    pub customer_name: Option<String>,
    pub status: Option<&'static str>,
    pub last_inbound_at: String,
    pub signaled_at: Option<String>,
    pub holding_replies_sent: u32,
    pub reason: Option<String>,
    pub expired: bool,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationPage {
    pub items: Vec<ConversationRecord>,
    pub total: usize,
    pub pending_handovers: usize,
    pub has_more: bool,
}

/// Compute the display status badge for a conversation session.
/// Expired rows (`expires_at <= now_secs`) return `None` (unlabeled).
pub fn classify_conversation_status(
    session: &Session,
    expires_at: i64,
    now_secs: i64,
) -> Option<&'static str> {
    if expires_at <= now_secs {
        return None;
    }
    if session.handoff.is_some() {
        Some("handover")
    } else if session.ignored_reason == Some(ConversationIgnoreReason::SafetyViolation) {
        Some("ignored_safety")
    } else if session.ignored_reason == Some(ConversationIgnoreReason::UserInitiated) {
        Some("ignored")
    } else {
        Some("active")
    }
}

/// Filter, sort (`last_inbound_at DESC`, fallback `updated_at DESC`), count, and
/// paginate conversation records.
pub fn paginate_conversations(
    mut records: Vec<ConversationRecord>,
    include_expired: bool,
    offset: usize,
    limit: usize,
) -> ConversationPage {
    if !include_expired {
        records.retain(|r| r.status.is_some());
    }

    records.sort_by(|a, b| {
        let a_ts = if a.last_inbound_at.is_empty() {
            a.updated_at.as_str()
        } else {
            a.last_inbound_at.as_str()
        };
        let b_ts = if b.last_inbound_at.is_empty() {
            b.updated_at.as_str()
        } else {
            b.last_inbound_at.as_str()
        };
        b_ts.cmp(a_ts).then_with(|| a.id.cmp(&b.id))
    });

    let total = records.len();
    let pending_handovers = records
        .iter()
        .filter(|r| r.status == Some("handover"))
        .count();

    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let items = records[start..end].to_vec();
    let has_more = end < total;

    ConversationPage {
        items,
        total,
        pending_handovers,
        has_more,
    }
}

fn json_i64(row: &serde_json::Value, key: &str) -> i64 {
    row.get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

pub async fn list_conversations(
    db: &D1Database,
    tenant_id: &str,
    include_expired: bool,
    offset: usize,
    limit: usize,
) -> Result<ConversationPage> {
    let (lower, upper) = colon_prefix_range(&format!("convsession:{tenant_id}:whatsapp:"));
    let now = now_epoch_secs();
    let rows = db
        .prepare(
            "SELECT session_key, session_json, expires_at, updated_at
             FROM conversation_sessions
             WHERE session_key >= ? AND session_key < ?",
        )
        .bind(&[lower.as_str().into(), upper.as_str().into()])?
        .all()
        .await?
        .results::<serde_json::Value>()?;

    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(session_key) = row.get("session_key").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some((account_id, key_hash)) = parse_whatsapp_session_key(session_key, tenant_id)
        else {
            continue;
        };
        let Some(json_str) = row.get("session_json").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(session) = serde_json::from_str::<Session>(json_str) else {
            continue;
        };
        let expires_at = json_i64(&row, "expires_at");
        let updated_at = row
            .get("updated_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let status = classify_conversation_status(&session, expires_at, now);
        if !include_expired && status.is_none() {
            continue;
        }

        let id = if !session.conversation_id.is_empty() {
            session.conversation_id.clone()
        } else {
            key_hash.to_string()
        };

        let handoff = session.handoff.as_ref();
        let raw_phone = session
            .customer_phone
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .or_else(|| {
                handoff
                    .and_then(|h| h.customer_phone.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
            });
        let customer_phone = match raw_phone {
            Some(phone) => Some(phone),
            None => get_inbound_sender_for_conversation(db, tenant_id, &session.conversation_id)
                .await
                .unwrap_or(None),
        };
        let customer_name = session
            .customer_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .or_else(|| {
                handoff
                    .and_then(|h| h.customer_name.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
            });

        let last_inbound_at = if !session.last_inbound_at.is_empty() {
            session.last_inbound_at
        } else {
            updated_at.clone()
        };

        records.push(ConversationRecord {
            id,
            account_id: account_id.to_string(),
            customer_phone,
            customer_name,
            status,
            last_inbound_at,
            signaled_at: handoff.map(|h| h.signaled_at.clone()),
            holding_replies_sent: handoff.map(|h| h.holding_replies_sent).unwrap_or(0),
            reason: handoff.and_then(|h| h.reason.clone()),
            expired: expires_at <= now,
            updated_at,
        });
    }

    Ok(paginate_conversations(
        records,
        include_expired,
        offset,
        limit,
    ))
}

pub async fn get_inbound_sender_for_conversation(
    db: &D1Database,
    tenant_id: &str,
    conversation_id: &str,
) -> Result<Option<String>> {
    if conversation_id.is_empty() {
        return Ok(None);
    }
    let row = db
        .prepare(
            "SELECT sender FROM messages
             WHERE tenant_id = ? AND conversation_id = ? AND direction = 'inbound'
             LIMIT 1",
        )
        .bind(&[tenant_id.into(), conversation_id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row.and_then(|r| {
        r.get("sender")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    }))
}

pub async fn list_pending_handovers(
    db: &D1Database,
    tenant_id: &str,
) -> Result<Vec<PendingHandoverRecord>> {
    let (lower, upper) = colon_prefix_range(&format!("convsession:{tenant_id}:whatsapp:"));
    let now = now_epoch_secs();
    let rows = db
        .prepare(
            "SELECT session_key, session_json
             FROM conversation_sessions
             WHERE session_key >= ? AND session_key < ?
               AND expires_at > ?
               AND json_extract(session_json, '$.handoff') IS NOT NULL",
        )
        .bind(&[
            lower.as_str().into(),
            upper.as_str().into(),
            JsValue::from(now as f64),
        ])?
        .all()
        .await?
        .results::<serde_json::Value>()?;

    let mut records = Vec::new();
    for row in rows {
        let Some(session_key) = row.get("session_key").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some((account_id, key_hash)) = parse_whatsapp_session_key(session_key, tenant_id)
        else {
            continue;
        };
        let Some(json_str) = row.get("session_json").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(session) = serde_json::from_str::<Session>(json_str) else {
            continue;
        };
        let Some(handoff) = session.handoff else {
            continue;
        };

        let id = if !session.conversation_id.is_empty() {
            session.conversation_id.clone()
        } else {
            key_hash.to_string()
        };

        let customer_phone = match handoff.customer_phone {
            Some(phone) if !phone.trim().is_empty() => Some(phone),
            _ => get_inbound_sender_for_conversation(db, tenant_id, &session.conversation_id)
                .await
                .unwrap_or(None),
        };

        records.push(PendingHandoverRecord {
            id,
            account_id: account_id.to_string(),
            customer_phone,
            customer_name: handoff.customer_name,
            signaled_at: handoff.signaled_at,
            holding_replies_sent: handoff.holding_replies_sent,
            reason: handoff.reason,
        });
    }

    records.sort_by(|a, b| b.signaled_at.cmp(&a.signaled_at));
    Ok(records)
}

fn handover_resolve_bounds(tenant_id: &str, handover_id: &str) -> (String, String, String) {
    let (lower, upper) = colon_prefix_range(&format!("convsession:{tenant_id}:whatsapp:"));
    let suffix = format!(":{handover_id}");
    (lower, upper, suffix)
}

/// Clear a pending handover by deleting its `conversation_sessions` row so the
/// bot resumes normal replies immediately.
pub async fn resolve_handover(db: &D1Database, tenant_id: &str, handover_id: &str) -> Result<()> {
    let (lower, upper, suffix) = handover_resolve_bounds(tenant_id, handover_id);
    db.prepare(
        "DELETE FROM conversation_sessions
         WHERE session_key >= ? AND session_key < ?
           AND (
             json_extract(session_json, '$.conversation_id') = ?
             OR substr(session_key, -length(?)) = ?
           )",
    )
    .bind(&[
        lower.as_str().into(),
        upper.as_str().into(),
        handover_id.into(),
        suffix.as_str().into(),
        suffix.as_str().into(),
    ])?
    .run()
    .await?;
    Ok(())
}

// ============================================================================
// Onboarding State (D1)
// ============================================================================

pub async fn get_onboarding(db: &D1Database, tenant_id: &str) -> Result<OnboardingState> {
    let row = db
        .prepare("SELECT state_json FROM tenant_onboarding WHERE tenant_id = ?")
        .bind(&[tenant_id.into()])?
        .first::<serde_json::Value>(None)
        .await?;
    match row
        .as_ref()
        .and_then(|r| r.get("state_json"))
        .and_then(|v| v.as_str())
    {
        Some(json_str) => serde_json::from_str::<OnboardingState>(json_str)
            .map_err(|e| Error::from(format!("JSON error: {e}"))),
        None => Ok(OnboardingState::default()),
    }
}

pub async fn save_onboarding(
    db: &D1Database,
    tenant_id: &str,
    state: &OnboardingState,
) -> Result<()> {
    let json = serde_json::to_string(state).map_err(|e| Error::from(format!("JSON error: {e}")))?;
    let updated_at = now_iso();
    db.prepare(
        "INSERT INTO tenant_onboarding (tenant_id, state_json, updated_at)
         VALUES (?, ?, ?)
         ON CONFLICT(tenant_id) DO UPDATE SET
           state_json = excluded.state_json,
           updated_at = excluded.updated_at",
    )
    .bind(&[
        tenant_id.into(),
        json.as_str().into(),
        updated_at.as_str().into(),
    ])?
    .run()
    .await?;
    Ok(())
}

// ============================================================================
// Rate Limits (D1)
// ============================================================================

/// Share a fixed hourly budget across preview branches using the preview D1.
pub async fn take_preview_reply_slot(db: &D1Database) -> Result<bool> {
    let now = now_epoch_secs();
    let count = db
        .prepare(
            "INSERT INTO rate_limits (bucket_key, count, expires_at)
             VALUES ('preview:reply-simulator', 1, ?)
             ON CONFLICT(bucket_key) DO UPDATE SET
                 count = CASE WHEN expires_at <= ? THEN 1 ELSE count + 1 END,
                 expires_at = CASE WHEN expires_at <= ? THEN excluded.expires_at ELSE expires_at END
             WHERE expires_at <= ? OR count < 20
             RETURNING count",
        )
        .bind(&[
            JsValue::from((now + 3_600) as f64),
            JsValue::from(now as f64),
            JsValue::from(now as f64),
            JsValue::from(now as f64),
        ])?
        .first::<i64>(Some("count"))
        .await?;
    Ok(count.is_some())
}

pub async fn get_rate_limit(db: &D1Database, bucket_key: &str) -> Result<i64> {
    let now = now_epoch_secs();
    let row = db
        .prepare("SELECT count FROM rate_limits WHERE bucket_key = ? AND expires_at > ?")
        .bind(&[bucket_key.into(), JsValue::from(now as f64)])?
        .first::<serde_json::Value>(None)
        .await?;
    Ok(row
        .and_then(|r| r.get("count").and_then(|v| v.as_i64()))
        .unwrap_or(0))
}

pub async fn put_rate_limit(
    db: &D1Database,
    bucket_key: &str,
    count: i64,
    ttl_seconds: u64,
) -> Result<()> {
    let now = now_epoch_secs();
    let expires_at = now + (ttl_seconds as i64);
    let _ = db
        .prepare("DELETE FROM rate_limits WHERE expires_at <= ?")
        .bind(&[JsValue::from(now as f64)])?
        .run()
        .await;
    db.prepare(
        "INSERT INTO rate_limits (bucket_key, count, expires_at)
         VALUES (?, ?, ?)
         ON CONFLICT(bucket_key) DO UPDATE SET
           count = excluded.count,
           expires_at = excluded.expires_at",
    )
    .bind(&[
        bucket_key.into(),
        JsValue::from(count as f64),
        JsValue::from(expires_at as f64),
    ])?
    .run()
    .await?;
    Ok(())
}

// ============================================================================
// Billing Storage
// ============================================================================

pub async fn get_tenant_billing(db: &D1Database, tenant_id: &str) -> Result<TenantBilling> {
    let stmt =
        db.prepare("SELECT credits_json, replies_used FROM tenant_billing WHERE tenant_id = ?");
    let result = stmt
        .bind(&[tenant_id.into()])?
        .first::<serde_json::Value>(None)
        .await?;

    match result {
        Some(row) => {
            let credits_json = row
                .get("credits_json")
                .and_then(|v| v.as_str())
                .unwrap_or("[]");
            let credits: Vec<CreditEntry> = serde_json::from_str(credits_json).unwrap_or_default();
            let replies_used = row
                .get("replies_used")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            Ok(TenantBilling {
                credits,
                replies_used,
            })
        }
        None => Ok(TenantBilling::default()),
    }
}

pub async fn save_tenant_billing(
    db: &D1Database,
    tenant_id: &str,
    billing: &TenantBilling,
) -> Result<()> {
    let credits_json = serde_json::to_string(&billing.credits)
        .map_err(|e| Error::from(format!("JSON error: {e}")))?;
    let stmt = db.prepare(
        "INSERT INTO tenant_billing (tenant_id, credits_json, replies_used, updated_at)
         VALUES (?, ?, ?, datetime('now'))
         ON CONFLICT(tenant_id) DO UPDATE SET
           credits_json = excluded.credits_json,
           replies_used = excluded.replies_used,
           updated_at = datetime('now')",
    );
    stmt.bind(&[
        tenant_id.into(),
        credits_json.as_str().into(),
        (billing.replies_used as f64).into(),
    ])?
    .run()
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_range(key: &str, lower: &str, upper: &str) -> bool {
        key >= lower && key < upper
    }

    #[test]
    fn colon_prefix_range_handles_full_uuids_and_boundaries() {
        let tenant = "550e8400-e29b-41d4-a716-446655440000";
        let other_tenant = "550e8400-e29b-41d4-a716-446655440001";
        let account = "987654321012345";
        let prefix = format!("convsession:{tenant}:whatsapp:{account}:");
        assert!(
            prefix.len() > 50,
            "prefix must exceed D1's 50-byte LIKE cap"
        );

        let (lower, upper) = colon_prefix_range(&prefix);
        assert_eq!(lower, prefix);
        assert_eq!(upper, format!("convsession:{tenant}:whatsapp:{account};"));

        let same_account = conversation_session_key(tenant, &Channel::WhatsApp, account, "cust-42");
        assert!(in_range(&same_account, &lower, &upper));

        // Prefix-similar account ids (both below ':' like '0' and above ':' like 'a' or ';')
        // must NOT match.
        let digit_suffix_account = conversation_session_key(
            tenant,
            &Channel::WhatsApp,
            &format!("{account}0"),
            "cust-42",
        );
        assert!(!in_range(&digit_suffix_account, &lower, &upper));

        let alpha_suffix_account = conversation_session_key(
            tenant,
            &Channel::WhatsApp,
            &format!("{account}a"),
            "cust-42",
        );
        assert!(!in_range(&alpha_suffix_account, &lower, &upper));

        let semicolon_account = conversation_session_key(
            tenant,
            &Channel::WhatsApp,
            &format!("{account};"),
            "cust-42",
        );
        assert!(!in_range(&semicolon_account, &lower, &upper));

        // Different tenant with same account id must NOT match.
        let other_tenant_key =
            conversation_session_key(other_tenant, &Channel::WhatsApp, account, "cust-42");
        assert!(!in_range(&other_tenant_key, &lower, &upper));

        // Exact upper bound is exclusive.
        assert!(!in_range(&upper, &lower, &upper));
    }

    #[test]
    fn channel_account_session_range_scopes_to_exact_tenant_and_account() {
        let (lower, upper) = channel_account_session_range("t-1", &Channel::WhatsApp, "wa-1");
        assert_eq!(lower, "convsession:t-1:whatsapp:wa-1:");
        assert_eq!(upper, "convsession:t-1:whatsapp:wa-1;");

        let same_account = conversation_session_key("t-1", &Channel::WhatsApp, "wa-1", "cust-42");
        assert!(in_range(&same_account, &lower, &upper));

        // Prefix-similar account id must NOT match.
        let other_account = conversation_session_key("t-1", &Channel::WhatsApp, "wa-10", "cust-42");
        assert!(!in_range(&other_account, &lower, &upper));

        // Different tenant with same account id must NOT match.
        let other_tenant = conversation_session_key("t-2", &Channel::WhatsApp, "wa-1", "cust-42");
        assert!(!in_range(&other_tenant, &lower, &upper));
    }

    #[test]
    fn parse_whatsapp_session_key_extracts_account_and_hash_for_tenant() {
        let key = conversation_session_key("t-1", &Channel::WhatsApp, "wa-99", "919820012345");
        let parsed = parse_whatsapp_session_key(&key, "t-1");
        assert!(parsed.is_some());
        let (acc, hash) = parsed.unwrap();
        assert_eq!(acc, "wa-99");
        assert_eq!(hash.len(), 64);

        // Wrong tenant is rejected.
        assert_eq!(parse_whatsapp_session_key(&key, "t-2"), None);
        // Malformed keys are rejected.
        assert_eq!(
            parse_whatsapp_session_key("convsession:t-1:whatsapp:", "t-1"),
            None
        );
        assert_eq!(
            parse_whatsapp_session_key("convsession:t-1:whatsapp:wa-1:", "t-1"),
            None
        );
        assert_eq!(
            parse_whatsapp_session_key("convsession:t-1:whatsapp:wa-1:a:b", "t-1"),
            None
        );
    }

    #[test]
    fn handover_resolve_bounds_scope_to_tenant_and_match_suffix() {
        let tenant = "550e8400-e29b-41d4-a716-446655440000";
        let key = conversation_session_key(tenant, &Channel::WhatsApp, "wa-99", "919820012345");
        let (_, key_hash) = parse_whatsapp_session_key(&key, tenant).unwrap();

        let (lower, upper, suffix) = handover_resolve_bounds(tenant, key_hash);
        assert_eq!(lower, format!("convsession:{tenant}:whatsapp:"));
        assert_eq!(upper, format!("convsession:{tenant}:whatsapp;"));
        assert_eq!(suffix, format!(":{key_hash}"));

        // SQLite `substr(session_key, -length(?)) = ?` matches the exact trailing `:{handover_id}`.
        assert!(in_range(&key, &lower, &upper));
        assert!(key.ends_with(&suffix));

        // Partial hash without leading colon must NOT match.
        let (_, _, partial_suffix) = handover_resolve_bounds(tenant, &key_hash[1..]);
        assert!(!key.ends_with(&partial_suffix));

        // Same hash under a different tenant is excluded by the range bounds.
        let other_tenant_key = conversation_session_key(
            "550e8400-e29b-41d4-a716-446655440001",
            &Channel::WhatsApp,
            "wa-99",
            "919820012345",
        );
        assert!(other_tenant_key.ends_with(&suffix));
        assert!(!in_range(&other_tenant_key, &lower, &upper));
    }

    #[test]
    fn classify_conversation_status_covers_all_five_states() {
        let now = 1_700_000_000;
        let future = now + 3600;
        let past = now - 10;

        let active = Session::default();
        assert_eq!(
            classify_conversation_status(&active, future, now),
            Some("active")
        );
        assert_eq!(classify_conversation_status(&active, past, now), None);
        assert_eq!(classify_conversation_status(&active, now, now), None);

        let user_ignored = Session {
            ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
            ..Default::default()
        };
        assert_eq!(
            classify_conversation_status(&user_ignored, future, now),
            Some("ignored")
        );

        let safety_ignored = Session {
            ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
            ..Default::default()
        };
        assert_eq!(
            classify_conversation_status(&safety_ignored, future, now),
            Some("ignored_safety")
        );

        let handover = Session {
            handoff: Some(crate::types::HandoffState {
                signaled_at: "2026-12-05T12:00:00Z".into(),
                notified: true,
                holding_replies_sent: 1,
                customer_phone: None,
                customer_name: None,
                reason: Some("requested_human".into()),
            }),
            ..Default::default()
        };
        assert_eq!(
            classify_conversation_status(&handover, future, now),
            Some("handover")
        );
        // Expired handover still becomes None (unlabeled).
        assert_eq!(classify_conversation_status(&handover, past, now), None);
    }

    #[test]
    fn session_expires_at_locks_safety_violation_for_100_years() {
        let now = 1_700_000_000;
        let normal = Session::default();
        assert_eq!(session_expires_at(&normal, now), now + SESSION_TTL);

        let user_init = Session {
            ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
            ..Default::default()
        };
        assert_eq!(session_expires_at(&user_init, now), now + SESSION_TTL);

        let safety = Session {
            ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
            ..Default::default()
        };
        assert_eq!(session_expires_at(&safety, now), now + SAFETY_LOCK_TTL);
        assert!(session_expires_at(&safety, now) > now + 99 * 365 * 24 * 60 * 60);
    }

    #[test]
    fn paginate_conversations_filters_sorts_counts_and_slices() {
        let mk = |id: &str, status: Option<&'static str>, ts: &str| ConversationRecord {
            id: id.into(),
            account_id: "wa-1".into(),
            customer_phone: Some("+919820012345".into()),
            customer_name: None,
            status,
            last_inbound_at: ts.into(),
            signaled_at: None,
            holding_replies_sent: 0,
            reason: None,
            expired: status.is_none(),
            updated_at: ts.into(),
        };

        let all = vec![
            mk("c-old-expired", None, "2026-12-05T08:00:00Z"),
            mk("c-active", Some("active"), "2026-12-05T10:00:00Z"),
            mk("c-handover", Some("handover"), "2026-12-05T12:00:00Z"),
            mk("c-ignored", Some("ignored"), "2026-12-05T11:00:00Z"),
            mk("c-safety", Some("ignored_safety"), "2026-12-05T09:00:00Z"),
        ];

        // Default: exclude expired, page 1 (limit 2, offset 0)
        let page1 = paginate_conversations(all.clone(), false, 0, 2);
        assert_eq!(page1.total, 4);
        assert_eq!(page1.pending_handovers, 1);
        assert!(page1.has_more);
        let ids1: Vec<&str> = page1.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids1, vec!["c-handover", "c-ignored"]);

        // Page 2 (limit 2, offset 2)
        let page2 = paginate_conversations(all.clone(), false, 2, 2);
        assert_eq!(page2.total, 4);
        assert_eq!(page2.pending_handovers, 1);
        assert!(!page2.has_more);
        let ids2: Vec<&str> = page2.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids2, vec!["c-active", "c-safety"]);

        // Include expired
        let with_expired = paginate_conversations(all, true, 0, 10);
        assert_eq!(with_expired.total, 5);
        assert_eq!(with_expired.pending_handovers, 1);
        assert!(!with_expired.has_more);
        assert_eq!(with_expired.items.last().unwrap().id, "c-old-expired");
        assert!(with_expired.items.last().unwrap().expired);
    }
}
