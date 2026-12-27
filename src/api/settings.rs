//! Per-tenant settings: conversation window, handoff notification email,
//! and locale/currency pair.

use serde::Serialize;
use worker::*;

use crate::locale::Currency;
use crate::storage;
use crate::types::{ConversationConfig, NotificationConfig, NotificationFrequency};

const IDLE_GAP_RANGE: (u32, u32) = (5, 24 * 60);
const HANDOFF_COOLDOWN_RANGE: (u32, u32) = (5, 24 * 60);
const MAX_HISTORY_RANGE: (u32, u32) = (
    crate::types::MIN_HISTORY_MESSAGES,
    crate::types::MAX_HISTORY_MESSAGES,
);

const SUPPORTED_LOCALES: &[&str] = &["en-IN", "en-US"];
const SUPPORTED_CURRENCIES: &[&str] = &["INR", "USD"];

#[derive(Serialize)]
pub struct SettingsView {
    email: String,
    conversation: ConversationView,
    notifications: NotificationsView,
    locale: String,
    currency: String,
    locales: &'static [&'static str],
    currencies: &'static [&'static str],
}

#[derive(Serialize)]
struct NotificationsView {
    enabled: bool,
    handoff_email: bool,
    emails: Vec<String>,
    handoff_whatsapp: bool,
    whatsapp_frequency: String,
    handoff_web_push: bool,
    whatsapp_notify_available: bool,
}

#[derive(Serialize)]
struct ConversationView {
    idle_gap_mins: Option<u32>,
    handoff_cooldown_mins: Option<u32>,
    max_history_messages: Option<u32>,
    defaults: ConversationBounds,
    min: ConversationBounds,
    max: ConversationBounds,
}

#[derive(Serialize)]
struct ConversationBounds {
    idle_gap_mins: u32,
    handoff_cooldown_mins: u32,
    max_history_messages: u32,
}

pub async fn handle(mut req: Request, env: Env, rest: &[&str]) -> Result<Response> {
    if !rest.is_empty() {
        return super::not_found("Endpoint");
    }
    let tenant_id = match super::require_tenant(&req, &env).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    match req.method() {
        Method::Get => get(&env, &tenant_id).await,
        Method::Put => {
            let body = match super::read_json(&mut req).await {
                Ok(b) => b,
                Err(r) => return r,
            };
            put(&env, &tenant_id, &body).await
        }
        _ => super::not_found("Endpoint"),
    }
}

async fn get(env: &Env, tenant_id: &str) -> Result<Response> {
    let db = env.d1("DB")?;
    let state = storage::get_onboarding(&db, tenant_id).await?;
    let Some(tenant) = storage::get_tenant(&db, tenant_id).await? else {
        return super::not_found("Account");
    };
    super::json(&view(
        &tenant.email,
        &state.conversation,
        &state.notifications,
        &tenant.locale,
        tenant.currency,
        whatsapp_notify_available(env),
    ))
}

