//! Per-tenant settings: conversation window, handoff notification email,
//! and locale/currency pair.

use serde::Serialize;
use worker::*;

use crate::locale::Currency;
use crate::storage;
use crate::types::{ConversationConfig, NotificationConfig};

const IDLE_GAP_RANGE: (u32, u32) = (5, 24 * 60);
const HANDOFF_COOLDOWN_RANGE: (u32, u32) = (5, 24 * 60);
const MAX_HISTORY_RANGE: (u32, u32) = (
    crate::types::MIN_HISTORY_MESSAGES,
    crate::types::MAX_HISTORY_MESSAGES,
);

const SUPPORTED_LOCALES: &[&str] = &["en-IN", "en-US"];
const SUPPORTED_CURRENCIES: &[&str] = &["INR", "USD"];
const MAX_WHATSAPP_PHONES: usize = 5;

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
    whatsapp_phones: Vec<String>,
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
        if let Some(v) = notif.get("enabled").and_then(|v| v.as_bool()) {
            state.notifications.enabled = v;
            onboarding_changed = true;
        }
        if let Some(v) = notif.get("handoff_email").and_then(|v| v.as_bool()) {
            state.notifications.handoff_email = v;
            onboarding_changed = true;
        }
        if let Some(arr) = notif.get("emails").and_then(|v| v.as_array()) {
            let mut cleaned = Vec::new();
            for item in arr {
                let raw = item.as_str().unwrap_or("").trim().to_lowercase();
                if raw.is_empty() {
                    continue;
                }
                if !is_valid_email(&raw) {
                    return super::invalid("Enter a valid email address.");
                }
                if !cleaned.contains(&raw) {
                    cleaned.push(raw);
                }
            }
            next_emails = Some(cleaned);
        }
        if let Some(v) = notif.get("handoff_whatsapp").and_then(|v| v.as_bool()) {
            state.notifications.handoff_whatsapp = v;
            onboarding_changed = true;
            if v {
                enabled_whatsapp_notify = true;
            }
        }
        if let Some(arr) = notif.get("whatsapp_phones").and_then(|v| v.as_array()) {
            match parse_whatsapp_phones(arr) {
                Ok(phones) => {
                    state.notifications.whatsapp_phones = phones;
                    onboarding_changed = true;
                }
                Err(message) => return super::invalid(&message),
            }
        }
        if let Some(v) = notif.get("handoff_web_push").and_then(|v| v.as_bool()) {
            state.notifications.handoff_web_push = v;
            onboarding_changed = true;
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

fn normalize_whatsapp_phone(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    let without_plus = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let stripped: String = without_plus
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '-' | '(' | ')'))
        .collect();
    if stripped.is_empty()
        || !stripped.chars().all(|c| c.is_ascii_digit())
        || !(8..=15).contains(&stripped.len())
    {
        return Err(
            "Enter a valid WhatsApp phone number with country code (8–15 digits, e.g. +91 97109 46563)."
                .to_string(),
        );
    }
    Ok(format!("+{stripped}"))
}

fn parse_whatsapp_phones(arr: &[serde_json::Value]) -> std::result::Result<Vec<String>, String> {
    let mut cleaned = Vec::new();
    for item in arr {
        let Some(raw) = item.as_str() else {
            return Err(
                "Enter a valid WhatsApp phone number with country code (8–15 digits, e.g. +91 97109 46563)."
                    .to_string(),
            );
        };
        if raw.trim().is_empty() {
            continue;
        }
        let normalized = normalize_whatsapp_phone(raw)?;
        if !cleaned.contains(&normalized) {
            cleaned.push(normalized);
        }
    }
    cleaned.truncate(MAX_WHATSAPP_PHONES);
    Ok(cleaned)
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
            handoff_email: notifications.handoff_email,
            emails: if !notifications.emails.is_empty() {
                notifications.emails.clone()
            } else if !email.trim().is_empty() {
                vec![email.trim().to_string()]
            } else {
                Vec::new()
            },
            handoff_whatsapp: notifications.handoff_whatsapp,
            whatsapp_phones: notifications.whatsapp_phones.clone(),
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
    fn normalize_whatsapp_phone_strips_formatting_and_normalizes_plus() {
        assert_eq!(
            normalize_whatsapp_phone("+91 97109 46563").unwrap(),
            "+919710946563"
        );
        assert_eq!(
            normalize_whatsapp_phone("91-97109-46563").unwrap(),
            "+919710946563"
        );
        assert_eq!(
            normalize_whatsapp_phone("+1 (415) 555-2671").unwrap(),
            "+14155552671"
        );
        assert_eq!(normalize_whatsapp_phone("12345678").unwrap(), "+12345678");
        assert_eq!(
            normalize_whatsapp_phone("+123456789012345").unwrap(),
            "+123456789012345"
        );
    }

    #[test]
    fn normalize_whatsapp_phone_rejects_invalid_inputs() {
        assert!(normalize_whatsapp_phone("1234567").is_err());
        assert!(normalize_whatsapp_phone("1234567890123456").is_err());
        assert!(normalize_whatsapp_phone("+91 97109 abcde").is_err());
        assert!(normalize_whatsapp_phone("++919710946563").is_err());
        assert!(normalize_whatsapp_phone("   ").is_err());
    }

    #[test]
    fn parse_whatsapp_phones_deduplicates_skips_blank_and_caps_at_five() {
        let input = vec![
            json!("+91 97109 46563"),
            json!(""),
            json!("91-97109-46563"),
            json!("+1 (415) 555-0001"),
            json!("+1 (415) 555-0002"),
            json!("+1 (415) 555-0003"),
            json!("+1 (415) 555-0004"),
            json!("+1 (415) 555-0005"),
        ];
        let parsed = parse_whatsapp_phones(&input).unwrap();
        assert_eq!(
            parsed,
            vec![
                "+919710946563",
                "+14155550001",
                "+14155550002",
                "+14155550003",
                "+14155550004",
            ]
        );

        let bad = vec![json!("+91 97109 46563"), json!("not-a-phone")];
        assert!(parse_whatsapp_phones(&bad).is_err());
    }

    #[test]
    fn settings_view_exposes_enabled_and_handoff_web_push() {
        let notif = NotificationConfig {
            enabled: false,
            handoff_email: true,
            emails: vec!["owner@example.com".to_string()],
            handoff_whatsapp: true,
            whatsapp_phones: vec!["+919710946563".to_string()],
            handoff_web_push: false,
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
}
