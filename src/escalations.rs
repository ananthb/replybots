//! Tenant alerts for handoffs, safety blocks, and failed replies.
//!
//! When the AI emits the handoff sentinel on a customer turn, the
//! pipeline strips the token, switches the conversation into the
//! holding-pattern path, and calls [`notify_human_requested`] exactly
//! once. Safety-blocked follow-up messages also call this module so
//! admins are notified across email and WhatsApp as well as the browser.
//!
//! Email and WhatsApp are dispatched independently according to the
//! tenant's `NotificationConfig`. WhatsApp alerts are strictly
//! metadata-only (bot name/number, customer phone, reason, `wa.me` link,
//! and dashboard link — never customer message bodies).
//!
//! Failures are logged but not propagated. A handoff alert that
//! doesn't reach the tenant is unfortunate; an alert that errors and
//! takes the whole inbound pipeline down is worse.
//!
//! Handoff callers guard repeat notices with `HandoffState::notified`.
//! Dead-letter jobs claim one fan-out attempt in D1.

use std::collections::HashSet;

use worker::*;

use crate::email::send::{send_outbound, OutboundEmail};
use crate::storage::{get_onboarding, get_tenant, list_whatsapp_accounts, save_onboarding};
use crate::types::{
    Channel, InboundMessage, NotificationConfig, NotificationFrequency, WhatsAppAccount,
};

const PREVIEW_LEN: usize = 200;
const DEFAULT_PUBLIC_BASE_URL: &str = "https://replybots.io";

/// Why an admin escalation alert is being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationReason {
    RequestedHuman,
    Risk(crate::risk::RiskReason),
    SafetyBlocked,
    ReplyFailed,
}

impl EscalationReason {
    pub fn whatsapp_label(self) -> &'static str {
        match self {
            EscalationReason::RequestedHuman => "Customer needs a human",
            EscalationReason::Risk(_) => "Risk check triggered",
            EscalationReason::SafetyBlocked => "Safety-blocked message",
            EscalationReason::ReplyFailed => "Automated reply failed",
        }
    }
}

/// Which outbound escalation channels should fire immediately for a tenant's
/// notification config. `Hourly` / `Daily` WhatsApp frequencies are batched by
/// the scheduled cron handler instead of firing immediately.
pub(crate) fn active_escalation_channels(cfg: &crate::types::NotificationConfig) -> (bool, bool) {
    if !cfg.enabled {
        return (false, false);
    }
    let send_email = cfg.handoff_email;
    let send_whatsapp = cfg.effective_whatsapp_frequency() == NotificationFrequency::Instant;
    (send_email, send_whatsapp)
}