async fn put(env: &Env, tenant_id: &str, body: &serde_json::Value) -> Result<Response> {
    let db = env.d1("DB")?;
    let mut state = storage::get_onboarding(&db, tenant_id).await?;
    let Some(mut tenant) = storage::get_tenant(&db, tenant_id).await? else {
        return super::not_found("Account");
    };

    let mut onboarding_changed = false;
    if let Some(patch) = body.get("conversation") {
        match apply_conversation(&state.conversation, patch) {
            Ok(next) => {
                state.conversation = next;
                onboarding_changed = true;
            }
            Err(message) => return super::invalid(&message),
        }
    }

    let mut tenant_changed = false;
    let mut next_emails: Option<Vec<String>> = None;
    let mut enabled_whatsapp_notify = false;
    let prev_enabled = state.notifications.enabled;

    if let Some(notif) = body.get("notifications") {
        match apply_notifications(&state.notifications, notif) {
            Ok((next, emails_patch, changed, wa_enabled)) => {
                state.notifications = next;
                if emails_patch.is_some() {
                    next_emails = emails_patch;
                }
                if changed {
                    onboarding_changed = true;
                }
                if wa_enabled {
                    enabled_whatsapp_notify = true;
                }
            }
            Err(message) => return super::invalid(&message),
        }
    }

    if let Some(value) = body.get("email") {
        let raw = value.as_str().unwrap_or("").trim().to_lowercase();
        if raw.is_empty() {
            next_emails = Some(Vec::new());
        } else {
            if !is_valid_email(&raw) {
                return super::invalid("Enter a valid email address.");
            }
            next_emails = Some(vec![raw]);
        }
    }

    if let Some(emails) = next_emails {
        let primary = emails.first().cloned().unwrap_or_default();
        if !primary.is_empty() {
            if let Some(other) = storage::get_tenant_by_email(&db, &primary).await? {
                if other.id != tenant_id {
                    return super::error(
                        "email_in_use",
                        "That email address is already in use.",
                        409,
                    );
                }
            }
        }
        if tenant.email != primary {
            tenant.email = primary;
            tenant_changed = true;
        }
        state.notifications.emails = emails;
        onboarding_changed = true;
    }

    if sanitize_handoff_email(&tenant.email, &mut state.notifications) {
        onboarding_changed = true;
    }

    if onboarding_changed {
        storage::save_onboarding(&db, tenant_id, &state).await?;
    }
    if should_ensure_notify_template(&state.notifications, prev_enabled, enabled_whatsapp_notify) {
        crate::escalations::ensure_notify_template_if_configured(env, &db).await;
    }
    if let Some(value) = body.get("locale") {
        match parse_locale(value) {
            Ok(tag) => {
                tenant.locale = tag;
                tenant_changed = true;
            }
            Err(message) => return super::invalid(&message),
        }
    }
    if let Some(value) = body.get("currency") {
        match parse_currency(value) {
            Ok(currency) => {
                tenant.currency = currency;
                tenant_changed = true;
            }
            Err(message) => return super::invalid(&message),
        }
    }
    if tenant_changed {
        tenant.updated_at = crate::helpers::now_iso();
        storage::save_tenant(&db, &tenant).await?;
    }

    super::json(&view(
        &tenant.email,
        &state.conversation,
        &state.notifications,
        &tenant.locale,
        tenant.currency,
        whatsapp_notify_available(env),
    ))
}

fn apply_conversation(
    current: &ConversationConfig,
    patch: &serde_json::Value,
) -> std::result::Result<ConversationConfig, String> {
    let mut next = current.clone();
    for (key, range, label) in [
        ("idle_gap_mins", IDLE_GAP_RANGE, "The idle gap"),
        (
            "handoff_cooldown_mins",
            HANDOFF_COOLDOWN_RANGE,
            "The handoff cooldown",
        ),
        ("max_history_messages", MAX_HISTORY_RANGE, "The history cap"),
    ] {
        let parsed = match patch.get(key) {
            None => continue,
            Some(serde_json::Value::Null) => None,
            Some(_) => {
                let Some(n) = super::field_i64(patch, key) else {
                    return Err(format!("{label} must be a whole number."));
                };
                let (lo, hi) = range;
                if n < lo as i64 || n > hi as i64 {
                    return Err(format!("{label} must be between {lo} and {hi}."));
                }
                Some(n as u32)
            }
        };
        match key {
            "idle_gap_mins" => next.idle_gap_mins = parsed,
            "handoff_cooldown_mins" => next.handoff_cooldown_mins = parsed,
            _ => next.max_history_messages = parsed,
        }
    }

    Ok(next)
}

fn parse_locale(value: &serde_json::Value) -> std::result::Result<String, String> {
    let tag = value.as_str().unwrap_or("").trim().to_string();
    if !SUPPORTED_LOCALES.contains(&tag.as_str()) {
        return Err(format!(
            "Unsupported locale. Pick one of: {}.",
            SUPPORTED_LOCALES.join(", ")
        ));
    }
    Ok(tag)
}

fn parse_currency(value: &serde_json::Value) -> std::result::Result<Currency, String> {
    let code = value.as_str().unwrap_or("").trim().to_ascii_uppercase();
    if !SUPPORTED_CURRENCIES.contains(&code.as_str()) {
        return Err(format!(
            "Unsupported currency. Pick one of: {}.",
            SUPPORTED_CURRENCIES.join(", ")
        ));
    }
    Ok(Currency::parse(&code))
}

