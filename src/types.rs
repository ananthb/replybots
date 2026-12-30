use serde::{Deserialize, Serialize};

use crate::locale::Currency;

// ============================================================================
// Tenant Types
// ============================================================================

/// Tenant subscription tier.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    /// Complimentary account: usage is tracked (`replies_used` increments)
    /// without blocking on a zero balance.
    Free,
    /// Standard prepaid pay-per-reply account.
    #[default]
    Paid,
}

impl Plan {
    pub fn as_str(self) -> &'static str {
        match self {
            Plan::Free => "free",
            Plan::Paid => "paid",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "free" => Some(Plan::Free),
            "paid" => Some(Plan::Paid),
            _ => None,
        }
    }

    /// Whether the credit balance gates outbound replies.
    pub fn is_metered(self) -> bool {
        matches!(self, Plan::Paid)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Tenant {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    #[serde(default)]
    pub facebook_id: Option<String>,
    #[serde(default)]
    pub plan: Plan,
    #[serde(default = "default_locale")]
    pub locale: String,
    #[serde(default)]
    pub currency: Currency,
    pub created_at: String,
    pub updated_at: String,
}

fn default_locale() -> String {
    "en-IN".to_string()
}

// ============================================================================
// Content Safety State
// ============================================================================

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SafetyStatus {
    #[default]
    Pending,
    Approved,
    Rejected,
}

impl SafetyStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SafetyStatus::Pending => "pending",
            SafetyStatus::Approved => "approved",
            SafetyStatus::Rejected => "rejected",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SafetyState {
    #[serde(default)]
    pub status: SafetyStatus,
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub checked_at: Option<String>,
    #[serde(default)]
    pub vague_reason: Option<String>,
}

impl SafetyState {
    /// True iff safety has approved the exact current content (no hash drift).
    pub fn is_approved_for(&self, content: &str) -> bool {
        matches!(self.status, SafetyStatus::Approved)
            && self.content_hash.as_deref() == Some(crate::helpers::sha256_hex(content).as_str())
    }
}

// ============================================================================
// WhatsApp Account Resource
// ============================================================================

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WhatsAppAccount {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub phone_number: String,
    pub phone_number_id: String,
    #[serde(default)]
    pub waba_id: Option<String>,
    pub auto_reply: ReplyConfig,
    #[serde(default)]
    pub canned_safety: SafetyState,
    pub created_at: String,
    pub updated_at: String,
}

/// A single static auto-reply rule: when an inbound message matches `match_rule`,
/// reply verbatim with `reply_text`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaticRule {
    pub match_rule: String,
    pub reply_text: String,
}

/// Per-channel reply configuration.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReplyConfig {
    pub enabled: bool,
    /// Single `"user"` prompt for this Reply Bot (wrapped inside the shared
    /// system prompt envelope).
    #[serde(default = "crate::prompt::default_bot_prompt")]
    pub bot_prompt: String,
    /// Optional list of static rules checked before falling back to AI generation.
    #[serde(default)]
    pub rules: Vec<StaticRule>,
    /// Maximum seconds to wait from the first inbound message before replying to a burst.
    /// 0 = reply immediately (no buffering).
    #[serde(default = "default_wait_seconds")]
    pub wait_seconds: f64,
    /// Per-account Meta OAuth access token obtained during WhatsApp signup.
    /// Stored inside `reply_json` in D1 and never exposed in `ReplyView`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    /// Legacy field retained only for deserializing older D1 rows.
    #[serde(default, skip_serializing)]
    pub response: Option<ReplyResponse>,
    /// Legacy field retained only for deserializing older D1 rows.
    #[serde(default, skip_serializing)]
    pub match_rule: String,
}

impl Default for ReplyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bot_prompt: crate::prompt::default_bot_prompt(),
            rules: Vec::new(),
            wait_seconds: default_wait_seconds(),
            access_token: None,
            response: None,
            match_rule: String::new(),
        }
    }
}