/// One-shot notification: a customer message just tripped a handoff or
/// safety-blocked follow-up.
///
/// Respects the master `notifications.enabled` switch first, then checks
/// email and WhatsApp notification preferences independently.
/// Customer excerpt is clamped to [`PREVIEW_LEN`] for email and NEVER
/// included in WhatsApp alerts.
#[allow(clippy::too_many_arguments)]
pub async fn notify_human_requested(
    env: &Env,
    db: &D1Database,
    tenant_id: &str,
    inbound_channel: &Channel,
    customer_sender: &str,
    customer_excerpt: &str,
    reason: EscalationReason,
    bot_display: &str,
    bot_phone_number_id: Option<&str>,
    bot_phone_digits: &str,
) -> Result<()> {
    let onboarding = get_onboarding(db, tenant_id).await?;
    dispatch_configured_alert(
        env,
        db,
        &onboarding.notifications,
        tenant_id,
        inbound_channel,
        customer_sender,
        customer_excerpt,
        reason,
        bot_display,
        bot_phone_number_id,
        bot_phone_digits,
    )
    .await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_configured_alert(
    env: &Env,
    db: &D1Database,
    notifications: &NotificationConfig,
    tenant_id: &str,
    inbound_channel: &Channel,
    customer_sender: &str,
    customer_excerpt: &str,
    reason: EscalationReason,
    bot_display: &str,
    bot_phone_number_id: Option<&str>,
    bot_phone_digits: &str,
) {
    let (send_email, send_whatsapp) = active_escalation_channels(notifications);

    if send_email {
        let preview = clamp_preview(customer_excerpt);
        if let Err(e) = dispatch_email(
            env,
            db,
            tenant_id,
            &notifications.emails,
            inbound_channel,
            customer_sender,
            &preview,
            reason,
        )
        .await
        {
            console_log!("Tenant email alert failed for {tenant_id}: {e:?}");
        }
    }

    if send_whatsapp {
        if let Err(e) = dispatch_whatsapp(
            env,
            db,
            tenant_id,
            bot_display,
            bot_phone_number_id,
            bot_phone_digits,
            customer_sender,
            reason,
        )
        .await
        {
            console_log!("Tenant WhatsApp alert failed for {tenant_id}: {e:?}");
        }
    }
}

pub async fn notify_reply_failed(
    env: &Env,
    db: &D1Database,
    message: &InboundMessage,
) -> Result<()> {
    let Some(account) =
        crate::storage::get_whatsapp_account(db, &message.channel_account_id).await?
    else {
        return Ok(());
    };
    if account.tenant_id != message.tenant_id {
        return Ok(());
    }

    let notifications = get_onboarding(db, &message.tenant_id).await?.notifications;
    if !notifications.enabled
        || !(notifications.handoff_email
            || notifications.handoff_whatsapp
            || notifications.handoff_web_push)
    {
        return Ok(());
    }
    if !crate::storage::claim_reply_failure_alert(db, message).await? {
        return Ok(());
    }

    let bot = if account.name.trim().is_empty() {
        account.phone_number.as_str()
    } else {
        account.name.as_str()
    };
    let bot_phone = extract_digits(&account.phone_number);
    let customer_phone = extract_digits(&message.sender);

    if notifications.handoff_web_push {
        crate::events_do::broadcast_tenant_event(
            env,
            &message.tenant_id,
            &crate::events_do::TenantEvent {
                kind: "reply_failed".into(),
                conversation_id: message.id.clone(),
                account_id: account.id,
                customer: format_customer_phone(&customer_phone),
                bot: bot.to_string(),
                at: crate::helpers::now_iso(),
            },
        )
        .await;
    }

    dispatch_configured_alert(
        env,
        db,
        &notifications,
        &message.tenant_id,
        &message.channel,
        &customer_phone,
        "",
        EscalationReason::ReplyFailed,
        bot,
        Some(&account.phone_number_id),
        &bot_phone,
    )
    .await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_email(
    env: &Env,
    db: &D1Database,
    tenant_id: &str,
    configured_emails: &[String],
    inbound_channel: &Channel,
    customer_sender: &str,
    preview: &str,
    reason: EscalationReason,
) -> Result<()> {
    let mut recipients: Vec<String> = configured_emails
        .iter()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect();
    if recipients.is_empty() {
        if let Some(t) = get_tenant(db, tenant_id).await? {
            let e = t.email.trim().to_string();
            if !e.is_empty() {
                recipients.push(e);
            }
        }
    }
    if recipients.is_empty() {
        return Ok(());
    }

    let email_domain = env
        .var("EMAIL_DOMAIN")
        .ok()
        .map(|v| v.to_string())
        .filter(|s| !s.is_empty());
    let base_url = env
        .var("PUBLIC_BASE_URL")
        .ok()
        .map(|v| v.to_string())
        .filter(|s| !s.is_empty());
    let (Some(email_domain), Some(base_url)) = (email_domain, base_url) else {
        return Ok(());
    };
    let from_addr = format!("noreply@{email_domain}");

    let (subject, text) =
        format_email_alert(inbound_channel, customer_sender, preview, reason, &base_url);

    for recipient in recipients {
        let outbound = OutboundEmail {
            from: from_addr.clone(),
            to: recipient,
            subject: subject.into(),
            text: Some(text.clone()),
            html: None,
            reply_to: None,
            cc: vec![],
            bcc: vec![],
            headers: vec![],
        };
        send_outbound(env, &outbound).await?;
    }
    Ok(())
}

fn format_email_alert(
    inbound_channel: &Channel,
    customer_sender: &str,
    preview: &str,
    reason: EscalationReason,
    base_url: &str,
) -> (&'static str, String) {
    let why = match reason {
        EscalationReason::Risk(r) => format!(
            "replybots wrote a reply and did not send it, because {}.\n\n",
            r.label()
        ),
        EscalationReason::SafetyBlocked => {
            "A safety-blocked conversation received a new message. Automated replies remain paused until you mark it safe.\n\n"
                .to_string()
        }
        EscalationReason::RequestedHuman => String::new(),
        EscalationReason::ReplyFailed => return (
            "replybots could not complete an automated reply",
            format!(
                "An automated WhatsApp reply could not be completed. Check the conversation before replying manually.\n\nCustomer: {}\n\nMore: {base_url}/dashboard/conversations\n",
                format_customer_phone(customer_sender)
            ),
        ),
    };
    let channel_label = inbound_channel.label();
    let dashboard_url = format!("{base_url}/dashboard");
    let excerpt_block = if preview.is_empty() {
        String::new()
    } else {
        format!("Last customer message:\n{preview}\n\n")
    };
    let text = format!(
        "replybots has paused replying on a customer message that needs you.\n\n\
         {why}\
         Channel: {channel_label}\n\
         From: {customer_sender}\n\n\
         {excerpt_block}\
         Take it from here directly on {channel_label}. replybots will hold the conversation \
         briefly and then go silent.\n\n\
         More: {dashboard_url}\n",
    );
    ("replybots needs you on a customer message", text)
}

pub(crate) struct NotifyWhatsAppConfig {
    pub phone_number_id: String,
    pub access_token: String,
    pub template_name: String,
    pub template_lang: String,
}

pub(crate) fn resolve_notify_whatsapp_config(env: &Env) -> Option<NotifyWhatsAppConfig> {
    let phone_number_id = env
        .var("NOTIFY_WHATSAPP_PHONE_NUMBER_ID")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .filter(|s| !s.is_empty())?;

    let access_token = env
        .secret("NOTIFY_WHATSAPP_ACCESS_TOKEN")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            env.secret("WHATSAPP_ACCESS_TOKEN")
                .ok()
                .map(|v| v.to_string().trim().to_string())
                .filter(|s| !s.is_empty())
        })?;

    let template_name = env
        .var("NOTIFY_WHATSAPP_TEMPLATE_NAME")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::whatsapp::DEFAULT_HANDOVER_TEMPLATE_NAME.to_string());

    let template_lang = env
        .var("NOTIFY_WHATSAPP_TEMPLATE_LANG")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::whatsapp::DEFAULT_HANDOVER_TEMPLATE_LANG.to_string());

    Some(NotifyWhatsAppConfig {
        phone_number_id,
        access_token,
        template_name,
        template_lang,
    })
}