fn is_valid_email(email: &str) -> bool {
    if email.len() > 254 || email.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn whatsapp_notify_available(env: &Env) -> bool {
    env.var("NOTIFY_WHATSAPP_PHONE_NUMBER_ID")
        .ok()
        .map(|v| v.to_string())
        .is_some_and(|s| !s.trim().is_empty())
}

type NotificationUpdate = (NotificationConfig, Option<Vec<String>>, bool, bool);

fn apply_notifications(
    current: &NotificationConfig,
    patch: &serde_json::Value,
) -> std::result::Result<NotificationUpdate, String> {
    let mut next = current.clone();
    let mut changed = false;
    let mut next_emails = None;
    let mut enabled_whatsapp_notify = false;

    if let Some(v) = patch.get("enabled").and_then(|v| v.as_bool()) {
        next.enabled = v;
        changed = true;
    }
    if let Some(v) = patch.get("handoff_email").and_then(|v| v.as_bool()) {
        next.handoff_email = v;
        changed = true;
    }
    if let Some(arr) = patch.get("emails").and_then(|v| v.as_array()) {
        let mut cleaned = Vec::new();
        for item in arr {
            let raw = item.as_str().unwrap_or("").trim().to_lowercase();
            if raw.is_empty() {
                continue;
            }
            if !is_valid_email(&raw) {
                return Err("Enter a valid email address.".to_string());
            }
            if !cleaned.contains(&raw) {
                cleaned.push(raw);
            }
        }
        next_emails = Some(cleaned);
    }
    if let Some(raw_freq) = patch.get("whatsapp_frequency") {
        let freq_str = raw_freq.as_str().unwrap_or("");
        let Some(freq) = NotificationFrequency::from_wire(freq_str) else {
            return Err(
                "Invalid WhatsApp notification frequency. Pick instant, hourly, daily, or off."
                    .to_string(),
            );
        };
        next.whatsapp_frequency = Some(freq);
        next.handoff_whatsapp = freq != NotificationFrequency::Off;
        changed = true;
        if next.handoff_whatsapp {
            enabled_whatsapp_notify = true;
        }
    } else if let Some(v) = patch.get("handoff_whatsapp").and_then(|v| v.as_bool()) {
        next.handoff_whatsapp = v;
        if !v {
            next.whatsapp_frequency = Some(NotificationFrequency::Off);
        } else if matches!(
            next.whatsapp_frequency,
            None | Some(NotificationFrequency::Off)
        ) {
            next.whatsapp_frequency = Some(NotificationFrequency::Instant);
        }
        changed = true;
        if v {
            enabled_whatsapp_notify = true;
        }
    }
    if let Some(v) = patch.get("handoff_web_push").and_then(|v| v.as_bool()) {
        next.handoff_web_push = v;
        changed = true;
    }

    Ok((next, next_emails, changed, enabled_whatsapp_notify))
}

fn effective_emails(account_email: &str, notifications: &NotificationConfig) -> Vec<String> {
    let configured: Vec<String> = notifications
        .emails
        .iter()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect();
    if !configured.is_empty() {
        configured
    } else if !account_email.trim().is_empty() {
        vec![account_email.trim().to_string()]
    } else {
        Vec::new()
    }
}

/// Email alerts require at least one configured or account email address.
fn sanitize_handoff_email(account_email: &str, notifications: &mut NotificationConfig) -> bool {
    if effective_emails(account_email, notifications).is_empty() && notifications.handoff_email {
        notifications.handoff_email = false;
        true
    } else {
        false
    }
}

fn should_ensure_notify_template(
    notifications: &NotificationConfig,
    prev_enabled: bool,
    enabled_whatsapp_notify: bool,
) -> bool {
    notifications.enabled
        && (enabled_whatsapp_notify || (!prev_enabled && notifications.handoff_whatsapp))
}

fn view(
    email: &str,
    conversation: &ConversationConfig,
    notifications: &NotificationConfig,
    locale: &str,
    currency: Currency,
    whatsapp_notify_available: bool,
) -> SettingsView {
    let emails = effective_emails(email, notifications);
    let handoff_email = notifications.handoff_email && !emails.is_empty();
    SettingsView {
        email: email.to_string(),
        conversation: ConversationView {
            idle_gap_mins: conversation.idle_gap_mins,
            handoff_cooldown_mins: conversation.handoff_cooldown_mins,
            max_history_messages: conversation.max_history_messages,
            defaults: ConversationBounds {
                idle_gap_mins: crate::prompt::DEFAULT_CONVERSATION_IDLE_GAP_MINS as u32,
                handoff_cooldown_mins: crate::prompt::DEFAULT_HANDOFF_COOLDOWN_MINS as u32,
                max_history_messages: crate::prompt::DEFAULT_CONVERSATION_MAX_MESSAGES,
            },
            min: ConversationBounds {
                idle_gap_mins: IDLE_GAP_RANGE.0,
                handoff_cooldown_mins: HANDOFF_COOLDOWN_RANGE.0,
                max_history_messages: MAX_HISTORY_RANGE.0,
            },
            max: ConversationBounds {
                idle_gap_mins: IDLE_GAP_RANGE.1,
                handoff_cooldown_mins: HANDOFF_COOLDOWN_RANGE.1,
                max_history_messages: MAX_HISTORY_RANGE.1,
            },
        },
        notifications: NotificationsView {
            enabled: notifications.enabled,
            handoff_email,
            emails,
            handoff_whatsapp: notifications.handoff_whatsapp,
            whatsapp_frequency: notifications
                .effective_whatsapp_frequency()
                .as_str()
                .to_string(),
            handoff_web_push: notifications.handoff_web_push,
            whatsapp_notify_available,
        },
        locale: locale.to_string(),
        currency: currency.as_str().to_string(),
        locales: SUPPORTED_LOCALES,
        currencies: SUPPORTED_CURRENCIES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn unset() -> ConversationConfig {
        ConversationConfig::default()
    }

    #[test]
    fn defaults_sit_inside_the_accepted_ranges() {
        let d = unset().resolve();
        assert!(d.idle_gap_mins >= IDLE_GAP_RANGE.0 as i64);
        assert!(d.idle_gap_mins <= IDLE_GAP_RANGE.1 as i64);
        assert!(d.handoff_cooldown_mins >= HANDOFF_COOLDOWN_RANGE.0 as i64);
        assert!(d.handoff_cooldown_mins <= HANDOFF_COOLDOWN_RANGE.1 as i64);
        assert!(d.max_history_messages >= MAX_HISTORY_RANGE.0);
        assert!(d.max_history_messages <= MAX_HISTORY_RANGE.1);
    }

    #[test]
    fn a_number_sets_the_override_and_null_clears_it() {
        let next = apply_conversation(&unset(), &json!({ "idle_gap_mins": 30 })).unwrap();
        assert_eq!(next.idle_gap_mins, Some(30));
        let cleared = apply_conversation(&next, &json!({ "idle_gap_mins": null })).unwrap();
        assert_eq!(cleared.idle_gap_mins, None);
    }

    #[test]
    fn max_history_range_is_4_to_50() {
        assert_eq!(MAX_HISTORY_RANGE, (4, 50));
        assert_eq!(
            apply_conversation(&unset(), &json!({ "max_history_messages": 4 }))
                .unwrap()
                .max_history_messages,
            Some(4)
        );
        assert_eq!(
            apply_conversation(&unset(), &json!({ "max_history_messages": 50 }))
                .unwrap()
                .max_history_messages,
            Some(50)
        );
        assert!(apply_conversation(&unset(), &json!({ "max_history_messages": 3 })).is_err());
        assert!(apply_conversation(&unset(), &json!({ "max_history_messages": 51 })).is_err());
    }

    #[test]
    fn locale_and_currency_accept_only_what_ships() {
        assert_eq!(parse_locale(&json!("en-US")).unwrap(), "en-US");
        assert!(parse_locale(&json!("fr-FR")).is_err());
        assert_eq!(parse_currency(&json!("usd")).unwrap(), Currency::Usd);
        assert!(parse_currency(&json!("EUR")).is_err());
    }

    #[test]
    fn settings_view_exposes_enabled_and_handoff_web_push() {
        let notif = NotificationConfig {
            enabled: false,
            handoff_email: true,
            emails: vec!["owner@example.com".to_string()],
            handoff_whatsapp: true,
            handoff_web_push: false,
            ..Default::default()
        };
        let rendered = view(
            "owner@example.com",
            &unset(),
            &notif,
            "en-IN",
            Currency::Inr,
            true,
        );
        let serialized = serde_json::to_value(&rendered).unwrap();
        assert_eq!(serialized["notifications"]["enabled"], false);
        assert_eq!(serialized["notifications"]["handoff_email"], true);
        assert_eq!(serialized["notifications"]["handoff_whatsapp"], true);
        assert_eq!(serialized["notifications"]["handoff_web_push"], false);
        assert!(serialized["notifications"].get("whatsapp_phones").is_none());
    }

    #[test]
    fn should_ensure_notify_template_respects_master_switch() {
        let disabled = NotificationConfig {
            enabled: false,
            handoff_whatsapp: true,
            ..Default::default()
        };
        assert!(!should_ensure_notify_template(&disabled, true, true));
        assert!(!should_ensure_notify_template(&disabled, false, true));

        let enabled = NotificationConfig {
            enabled: true,
            handoff_whatsapp: true,
            ..Default::default()
        };
        assert!(should_ensure_notify_template(&enabled, true, true));
        assert!(should_ensure_notify_template(&enabled, false, false));
        assert!(!should_ensure_notify_template(&enabled, true, false));
    }

    #[test]
    fn view_hides_handoff_email_when_no_email_is_configured() {
        let def = NotificationConfig::default();
        assert!(def.handoff_email);

        let no_email = view("", &unset(), &def, "en-IN", Currency::Inr, false);
        assert!(!no_email.notifications.handoff_email);
        assert!(no_email.notifications.emails.is_empty());

        let with_account_email = view(
            "owner@example.com",
            &unset(),
            &def,
            "en-IN",
            Currency::Inr,
            false,
        );
        assert!(with_account_email.notifications.handoff_email);
        assert_eq!(
            with_account_email.notifications.emails,
            vec!["owner@example.com"]
        );
    }

    #[test]
    fn sanitize_handoff_email_forces_false_when_no_email_is_configured() {
        let mut cfg = NotificationConfig {
            handoff_email: true,
            emails: Vec::new(),
            ..Default::default()
        };
        assert!(sanitize_handoff_email("", &mut cfg));
        assert!(!cfg.handoff_email);

        // Idempotent once forced false.
        assert!(!sanitize_handoff_email("", &mut cfg));
        assert!(!cfg.handoff_email);

        // Whitespace-only entries still count as empty.
        cfg.handoff_email = true;
        cfg.emails = vec!["   ".to_string()];
        assert!(sanitize_handoff_email("  ", &mut cfg));
        assert!(!cfg.handoff_email);
    }

    #[test]
    fn sanitize_handoff_email_keeps_true_when_email_is_present() {
        let mut from_account = NotificationConfig {
            handoff_email: true,
            emails: Vec::new(),
            ..Default::default()
        };
        assert!(!sanitize_handoff_email(
            "owner@example.com",
            &mut from_account
        ));
        assert!(from_account.handoff_email);

        let mut from_list = NotificationConfig {
            handoff_email: true,
            emails: vec!["team@example.com".to_string()],
            ..Default::default()
        };
        assert!(!sanitize_handoff_email("", &mut from_list));
        assert!(from_list.handoff_email);
    }

    #[test]
    fn apply_notifications_and_sanitize_enforce_email_requirement() {
        let base = NotificationConfig::default();
        let (mut next, emails_patch, changed, _) =
            apply_notifications(&base, &json!({ "handoff_email": true, "emails": [] })).unwrap();
        assert!(changed);
        assert_eq!(emails_patch, Some(Vec::new()));
        next.emails = emails_patch.unwrap();
        assert!(sanitize_handoff_email("", &mut next));
        assert!(!next.handoff_email);

        let (mut with_addr, emails_patch, _, _) = apply_notifications(
            &next,
            &json!({ "handoff_email": true, "emails": ["alerts@example.com"] }),
        )
        .unwrap();
        with_addr.emails = emails_patch.unwrap();
        assert!(!sanitize_handoff_email(
            "alerts@example.com",
            &mut with_addr
        ));
        assert!(with_addr.handoff_email);
    }
}
