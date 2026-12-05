//! Per-tenant Hibernatable WebSocket Durable Object for real-time dashboard
//! updates (new conversations, new replies, and handovers).
//!
//! Only metadata is broadcast — customer message bodies are never included.

use serde::{Deserialize, Serialize};
use worker::*;

/// Metadata-only real-time event pushed to connected tenant dashboard tabs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TenantEvent {
    /// `"new_conversation"`, `"new_reply"`, `"handover"`, `"safety_reply"`, or `"updated"`.
    pub kind: String,
    pub conversation_id: String,
    pub account_id: String,
    pub customer: String,
    pub bot: String,
    pub at: String,
}

#[durable_object]
pub struct TenantEventsDO {
    state: State,
    #[allow(dead_code)]
    env: Env,
}

impl DurableObject for TenantEventsDO {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let url = req.url()?;
        match (req.method(), url.path()) {
            (Method::Get, "/connect") => {
                let pair = WebSocketPair::new()?;
                let server = pair.server;
                let client = pair.client;
                self.state.accept_web_socket(&server);
                Response::from_websocket(client)
            }
            (Method::Post, "/broadcast") => {
                let payload = req.text().await?;
                for ws in self.state.get_websockets() {
                    if ws.send_with_str(&payload).is_err() {
                        let _ = ws.close(Some(1011), Some("send failed"));
                    }
                }
                Response::ok("OK")
            }
            _ => Response::error("Not Found", 404),
        }
    }

    async fn websocket_message(
        &self,
        ws: WebSocket,
        message: WebSocketIncomingMessage,
    ) -> Result<()> {
        if let WebSocketIncomingMessage::String(text) = message {
            if text.trim() == "ping" {
                let _ = ws.send_with_str("pong");
            }
        }
        Ok(())
    }

    async fn websocket_close(
        &self,
        _ws: WebSocket,
        _code: usize,
        _reason: String,
        _was_clean: bool,
    ) -> Result<()> {
        Ok(())
    }

    async fn websocket_error(&self, _ws: WebSocket, _error: Error) -> Result<()> {
        Ok(())
    }
}

/// Upgrade an authenticated `GET /api/events` request into a hibernatable
/// WebSocket on the tenant's `TenantEventsDO`.
pub async fn handle_ws_connect(req: Request, env: Env, tenant_id: &str) -> Result<Response> {
    let upgrade = req
        .headers()
        .get("Upgrade")
        .ok()
        .flatten()
        .unwrap_or_default();
    if !upgrade.eq_ignore_ascii_case("websocket") {
        return crate::api::error(
            "upgrade_required",
            "Expected Upgrade: websocket header.",
            426,
        );
    }

    let ns = env.durable_object("TENANT_EVENTS")?;
    let id = ns.id_from_name(tenant_id)?;
    let stub = id.get_stub()?;

    let headers = Headers::new();
    headers.set("Upgrade", "websocket")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let do_req = Request::new_with_init("https://do.internal/connect", &init)?;
    stub.fetch_with_request(do_req).await
}

/// Best-effort broadcast of a metadata-only event to all open dashboard tabs
/// for `tenant_id`. Silently no-ops if the binding is absent or delivery fails.
pub async fn broadcast_tenant_event(env: &Env, tenant_id: &str, event: &TenantEvent) {
    let Ok(ns) = env.durable_object("TENANT_EVENTS") else {
        return;
    };
    let Ok(id) = ns.id_from_name(tenant_id) else {
        return;
    };
    let Ok(stub) = id.get_stub() else {
        return;
    };
    let Ok(body) = serde_json::to_string(event) else {
        return;
    };
    let headers = Headers::new();
    let _ = headers.set("Content-Type", "application/json");
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(wasm_bindgen::JsValue::from_str(&body)));
    let Ok(req) = Request::new_with_init("https://do.internal/broadcast", &init) else {
        return;
    };
    let _ = stub.fetch_with_request(req).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_event_serializes_metadata_only() {
        let evt = TenantEvent {
            kind: "handover".into(),
            conversation_id: "conv-123".into(),
            account_id: "wa-1".into(),
            customer: "Asha".into(),
            bot: "Nutmeg Bakery".into(),
            at: "2026-12-05T12:30:00Z".into(),
        };
        let val = serde_json::to_value(&evt).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj.len(), 6);
        assert_eq!(obj.get("kind").and_then(|v| v.as_str()), Some("handover"));
        assert!(!obj.contains_key("body"));
        assert!(!obj.contains_key("messages"));

        let back: TenantEvent = serde_json::from_value(val).unwrap();
        assert_eq!(back, evt);
    }
}