impl ReplyConfig {
    /// Effective static rules: returns `self.rules` if non-empty, otherwise
    /// migrates a legacy `ReplyResponse::Canned` row into a single-element list.
    pub fn effective_rules(&self) -> Vec<StaticRule> {
        if !self.rules.is_empty() {
            return self.rules.clone();
        }
        if let Some(ReplyResponse::Canned { ref text }) = self.response {
            if !text.trim().is_empty() {
                return vec![StaticRule {
                    match_rule: self.match_rule.clone(),
                    reply_text: text.clone(),
                }];
            }
        }
        Vec::new()
    }

    /// Deterministic combined text of `bot_prompt` and `effective_rules` for
    /// content safety hashing and classification.
    pub fn safety_text(&self) -> String {
        let rules = self.effective_rules();
        static_rules_safety_text(&self.bot_prompt, &rules)
    }
}

/// Deterministic combined text of `bot_prompt` and `rules` for content safety
/// hashing and classification.
pub fn static_rules_safety_text(bot_prompt: &str, rules: &[StaticRule]) -> String {
    let mut parts = vec![bot_prompt.trim().to_string()];
    for r in rules {
        parts.push(r.match_rule.trim().to_string());
        parts.push(r.reply_text.trim().to_string());
    }
    parts.join("\n")
}

pub const DEFAULT_WAIT_SECONDS: f64 = 0.25;
pub const MAX_WAIT_SECONDS: f64 = 5.0;

pub fn default_wait_seconds() -> f64 {
    DEFAULT_WAIT_SECONDS
}

/// Clamp a user-supplied burst wait window to `[0.0, 5.0]` seconds, rounded to
/// 0.01s (10ms) precision. Non-finite values fall back to `default_wait_seconds()`.
pub fn normalize_wait_seconds(value: f64) -> f64 {
    if !value.is_finite() {
        return default_wait_seconds();
    }
    (value.clamp(0.0, MAX_WAIT_SECONDS) * 100.0).round() / 100.0
}

/// Legacy response mode enum retained only for migrating older D1 rows.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ReplyResponse {
    Ai,
    Canned { text: String },
}

// ============================================================================
// WhatsApp Webhook Types
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct WhatsAppWebhook {
    pub object: String,
    #[serde(default)]
    pub entry: Vec<WebhookEntry>,
}

#[derive(Debug, Deserialize)]
pub struct WebhookEntry {
    #[allow(dead_code)]
    pub id: String,
    #[serde(default)]
    pub changes: Vec<WebhookChange>,
}

#[derive(Debug, Deserialize)]
pub struct WebhookChange {
    pub field: String,
    pub value: WebhookValue,
}

#[derive(Debug, Deserialize)]
pub struct WebhookValue {
    #[allow(dead_code)]
    pub messaging_product: String,
    pub metadata: WebhookMetadata,
    #[serde(default)]
    pub contacts: Vec<WebhookContact>,
    #[serde(default)]
    pub messages: Vec<WhatsAppMessage>,
    #[serde(default)]
    pub message_echoes: Vec<WhatsAppMessageEcho>,
}

#[derive(Debug, Deserialize)]
pub struct WhatsAppMessageEcho {
    pub from: String,
    pub to: String,
    pub id: String,
    #[allow(dead_code)]
    pub timestamp: String,
}

#[derive(Debug, Deserialize)]
pub struct WebhookMetadata {
    #[allow(dead_code)]
    pub display_phone_number: String,
    pub phone_number_id: String,
}

#[derive(Debug, Deserialize)]
pub struct WebhookContact {
    pub wa_id: String,
    pub profile: ContactProfile,
}

#[derive(Debug, Deserialize)]
pub struct ContactProfile {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct WhatsAppMessage {
    pub from: String,
    pub id: String,
    #[allow(dead_code)]
    pub timestamp: String,
    #[serde(rename = "type")]
    #[allow(dead_code)]
    pub message_type: String,
    #[serde(default)]
    pub text: Option<TextMessage>,
}

#[derive(Debug, Deserialize)]
pub struct TextMessage {
    pub body: String,
}

// ============================================================================
// Unified Messaging Types
// ============================================================================

/// Inbound messaging channel.
///
/// WhatsApp-only today; `Discord` and `Telegram` are planned extensions that
/// plug in by adding a variant, a `channel/` adapter, and a D1 lookup arm in
/// `storage::get_channel_reply_config`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    WhatsApp,
}

