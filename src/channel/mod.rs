pub mod whatsapp;

use worker::*;

use crate::types::{Channel, InboundMessage};
use crate::whatsapp::WhatsAppSendError;

/// Dispatch an outbound reply to the matching channel adapter.
pub async fn send_reply(
    env: &Env,
    msg: &InboundMessage,
    reply: &str,
    account_token: Option<&str>,
) -> std::result::Result<(), WhatsAppSendError> {
    let target = msg.conversation_key();
    match msg.channel {
        Channel::WhatsApp => {
            whatsapp::send_reply(env, &msg.raw_metadata, &target, reply, account_token).await
        }
    }
}

/// Dispatch a typing indicator / read receipt to the matching channel adapter.
/// Returns `Ok(true)` if the indicator was sent, `Ok(false)` otherwise.
pub async fn send_typing_indicator(
    env: &Env,
    channel: &Channel,
    metadata: &serde_json::Value,
    account_token: Option<&str>,
) -> Result<bool> {
    match channel {
        Channel::WhatsApp => whatsapp::send_typing_indicator(env, metadata, account_token).await,
    }
}