async fn resolve_notify_waba_id(
    env: &Env,
    db: &D1Database,
    phone_number_id: &str,
) -> Option<String> {
    if let Some(waba) = env
        .var("NOTIFY_WHATSAPP_WABA_ID")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(waba);
    }
    match crate::storage::get_waba_id_by_phone_number_id(db, phone_number_id).await {
        Ok(waba) => waba,
        Err(e) => {
            console_log!("Failed to resolve WABA ID for notify sender {phone_number_id}: {e:?}");
            None
        }
    }
}

/// Best-effort auto-installation of the Utility handover alert template on Meta.
/// Never propagates errors so settings saves and inbound replies stay resilient.
pub(crate) async fn ensure_notify_template_if_configured(env: &Env, db: &D1Database) {
    let Some(cfg) = resolve_notify_whatsapp_config(env) else {
        return;
    };
    let Some(waba_id) = resolve_notify_waba_id(env, db, &cfg.phone_number_id).await else {
        return;
    };
    match crate::whatsapp::ensure_whatsapp_template(
        &cfg.access_token,
        &waba_id,
        &cfg.template_name,
        &cfg.template_lang,
    )
    .await
    {
        Ok(status) => {
            console_log!(
                "WhatsApp notify template '{}' on WABA {} status: {}",
                cfg.template_name,
                waba_id,
                status
            );
        }
        Err(e) => {
            console_log!(
                "Failed to ensure WhatsApp notify template '{}' on WABA {}: {:?}",
                cfg.template_name,
                waba_id,
                e
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_whatsapp(
    env: &Env,
    db: &D1Database,
    tenant_id: &str,
    bot_display: &str,
    bot_phone_number_id: Option<&str>,
    bot_phone_digits: &str,
    customer_sender: &str,
    reason: EscalationReason,
) -> Result<()> {
    let Some(cfg) = resolve_notify_whatsapp_config(env) else {
        return Ok(());
    };

    let accounts = list_whatsapp_accounts(db, tenant_id).await?;
    let effective_bot_digits = if !bot_phone_digits.is_empty() {
        bot_phone_digits.to_string()
    } else {
        extract_digits(bot_display)
    };
    let (recipients, skipped_self) = collect_whatsapp_recipients(
        &accounts,
        &cfg.phone_number_id,
        bot_phone_number_id,
        &effective_bot_digits,
    );
    for digits in skipped_self {
        console_log!("Skipping WhatsApp admin alert to self ({digits}) for tenant {tenant_id}");
    }
    if recipients.is_empty() {
        return Ok(());
    }

    let public_base = env
        .var("PUBLIC_BASE_URL")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_BASE_URL.to_string());

    let (body_params, customer_digits) =
        format_whatsapp_params(bot_display, customer_sender, reason);
    let fallback_text =
        format_whatsapp_fallback_text(bot_display, customer_sender, reason, &public_base);

    let mut ensured_template = false;

    for recipient_digits in recipients {
        let refs = [
            body_params[0].as_str(),
            body_params[1].as_str(),
            body_params[2].as_str(),
        ];
        let button_param = (!customer_digits.is_empty()).then_some(customer_digits.as_str());
        if let Err(template_err) = crate::whatsapp::send_whatsapp_template_message(
            &cfg.access_token,
            &cfg.phone_number_id,
            &recipient_digits,
            &cfg.template_name,
            &cfg.template_lang,
            &refs,
            button_param,
        )
        .await
        {
            console_log!(
                "Handoff WhatsApp template send failed for tenant {tenant_id} to {recipient_digits}: {template_err:?}; falling back to text"
            );
            if !ensured_template {
                ensured_template = true;
                ensure_notify_template_if_configured(env, db).await;
            }
            if let Err(text_err) = crate::whatsapp::send_whatsapp_message(
                &cfg.access_token,
                &cfg.phone_number_id,
                &recipient_digits,
                &fallback_text,
            )
            .await
            {
                console_log!(
                    "Handoff WhatsApp fallback text send failed for tenant {tenant_id} to {recipient_digits}: {text_err:?}"
                );
            }
        }
    }

    Ok(())
}

/// Collect unique recipient phone numbers (digits only) from the tenant's
/// registered WhatsApp accounts, skipping any account that shares the notify
/// sender's `phone_number_id` or digits (Cloud API cannot message itself).
fn collect_whatsapp_recipients(
    accounts: &[WhatsAppAccount],
    notify_phone_number_id: &str,
    bot_phone_number_id: Option<&str>,
    bot_digits: &str,
) -> (Vec<String>, Vec<String>) {
    let notify_sender_digits: HashSet<String> = accounts
        .iter()
        .filter(|a| !a.phone_number_id.is_empty() && a.phone_number_id == notify_phone_number_id)
        .map(|a| extract_digits(&a.phone_number))
        .filter(|d| !d.is_empty())
        .collect();

    let mut seen = HashSet::new();
    let mut recipients = Vec::new();
    let mut skipped_self = Vec::new();

    for account in accounts {
        let recipient_digits = extract_digits(&account.phone_number);
        if !account.phone_number_id.is_empty() && account.phone_number_id == notify_phone_number_id
        {
            if !recipient_digits.is_empty() {
                skipped_self.push(recipient_digits);
            }
            continue;
        }
        if recipient_digits.is_empty() {
            continue;
        }
        if notify_sender_digits.contains(&recipient_digits)
            || should_skip_self_recipient(
                &recipient_digits,
                notify_phone_number_id,
                bot_phone_number_id,
                bot_digits,
            )
        {
            skipped_self.push(recipient_digits);
            continue;
        }
        if seen.insert(recipient_digits.clone()) {
            recipients.push(recipient_digits);
        }
    }

    (recipients, skipped_self)
}

/// Extract ASCII digits from a phone string.
pub fn extract_digits(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

fn format_customer_phone(customer_sender: &str) -> String {
    let digits = extract_digits(customer_sender);
    if !digits.is_empty() {
        format!("+{digits}")
    } else {
        let trimmed = customer_sender.trim();
        if trimmed.is_empty() {
            "Unknown customer".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Build metadata-only template body parameters `[{{1}}, {{2}}, {{3}}]` and
/// digits-only CTA URL parameter for `https://wa.me/{{1}}`.
fn format_whatsapp_params(
    bot_display: &str,
    customer_sender: &str,
    reason: EscalationReason,
) -> ([String; 3], String) {
    let bot = if bot_display.trim().is_empty() {
        "your WhatsApp bot".to_string()
    } else {
        bot_display.trim().to_string()
    };
    let customer = format_customer_phone(customer_sender);
    let reason_label = reason.whatsapp_label().to_string();
    let customer_digits = extract_digits(customer_sender);
    ([bot, customer, reason_label], customer_digits)
}

/// Build metadata-only free-form fallback alert text (used when
/// `NOTIFY_WHATSAPP_TEMPLATE_NAME` is unset).
fn format_whatsapp_fallback_text(
    bot_display: &str,
    customer_sender: &str,
    reason: EscalationReason,
    public_base: &str,
) -> String {
    let ([bot, customer, reason_label], customer_digits) =
        format_whatsapp_params(bot_display, customer_sender, reason);
    let base = public_base.trim().trim_end_matches('/');
    let base = if base.is_empty() {
        DEFAULT_PUBLIC_BASE_URL
    } else {
        base
    };
    let dashboard_url = format!("{base}/dashboard/conversations");
    let title = if reason == EscalationReason::ReplyFailed {
        "replybots could not complete an automated reply. Check the conversation before replying manually."
    } else {
        "replybots handover alert"
    };
    if customer_digits.is_empty() {
        format!(
            "{title}\n\
             Bot: {bot}\n\
             Customer: {customer}\n\
             Reason: {reason_label}\n\n\
             Dashboard: {dashboard_url}"
        )
    } else {
        format!(
            "{title}\n\
             Bot: {bot}\n\
             Customer: {customer}\n\
             Reason: {reason_label}\n\n\
             Chat directly: https://wa.me/{customer_digits}\n\
             Dashboard: {dashboard_url}"
        )
    }
}

fn resolve_public_base(env: &Env) -> String {
    env.var("PUBLIC_BASE_URL")
        .ok()
        .map(|v| v.to_string().trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_BASE_URL.to_string())
}

/// Send the one-shot welcome WhatsApp message after a user successfully
/// connects their WhatsApp Business number. Never sends more than one
/// onboarding outcome message per user (`onboarding.connect_notified`).
pub async fn notify_whatsapp_connected(
    env: &Env,
    db: &D1Database,
    tenant_id: &str,
    connected_phone: &str,
) {
    let Ok(mut onboarding) = get_onboarding(db, tenant_id).await else {
        return;
    };
    if onboarding.connect_notified.is_some() {
        return;
    }

    onboarding.connect_notified = Some("connected".to_string());
    // Default WhatsApp alerts on (instant) for newly connected users unless
    // they already explicitly chose a frequency.
    if onboarding.notifications.whatsapp_frequency.is_none()
        && !onboarding.notifications.handoff_whatsapp
    {
        onboarding.notifications.handoff_whatsapp = true;
        onboarding.notifications.whatsapp_frequency = Some(NotificationFrequency::Instant);
    }
    if let Err(e) = save_onboarding(db, tenant_id, &onboarding).await {
        console_log!("Failed to persist connect_notified for {tenant_id}: {e:?}");
        return;
    }

    let Some(cfg) = resolve_notify_whatsapp_config(env) else {
        return;
    };
    let recipient_digits = extract_digits(connected_phone);
    if recipient_digits.is_empty() {
        return;
    }

    let base = resolve_public_base(env);
    let dashboard_url = format!("{base}/dashboard");
    let settings_url = format!("{base}/dashboard/settings");
    let display_phone = format_customer_phone(&recipient_digits);
    let template_name = crate::whatsapp::DEFAULT_CONNECTED_TEMPLATE_NAME;

    let params = [
        display_phone.as_str(),
        dashboard_url.as_str(),
        settings_url.as_str(),
    ];
    let send_res = crate::whatsapp::send_whatsapp_template_message(
        &cfg.access_token,
        &cfg.phone_number_id,
        &recipient_digits,
        template_name,
        &cfg.template_lang,
        &params,
        None,
    )
    .await;

    if let Err(err) = send_res {
        console_log!("Connected template send failed for {tenant_id}: {err:?}; ensuring template & falling back");
        if let Some(waba_id) = resolve_notify_waba_id(env, db, &cfg.phone_number_id).await {
            let payload =
                crate::whatsapp::connected_template_payload(template_name, &cfg.template_lang);
            let _ = crate::whatsapp::ensure_whatsapp_template_with_payload(
                &cfg.access_token,
                &waba_id,
                template_name,
                &payload,
            )
            .await;
        }
        let fallback_text = format!(
            "Your WhatsApp number {display_phone} is connected to ReplyBots!\n\n\
             You'll receive notifications from ReplyBots about new chats needing attention here.\n\n\
             Dashboard: {dashboard_url}\n\
             Change notification frequency: {settings_url}"
        );
        if let Err(e) = crate::whatsapp::send_whatsapp_message(
            &cfg.access_token,
            &cfg.phone_number_id,
            &recipient_digits,
            &fallback_text,
        )
        .await
        {
            console_log!("Connected fallback WhatsApp send failed for {tenant_id}: {e:?}");
        }
    }
}

/// Send the one-shot failure email when a logged-in user fails to connect
/// their WhatsApp Business number. Never sends more than one onboarding
/// outcome message per user (`onboarding.connect_notified`).
pub async fn notify_whatsapp_connect_failed(
    env: &Env,
    db: &D1Database,
    tenant_id: &str,
    reason: &str,
) {
    let Ok(mut onboarding) = get_onboarding(db, tenant_id).await else {
        return;
    };
    if onboarding.connect_notified.is_some() {
        return;
    }

    let Ok(Some(tenant)) = get_tenant(db, tenant_id).await else {
        return;
    };
    let recipient = onboarding
        .notifications
        .emails
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or(tenant.email.trim())
        .to_string();
    if recipient.is_empty() {
        return;
    }

    onboarding.connect_notified = Some("failed".to_string());
    if let Err(e) = save_onboarding(db, tenant_id, &onboarding).await {
        console_log!("Failed to persist failed connect_notified for {tenant_id}: {e:?}");
        return;
    }

    let domain = env
        .var("EMAIL_DOMAIN")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .unwrap_or_default();
    if domain.is_empty() {
        return;
    }

    let base = resolve_public_base(env);
    let dest = if onboarding.completed {
        "dashboard"
    } else {
        "wizard"
    };
    let retry_url = format!("{base}/{dest}");
    let text = format!(
        "We couldn't finish connecting your WhatsApp Business number to replybots.\n\n\
         Reason: {reason}\n\n\
         Try connecting again here: {retry_url}\n"
    );
    if let Err(e) = send_outbound(
        env,
        &OutboundEmail {
            from: format!("noreply@{domain}"),
            to: recipient,
            subject: "WhatsApp connection didn't finish on replybots".to_string(),
            text: Some(text),
            html: None,
            reply_to: None,
            cc: Vec::new(),
            bcc: Vec::new(),
            headers: Vec::new(),
        },
    )
    .await
    {
        console_log!("Failed to send connect-failed email for {tenant_id}: {e:?}");
    }
}

/// Hourly cron job: send one reminder email to users who signed up ≥ 24 hours
/// ago without connecting a WhatsApp number and haven't been notified yet.
pub async fn run_24h_connect_reminders(env: &Env) {
    let Ok(db) = env.d1("DB") else {
        return;
    };
    let domain = env
        .var("EMAIL_DOMAIN")
        .ok()
        .map(|v| v.to_string().trim().to_string())
        .unwrap_or_default();
    if domain.is_empty() {
        return;
    }

    let rows = match db
        .prepare(
            "SELECT u.id, u.email, u.onboarding_json
             FROM users u
             LEFT JOIN whatsapp_accounts w ON w.user_id = u.id
             WHERE w.id IS NULL
               AND u.email IS NOT NULL
               AND u.email != ''
               AND u.created_at <= datetime('now', '-24 hours')
               AND u.created_at >= datetime('now', '-7 days')
             LIMIT 50",
        )
        .all()
        .await
    {
        Ok(res) => res.results::<serde_json::Value>().unwrap_or_default(),
        Err(e) => {
            console_log!("24h reminder query failed: {e:?}");
            return;
        }
    };

    let base = resolve_public_base(env);
    let wizard_url = format!("{base}/wizard");

    for row in rows {
        let Some(user_id) = row.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(email) = row
            .get("email")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let onboarding_str = row
            .get("onboarding_json")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let mut onboarding: crate::types::OnboardingState =
            serde_json::from_str(onboarding_str).unwrap_or_default();
        if onboarding.connect_notified.is_some() {
            continue;
        }

        onboarding.connect_notified = Some("reminder_24h".to_string());
        if let Err(e) = save_onboarding(&db, user_id, &onboarding).await {
            console_log!("Failed to save reminder_24h for {user_id}: {e:?}");
            continue;
        }

        let text = format!(
            "You're one step away from turning on automatic WhatsApp replies on replybots.\n\n\
             Connect your WhatsApp Business number here: {wizard_url}\n"
        );
        if let Err(e) = send_outbound(
            env,
            &OutboundEmail {
                from: format!("noreply@{domain}"),
                to: email.to_string(),
                subject: "Finish connecting your WhatsApp number on replybots".to_string(),
                text: Some(text),
                html: None,
                reply_to: None,
                cc: Vec::new(),
                bcc: Vec::new(),
                headers: Vec::new(),
            },
        )
        .await
        {
            console_log!("Failed to send 24h reminder email for {user_id}: {e:?}");
        }
    }
}

/// Check whether an `Hourly` or `Daily` WhatsApp digest is due.
pub(crate) fn is_digest_due(
    freq: NotificationFrequency,
    last_sent_epoch: Option<i64>,
    now_epoch: i64,
) -> bool {
    let min_interval_secs = match freq {
        NotificationFrequency::Hourly => 55 * 60,
        NotificationFrequency::Daily => 23 * 3600 + 55 * 60,
        NotificationFrequency::Instant | NotificationFrequency::Off => return false,
    };
    let Some(last) = last_sent_epoch else {
        return true;
    };
    now_epoch.saturating_sub(last) >= min_interval_secs
}

/// Hourly cron job: send batched WhatsApp digests to users who chose
/// `Hourly` or `Daily` notification frequency and have chats needing attention.
pub async fn run_whatsapp_digests(env: &Env) {
    let Some(cfg) = resolve_notify_whatsapp_config(env) else {
        return;
    };
    let Ok(db) = env.d1("DB") else {
        return;
    };

    let rows = match db
        .prepare(
            "SELECT DISTINCT u.id, u.onboarding_json
             FROM users u
             INNER JOIN whatsapp_accounts w ON w.user_id = u.id
             LIMIT 200",
        )
        .all()
        .await
    {
        Ok(res) => res.results::<serde_json::Value>().unwrap_or_default(),
        Err(e) => {
            console_log!("WhatsApp digest query failed: {e:?}");
            return;
        }
    };

    let now_epoch = crate::helpers::now_epoch_secs();
    let base = resolve_public_base(env);
    let conversations_url = format!("{base}/dashboard/conversations");
    let settings_url = format!("{base}/dashboard/settings");
    let template_name = crate::whatsapp::DEFAULT_DIGEST_TEMPLATE_NAME;

    for row in rows {
        let Some(user_id) = row.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let onboarding_str = row
            .get("onboarding_json")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let mut onboarding: crate::types::OnboardingState =
            serde_json::from_str(onboarding_str).unwrap_or_default();
        if !onboarding.notifications.enabled {
            continue;
        }
        let freq = onboarding.notifications.effective_whatsapp_frequency();
        if !is_digest_due(
            freq,
            onboarding.notifications.last_whatsapp_digest_at,
            now_epoch,
        ) {
            continue;
        }

        let Ok(page) = crate::storage::list_conversations(&db, user_id, false, 0, 100).await else {
            continue;
        };
        if page.pending_handovers == 0 {
            continue;
        }

        let Ok(accounts) = list_whatsapp_accounts(&db, user_id).await else {
            continue;
        };
        let (recipients, _) =
            collect_whatsapp_recipients(&accounts, &cfg.phone_number_id, None, "");
        if recipients.is_empty() {
            continue;
        }

        let freq_label = freq.as_str();
        let pending_str = page.pending_handovers.to_string();
        let active_str = page.total.to_string();
        let params = [
            freq_label,
            pending_str.as_str(),
            active_str.as_str(),
            conversations_url.as_str(),
            settings_url.as_str(),
        ];

        let mut ensured = false;
        let mut sent_any = false;
        for recipient in &recipients {
            let res = crate::whatsapp::send_whatsapp_template_message(
                &cfg.access_token,
                &cfg.phone_number_id,
                recipient,
                template_name,
                &cfg.template_lang,
                &params,
                None,
            )
            .await;
            match res {
                Ok(()) => sent_any = true,
                Err(_) => {
                    if !ensured {
                        ensured = true;
                        if let Some(waba_id) =
                            resolve_notify_waba_id(env, &db, &cfg.phone_number_id).await
                        {
                            let payload = crate::whatsapp::digest_template_payload(
                                template_name,
                                &cfg.template_lang,
                            );
                            let _ = crate::whatsapp::ensure_whatsapp_template_with_payload(
                                &cfg.access_token,
                                &waba_id,
                                template_name,
                                &payload,
                            )
                            .await;
                        }
                    }
                    let fallback = format!(
                        "ReplyBots {freq_label} update: {pending_str} chat(s) need attention ({active_str} active).\n\n\
                         Conversations: {conversations_url}\n\
                         Notification settings: {settings_url}"
                    );
                    if crate::whatsapp::send_whatsapp_message(
                        &cfg.access_token,
                        &cfg.phone_number_id,
                        recipient,
                        &fallback,
                    )
                    .await
                    .is_ok()
                    {
                        sent_any = true;
                    }
                }
            }
        }

        if sent_any {
            onboarding.notifications.last_whatsapp_digest_at = Some(now_epoch);
            let _ = save_onboarding(&db, user_id, &onboarding).await;
        }
    }
}

/// Cloud API cannot message its own number; skip a recipient when the sender
/// account is the same WhatsApp account and the digits match.
fn should_skip_self_recipient(
    recipient_digits: &str,
    notify_phone_number_id: &str,
    bot_phone_number_id: Option<&str>,
    bot_digits: &str,
) -> bool {
    if recipient_digits.is_empty() || bot_digits.is_empty() {
        return false;
    }
    let same_account = match bot_phone_number_id {
        Some(id) if !id.is_empty() => id == notify_phone_number_id,
        _ => true,
    };
    same_account && recipient_digits == bot_digits
}

/// Clamp the customer excerpt to [`PREVIEW_LEN`] characters and strip
/// trailing whitespace so the email body doesn't balloon on a single
/// message.
fn clamp_preview(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= PREVIEW_LEN {
        return trimmed.to_string();
    }
    let truncated: String = trimmed
        .chars()
        .take(PREVIEW_LEN.saturating_sub(3))
        .collect();
    format!("{truncated}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_reply_alert_omits_message_body_and_describes_uncertain_delivery() {
        let (subject, email) = format_email_alert(
            &Channel::WhatsApp,
            "919820012345",
            "private customer message",
            EscalationReason::ReplyFailed,
            "https://replybots.io",
        );
        assert_eq!(subject, "replybots could not complete an automated reply");
        assert!(email.contains("Check the conversation before replying manually"));
        assert!(email.contains("+919820012345"));
        assert!(!email.contains("private customer message"));
        assert!(!email.contains("paused"));
        let (params, _) =
            format_whatsapp_params("Bakery", "919820012345", EscalationReason::ReplyFailed);
        assert_eq!(params[2], "Automated reply failed");
    }

    #[test]
    fn clamp_preview_passes_short_text_through() {
        assert_eq!(clamp_preview("hi"), "hi");
        assert_eq!(clamp_preview("  hi  "), "hi");
    }

    #[test]
    fn clamp_preview_truncates_long_text() {
        let long = "x".repeat(500);
        let out = clamp_preview(&long);
        assert!(out.ends_with("..."));
        assert!(out.chars().count() <= PREVIEW_LEN);
    }

    #[test]
    fn format_whatsapp_params_uses_metadata_and_fallbacks() {
        let (params, digits) = format_whatsapp_params(
            "Bakery Bot",
            "919820011111",
            EscalationReason::RequestedHuman,
        );
        assert_eq!(
            params,
            ["Bakery Bot", "+919820011111", "Customer needs a human"]
        );
        assert_eq!(digits, "919820011111");

        let (fallback_params, _) = format_whatsapp_params(
            "   ",
            "+91 98200 22222",
            EscalationReason::Risk(crate::risk::RiskReason::MoneyWord),
        );
        assert_eq!(
            fallback_params,
            ["your WhatsApp bot", "+919820022222", "Risk check triggered"]
        );

        let (safety_params, _) = format_whatsapp_params(
            "+91 98200 00000",
            "919820033333",
            EscalationReason::SafetyBlocked,
        );
        assert_eq!(
            safety_params,
            ["+91 98200 00000", "+919820033333", "Safety-blocked message"]
        );
    }

    #[test]
    fn format_whatsapp_fallback_text_includes_wa_me_and_dashboard_links() {
        let text = format_whatsapp_fallback_text(
            "Bakery Bot",
            "919820011111",
            EscalationReason::RequestedHuman,
            "https://replybots.io/",
        );
        assert!(text.contains("Bot: Bakery Bot"));
        assert!(text.contains("Customer: +919820011111"));
        assert!(text.contains("Reason: Customer needs a human"));
        assert!(text.contains("https://wa.me/919820011111"));
        assert!(text.contains("https://replybots.io/dashboard/conversations"));
    }

    #[test]
    fn should_skip_self_recipient_only_when_same_account_and_digits_match() {
        assert!(should_skip_self_recipient(
            "919820012345",
            "pn-1",
            Some("pn-1"),
            "919820012345"
        ));
        // Different sender account (dedicated platform sender) is allowed.
        assert!(!should_skip_self_recipient(
            "919820012345",
            "pn-notify",
            Some("pn-1"),
            "919820012345"
        ));
        // Different digits on same account is allowed.
        assert!(!should_skip_self_recipient(
            "919710946563",
            "pn-1",
            Some("pn-1"),
            "919820012345"
        ));
    }

    fn make_account(id: &str, phone_number: &str, phone_number_id: &str) -> WhatsAppAccount {
        WhatsAppAccount {
            id: id.to_string(),
            tenant_id: "t1".to_string(),
            name: "Bot".to_string(),
            phone_number: phone_number.to_string(),
            phone_number_id: phone_number_id.to_string(),
            waba_id: Some("waba-1".to_string()),
            auto_reply: crate::types::ReplyConfig::default(),
            canned_safety: crate::types::SafetyState::default(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn collect_whatsapp_recipients_deduplicates_and_skips_self() {
        let accounts = vec![
            make_account("a1", "+91 98200 11111", "pn-1"),
            make_account("a2", "+919820011111", "pn-1-dup"),
            make_account("a3", "+91 97109 46563", "pn-2"),
            make_account("a4", "   ", "pn-empty"),
        ];

        // Dedicated platform notify sender reaches all unique registered numbers.
        let (recipients, skipped) =
            collect_whatsapp_recipients(&accounts, "pn-notify", Some("pn-1"), "919820011111");
        assert_eq!(recipients, vec!["919820011111", "919710946563"]);
        assert!(skipped.is_empty());

        // When notify sender is one of the tenant's accounts, skip it and matching digits.
        let (recipients, skipped) =
            collect_whatsapp_recipients(&accounts, "pn-1", Some("pn-1"), "919820011111");
        assert_eq!(recipients, vec!["919710946563"]);
        assert_eq!(skipped, vec!["919820011111", "919820011111"]);

        // When bot_phone_number_id is absent, matching bot_digits are still skipped.
        let (recipients, skipped) =
            collect_whatsapp_recipients(&accounts, "pn-notify", None, "919710946563");
        assert_eq!(recipients, vec!["919820011111"]);
        assert_eq!(skipped, vec!["919710946563"]);
    }

    #[test]
    fn active_escalation_channels_blocks_all_when_master_disabled() {
        let disabled = crate::types::NotificationConfig {
            enabled: false,
            handoff_email: true,
            emails: vec!["owner@example.com".to_string()],
            handoff_whatsapp: true,
            handoff_web_push: true,
            ..Default::default()
        };
        assert_eq!(active_escalation_channels(&disabled), (false, false));

        let both_on = crate::types::NotificationConfig {
            enabled: true,
            ..disabled.clone()
        };
        assert_eq!(active_escalation_channels(&both_on), (true, true));

        let whatsapp_only = crate::types::NotificationConfig {
            enabled: true,
            handoff_email: false,
            emails: vec![],
            handoff_whatsapp: true,
            handoff_web_push: true,
            ..Default::default()
        };
        assert_eq!(active_escalation_channels(&whatsapp_only), (false, true));

        let hourly_digest = crate::types::NotificationConfig {
            enabled: true,
            handoff_email: false,
            emails: vec![],
            handoff_whatsapp: true,
            whatsapp_frequency: Some(NotificationFrequency::Hourly),
            ..Default::default()
        };
        assert_eq!(active_escalation_channels(&hourly_digest), (false, false));
    }

    #[test]
    fn digest_due_respects_hourly_and_daily_intervals() {
        let now = 1_800_000_000;
        assert!(!is_digest_due(NotificationFrequency::Instant, None, now));
        assert!(!is_digest_due(NotificationFrequency::Off, None, now));
        assert!(is_digest_due(NotificationFrequency::Hourly, None, now));
        assert!(!is_digest_due(
            NotificationFrequency::Hourly,
            Some(now - 30 * 60),
            now
        ));
        assert!(is_digest_due(
            NotificationFrequency::Hourly,
            Some(now - 60 * 60),
            now
        ));
        assert!(!is_digest_due(
            NotificationFrequency::Daily,
            Some(now - 12 * 3600),
            now
        ));
        assert!(is_digest_due(
            NotificationFrequency::Daily,
            Some(now - 24 * 3600),
            now
        ));
    }
}