impl Channel {
    /// Lowercase wire form used by the D1 `channel` column and inside session keys.
    pub fn as_str(&self) -> &'static str {
        match self {
            Channel::WhatsApp => "whatsapp",
        }
    }

    /// Display label used in notifications.
    pub fn label(&self) -> &'static str {
        match self {
            Channel::WhatsApp => "WhatsApp",
        }
    }
}

/// Direction of a row in the unified `messages` table.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    Inbound,
    Outbound,
}

impl MessageDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            MessageDirection::Inbound => "inbound",
            MessageDirection::Outbound => "outbound",
        }
    }
}

/// Outcome recorded on a `messages` row.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageAction {
    /// Auto-reply sent.
    AutoReply,
    /// Rule-matched reply sent (1 credit).
    CannedReply,
    /// Draft tripped the risk gate: holding sentence sent and tenant paged.
    HandedOff,
    /// Reply suppressed because the tenant had no remaining reply credits.
    NoCredits,
}

impl MessageAction {
    pub fn as_str(self) -> &'static str {
        match self {
            MessageAction::AutoReply => "auto_reply",
            MessageAction::CannedReply => "canned_reply",
            MessageAction::HandedOff => "handed_off",
            MessageAction::NoCredits => "no_credits",
        }
    }
}

/// Unified inbound message from any channel.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct InboundMessage {
    pub id: String,
    pub channel: Channel,
    pub sender: String,
    pub sender_name: Option<String>,
    pub recipient: String,
    /// Destination identifier for replies (phone number for WhatsApp; decoupled
    /// so Discord `channel_id` / Telegram `chat_id` fit without pipeline changes).
    #[serde(default)]
    pub reply_to: String,
    pub body: String,
    pub has_attachment: bool,
    pub tenant_id: String,
    pub channel_account_id: String,
    pub raw_metadata: serde_json::Value,
}

impl InboundMessage {
    /// Conversation routing key for this inbound message.
    /// For WhatsApp this is `reply_to` (the customer's `sender` number).
    pub fn conversation_key(&self) -> String {
        if self.reply_to.is_empty() {
            self.sender.clone()
        } else {
            self.reply_to.clone()
        }
    }
}

/// Why automated replies are suppressed for a conversation session.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationIgnoreReason {
    UserInitiated,
    SafetyViolation,
}

/// Per-customer conversation session.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Session {
    #[serde(default)]
    pub last_inbound_at: String,
    #[serde(default)]
    pub handoff: Option<HandoffState>,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub messages: Vec<ConversationMessage>,
    #[serde(default)]
    pub customer_phone: Option<String>,
    #[serde(default)]
    pub customer_name: Option<String>,
    #[serde(default)]
    pub ignored_reason: Option<ConversationIgnoreReason>,
    #[serde(default)]
    pub safety_human_responded: bool,
}

/// One turn inside a `Session.messages` list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ConversationMessage {
    pub role: ConversationRole,
    pub content: String,
    pub at: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationRole {
    User,
    Assistant,
}

impl ConversationRole {
    pub fn as_wire(self) -> &'static str {
        match self {
            ConversationRole::User => "user",
            ConversationRole::Assistant => "assistant",
        }
    }
}

/// Per-conversation handoff state. Lives inside `Session::handoff`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HandoffState {
    pub signaled_at: String,
    #[serde(default)]
    pub notified: bool,
    #[serde(default)]
    pub holding_replies_sent: u32,
    #[serde(default)]
    pub customer_phone: Option<String>,
    #[serde(default)]
    pub customer_name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Per-tenant overrides for the conversation timing knobs.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ConversationConfig {
    #[serde(default)]
    pub idle_gap_mins: Option<u32>,
    #[serde(default)]
    pub handoff_cooldown_mins: Option<u32>,
    #[serde(default)]
    pub max_history_messages: Option<u32>,
}

pub const MIN_HISTORY_MESSAGES: u32 = 4;
pub const MAX_HISTORY_MESSAGES: u32 = 50;

impl ConversationConfig {
    pub fn resolve(&self) -> ConversationWindow {
        ConversationWindow {
            idle_gap_mins: self
                .idle_gap_mins
                .map(|v| v as i64)
                .unwrap_or(crate::prompt::DEFAULT_CONVERSATION_IDLE_GAP_MINS),
            handoff_cooldown_mins: self
                .handoff_cooldown_mins
                .map(|v| v as i64)
                .unwrap_or(crate::prompt::DEFAULT_HANDOFF_COOLDOWN_MINS),
            max_history_messages: self
                .max_history_messages
                .unwrap_or(crate::prompt::DEFAULT_CONVERSATION_MAX_MESSAGES)
                .clamp(MIN_HISTORY_MESSAGES, MAX_HISTORY_MESSAGES),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationWindow {
    pub idle_gap_mins: i64,
    pub handoff_cooldown_mins: i64,
    pub max_history_messages: u32,
}

/// Business information collected at onboarding.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct BusinessInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub contact_name: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub business_type: String,
    #[serde(default)]
    pub pan: String,
    #[serde(default)]
    pub gstin: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub pincode: String,
}

/// How often WhatsApp admin notifications are delivered.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotificationFrequency {
    #[default]
    Instant,
    Hourly,
    Daily,
    Off,
}

impl NotificationFrequency {
    pub fn as_str(self) -> &'static str {
        match self {
            NotificationFrequency::Instant => "instant",
            NotificationFrequency::Hourly => "hourly",
            NotificationFrequency::Daily => "daily",
            NotificationFrequency::Off => "off",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "instant" => Some(NotificationFrequency::Instant),
            "hourly" => Some(NotificationFrequency::Hourly),
            "daily" => Some(NotificationFrequency::Daily),
            "off" => Some(NotificationFrequency::Off),
            _ => None,
        }
    }
}

/// Where a human handoff is announced.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NotificationConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true", alias = "approval_email")]
    pub handoff_email: bool,
    #[serde(default)]
    pub emails: Vec<String>,
    #[serde(default = "default_true")]
    pub handoff_whatsapp: bool,
    #[serde(default)]
    pub whatsapp_frequency: Option<NotificationFrequency>,
    #[serde(default)]
    pub last_whatsapp_digest_at: Option<i64>,
    #[serde(default = "default_true")]
    pub handoff_web_push: bool,
}

impl NotificationConfig {
    /// Resolve the effective WhatsApp notification frequency, staying
    /// backwards-compatible with legacy records that only set `handoff_whatsapp`.
    pub fn effective_whatsapp_frequency(&self) -> NotificationFrequency {
        if !self.handoff_whatsapp {
            return NotificationFrequency::Off;
        }
        match self.whatsapp_frequency {
            Some(NotificationFrequency::Off) => NotificationFrequency::Off,
            Some(freq) => freq,
            None => NotificationFrequency::Instant,
        }
    }
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            handoff_email: true,
            emails: Vec::new(),
            handoff_whatsapp: true,
            whatsapp_frequency: None,
            last_whatsapp_digest_at: None,
            handoff_web_push: true,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Steps in the onboarding wizard, in display order.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStep {
    #[default]
    Basics,
    Channels,
    Launch,
}

impl OnboardingStep {
    pub const ALL: [OnboardingStep; 3] = [
        OnboardingStep::Basics,
        OnboardingStep::Channels,
        OnboardingStep::Launch,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OnboardingStep::Basics => "basics",
            OnboardingStep::Channels => "channels",
            OnboardingStep::Launch => "launch",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "basics" => Some(OnboardingStep::Basics),
            "channels" => Some(OnboardingStep::Channels),
            "launch" => Some(OnboardingStep::Launch),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            OnboardingStep::Basics => 0,
            OnboardingStep::Channels => 1,
            OnboardingStep::Launch => 2,
        }
    }
}

/// Onboarding state for the setup wizard.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct OnboardingState {
    #[serde(default)]
    pub step: OnboardingStep,
    #[serde(default)]
    pub business: BusinessInfo,
    #[serde(default)]
    pub notifications: NotificationConfig,
    #[serde(default)]
    pub conversation: ConversationConfig,
    #[serde(default)]
    pub profile_safety: SafetyState,
    #[serde(default = "default_wait_seconds")]
    pub default_wait_seconds: f64,
    #[serde(default)]
    pub completed: bool,
    /// Records the one-shot onboarding connection notice (`"connected"`,
    /// `"failed"`, or `"reminder_24h"`) so each user receives at most one.
    #[serde(default)]
    pub connect_notified: Option<String>,
}

impl Default for OnboardingState {
    fn default() -> Self {
        Self {
            step: OnboardingStep::default(),
            business: BusinessInfo::default(),
            notifications: NotificationConfig::default(),
            conversation: ConversationConfig::default(),
            profile_safety: SafetyState::default(),
            default_wait_seconds: default_wait_seconds(),
            completed: false,
            connect_notified: None,
        }
    }
}

// ============================================================================
// Billing Types: Reply Credits
// ============================================================================

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CreditSource {
    Purchase,
    Grant,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CreditEntry {
    pub amount: i64,
    pub source: CreditSource,
    pub expires_at: Option<String>,
    pub granted_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct TenantBilling {
    #[serde(default)]
    pub credits: Vec<CreditEntry>,
    #[serde(default)]
    pub replies_used: i64,
}

impl TenantBilling {
    pub fn has_credits(&self) -> bool {
        self.total_remaining() > 0
    }

    pub fn total_remaining(&self) -> i64 {
        self.credits.iter().map(|e| e.amount).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_step_round_trip_and_index() {
        for step in OnboardingStep::ALL {
            assert_eq!(OnboardingStep::from_wire(step.as_str()), Some(step));
        }
        assert_eq!(OnboardingStep::from_wire("persona"), None);
        for (i, step) in OnboardingStep::ALL.iter().enumerate() {
            assert_eq!(step.index(), i);
        }
    }

    #[test]
    fn plan_from_wire_rejects_unknown() {
        assert_eq!(Plan::from_wire("free"), Some(Plan::Free));
        assert_eq!(Plan::from_wire("paid"), Some(Plan::Paid));
        assert_eq!(Plan::from_wire("enterprise"), None);
    }

    #[test]
    fn plan_is_metered_only_for_paid() {
        assert!(Plan::Paid.is_metered());
        assert!(!Plan::Free.is_metered());
    }

    #[test]
    fn test_reply_response_serialization() {
        let canned = ReplyResponse::Canned {
            text: "hi".to_string(),
        };
        let s = serde_json::to_string(&canned).unwrap();
        assert!(s.contains("\"mode\":\"canned\""));
        assert!(s.contains("\"text\":\"hi\""));

        let ai = ReplyResponse::Ai;
        let s = serde_json::to_string(&ai).unwrap();
        assert_eq!(s, "{\"mode\":\"ai\"}");
    }

    #[test]
    fn reply_config_default_wait_seconds_is_zero_point_two_five() {
        assert_eq!(ReplyConfig::default().wait_seconds, 0.25);
        assert_eq!(default_wait_seconds(), 0.25);
    }

    #[test]
    fn normalize_wait_seconds_clamps_rounds_and_handles_non_finite() {
        assert_eq!(normalize_wait_seconds(-5.0), 0.0);
        assert_eq!(normalize_wait_seconds(0.0), 0.0);
        assert_eq!(normalize_wait_seconds(0.25), 0.25);
        assert_eq!(normalize_wait_seconds(0.75), 0.75);
        assert_eq!(normalize_wait_seconds(1.5), 1.5);
        assert_eq!(normalize_wait_seconds(1.264), 1.26);
        assert_eq!(normalize_wait_seconds(1.266), 1.27);
        assert_eq!(normalize_wait_seconds(5.0), 5.0);
        assert_eq!(normalize_wait_seconds(45.0), 5.0);
        assert_eq!(normalize_wait_seconds(f64::NAN), 0.25);
        assert_eq!(normalize_wait_seconds(f64::INFINITY), 0.25);
    }

    #[test]
    fn reply_config_deserializes_legacy_json_without_bot_prompt() {
        let legacy = r#"{"enabled":true,"response":{"mode":"ai"},"wait_seconds":3}"#;
        let parsed: ReplyConfig = serde_json::from_str(legacy).unwrap();
        assert!(parsed.enabled);
        assert_eq!(parsed.response, Some(ReplyResponse::Ai));
        assert_eq!(parsed.wait_seconds, 3.0);
        assert_eq!(parsed.bot_prompt, crate::prompt::DEFAULT_BOT_PROMPT);
        assert!(parsed.effective_rules().is_empty());

        let fractional = r#"{"enabled":true,"wait_seconds":0.75}"#;
        let parsed_frac: ReplyConfig = serde_json::from_str(fractional).unwrap();
        assert_eq!(parsed_frac.wait_seconds, 0.75);

        let zero = r#"{"enabled":true,"wait_seconds":0}"#;
        let parsed_zero: ReplyConfig = serde_json::from_str(zero).unwrap();
        assert_eq!(parsed_zero.wait_seconds, 0.0);
    }

    #[test]
    fn reply_config_effective_rules_migrates_legacy_canned() {
        let legacy = r#"{"enabled":true,"response":{"mode":"canned","text":"We are open 9-5."},"match_rule":"hours","wait_seconds":0}"#;
        let parsed: ReplyConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            parsed.effective_rules(),
            vec![StaticRule {
                match_rule: "hours".to_string(),
                reply_text: "We are open 9-5.".to_string(),
            }]
        );

        let serialized = serde_json::to_string(&parsed).unwrap();
        assert!(!serialized.contains("\"mode\""));
        assert!(!serialized.contains("\"response\""));
    }

    #[test]
    fn reply_config_effective_rules_prefers_new_rules_vec() {
        let cfg = ReplyConfig {
            rules: vec![StaticRule {
                match_rule: "pricing".to_string(),
                reply_text: "Starts at $10".to_string(),
            }],
            response: Some(ReplyResponse::Canned {
                text: "old".to_string(),
            }),
            match_rule: "old rule".to_string(),
            ..Default::default()
        };
        assert_eq!(
            cfg.effective_rules(),
            vec![StaticRule {
                match_rule: "pricing".to_string(),
                reply_text: "Starts at $10".to_string(),
            }]
        );
    }

    #[test]
    fn channel_serde_and_wire_strings_match() {
        assert_eq!(Channel::WhatsApp.as_str(), "whatsapp");
        assert_eq!(
            serde_json::to_string(&Channel::WhatsApp).unwrap(),
            "\"whatsapp\""
        );
        let parsed: Channel = serde_json::from_str("\"whatsapp\"").unwrap();
        assert_eq!(parsed, Channel::WhatsApp);
    }

    #[test]
    fn test_whatsapp_webhook_deserialization() {
        let json = r#"{
            "object": "whatsapp_business_account",
            "entry": [{
                "id": "123456789",
                "changes": [{
                    "field": "messages",
                    "value": {
                        "messaging_product": "whatsapp",
                        "metadata": {
                            "display_phone_number": "+1234567890",
                            "phone_number_id": "phone-123"
                        },
                        "contacts": [{
                            "wa_id": "user123",
                            "profile": {"name": "Test User"}
                        }],
                        "messages": [{
                            "from": "user123",
                            "id": "msg-123",
                            "timestamp": "1234567890",
                            "type": "text",
                            "text": {"body": "Hello!"}
                        }]
                    }
                }]
            }]
        }"#;

        let webhook: WhatsAppWebhook = serde_json::from_str(json).unwrap();
        assert_eq!(webhook.object, "whatsapp_business_account");
        assert_eq!(
            webhook.entry[0].changes[0].value.messages[0].from,
            "user123"
        );
    }

    #[test]
    fn conversation_config_resolve_uses_defaults_when_unset() {
        let cfg = ConversationConfig::default();
        let win = cfg.resolve();
        assert_eq!(
            win.idle_gap_mins,
            crate::prompt::DEFAULT_CONVERSATION_IDLE_GAP_MINS
        );
        assert_eq!(
            win.handoff_cooldown_mins,
            crate::prompt::DEFAULT_HANDOFF_COOLDOWN_MINS
        );
        assert_eq!(
            win.max_history_messages,
            crate::prompt::DEFAULT_CONVERSATION_MAX_MESSAGES
        );
    }

    #[test]
    fn conversation_config_resolve_honors_overrides_and_clamps_history_cap() {
        let cfg = ConversationConfig {
            idle_gap_mins: Some(30),
            handoff_cooldown_mins: Some(15),
            max_history_messages: Some(8),
        };
        let win = cfg.resolve();
        assert_eq!(win.idle_gap_mins, 30);
        assert_eq!(win.handoff_cooldown_mins, 15);
        assert_eq!(win.max_history_messages, 8);

        let over = ConversationConfig {
            max_history_messages: Some(200),
            ..Default::default()
        };
        assert_eq!(over.resolve().max_history_messages, 50);

        let under = ConversationConfig {
            max_history_messages: Some(1),
            ..Default::default()
        };
        assert_eq!(under.resolve().max_history_messages, 4);
    }

    #[test]
    fn session_round_trips_with_messages_and_conversation_id() {
        let session = Session {
            last_inbound_at: "2026-05-04T12:00:00.000Z".to_string(),
            handoff: None,
            conversation_id: "conv-abc".to_string(),
            messages: vec![
                ConversationMessage {
                    role: ConversationRole::User,
                    content: "hi there".to_string(),
                    at: "2026-05-04T12:00:00.000Z".to_string(),
                },
                ConversationMessage {
                    role: ConversationRole::Assistant,
                    content: "hello!".to_string(),
                    at: "2026-05-04T12:00:01.000Z".to_string(),
                },
            ],
            customer_phone: Some("+919820012345".to_string()),
            customer_name: Some("Asha".to_string()),
            ignored_reason: None,
            safety_human_responded: false,
        };
        let s = serde_json::to_string(&session).unwrap();
        let back: Session = serde_json::from_str(&s).unwrap();
        assert_eq!(back.conversation_id, "conv-abc");
        assert_eq!(back.messages.len(), 2);
        assert_eq!(back.messages[0].role, ConversationRole::User);
        assert_eq!(back.messages[1].role, ConversationRole::Assistant);
        assert_eq!(back.customer_phone.as_deref(), Some("+919820012345"));
        assert_eq!(back.customer_name.as_deref(), Some("Asha"));
        assert_eq!(back.ignored_reason, None);
    }

    #[test]
    fn session_deserializes_legacy_json_and_ignore_reasons() {
        let legacy = r#"{"last_inbound_at":"2026-05-04T12:00:00Z","conversation_id":"conv-old"}"#;
        let parsed: Session = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.conversation_id, "conv-old");
        assert_eq!(parsed.customer_phone, None);
        assert_eq!(parsed.customer_name, None);
        assert_eq!(parsed.ignored_reason, None);

        let user_init = Session {
            ignored_reason: Some(ConversationIgnoreReason::UserInitiated),
            ..Default::default()
        };
        let encoded = serde_json::to_string(&user_init).unwrap();
        assert!(encoded.contains("\"user_initiated\""));
        let back: Session = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            back.ignored_reason,
            Some(ConversationIgnoreReason::UserInitiated)
        );

        let safety = Session {
            ignored_reason: Some(ConversationIgnoreReason::SafetyViolation),
            ..Default::default()
        };
        let encoded_safety = serde_json::to_string(&safety).unwrap();
        assert!(encoded_safety.contains("\"safety_violation\""));
        let back_safety: Session = serde_json::from_str(&encoded_safety).unwrap();
        assert_eq!(
            back_safety.ignored_reason,
            Some(ConversationIgnoreReason::SafetyViolation)
        );
    }

    #[test]
    fn test_whatsapp_smb_message_echoes_deserialization() {
        let json = r#"{
            "object": "whatsapp_business_account",
            "entry": [{
                "id": "waba-123",
                "changes": [{
                    "field": "smb_message_echoes",
                    "value": {
                        "messaging_product": "whatsapp",
                        "metadata": {
                            "display_phone_number": "+919820012345",
                            "phone_number_id": "phone-123"
                        },
                        "message_echoes": [{
                            "from": "919820012345",
                            "to": "919820099999",
                            "id": "wamid.echo1",
                            "timestamp": "1733400000",
                            "type": "text",
                            "text": {"body": "Hi from my phone"}
                        }]
                    }
                }]
            }]
        }"#;

        let webhook: WhatsAppWebhook = serde_json::from_str(json).unwrap();
        assert_eq!(webhook.entry[0].changes[0].field, "smb_message_echoes");
        let echoes = &webhook.entry[0].changes[0].value.message_echoes;
        assert_eq!(echoes.len(), 1);
        assert_eq!(echoes[0].from, "919820012345");
        assert_eq!(echoes[0].to, "919820099999");
        assert_eq!(echoes[0].id, "wamid.echo1");
        assert_eq!(echoes[0].timestamp, "1733400000");
    }

    #[test]
    fn handoff_state_deserializes_legacy_and_enriched_json() {
        let legacy =
            r#"{"signaled_at":"2026-12-01T10:00:00Z","notified":true,"holding_replies_sent":1}"#;
        let parsed: HandoffState = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.signaled_at, "2026-12-01T10:00:00Z");
        assert!(parsed.notified);
        assert_eq!(parsed.holding_replies_sent, 1);
        assert_eq!(parsed.customer_phone, None);
        assert_eq!(parsed.customer_name, None);
        assert_eq!(parsed.reason, None);

        let enriched = HandoffState {
            signaled_at: "2026-12-04T12:00:00Z".to_string(),
            notified: true,
            holding_replies_sent: 2,
            customer_phone: Some("+919820012345".to_string()),
            customer_name: Some("Asha".to_string()),
            reason: Some("money_word".to_string()),
        };
        let encoded = serde_json::to_string(&enriched).unwrap();
        let back: HandoffState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(back.customer_phone.as_deref(), Some("+919820012345"));
        assert_eq!(back.customer_name.as_deref(), Some("Asha"));
        assert_eq!(back.reason.as_deref(), Some("money_word"));
    }

    #[test]
    fn notification_config_defaults_and_legacy_deserialization() {
        let def = NotificationConfig::default();
        assert!(def.enabled);
        assert!(def.handoff_email);
        assert!(def.handoff_whatsapp);
        assert_eq!(
            def.effective_whatsapp_frequency(),
            NotificationFrequency::Instant
        );
        assert!(def.handoff_web_push);

        let legacy = r#"{"handoff_email":false,"handoff_whatsapp":true,"whatsapp_phones":["+919710946563"]}"#;
        let parsed: NotificationConfig = serde_json::from_str(legacy).unwrap();
        assert!(parsed.enabled);
        assert!(!parsed.handoff_email);
        assert!(parsed.handoff_whatsapp);
        assert!(parsed.handoff_web_push);

        let custom = NotificationConfig {
            enabled: false,
            handoff_email: true,
            emails: vec!["owner@example.com".to_string()],
            handoff_whatsapp: true,
            handoff_web_push: false,
            ..Default::default()
        };
        let encoded = serde_json::to_string(&custom).unwrap();
        let round_trip: NotificationConfig = serde_json::from_str(&encoded).unwrap();
        assert!(!round_trip.enabled);
        assert!(round_trip.handoff_email);
        assert!(round_trip.handoff_whatsapp);
        assert!(!round_trip.handoff_web_push);
    }
}
