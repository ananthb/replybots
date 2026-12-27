use worker::*;

pub const DEFAULT_HANDOVER_TEMPLATE_NAME: &str = "replybots_handover_alert";
pub const DEFAULT_CONNECTED_TEMPLATE_NAME: &str = "replybots_connected";
pub const DEFAULT_DIGEST_TEMPLATE_NAME: &str = "replybots_digest";
pub const DEFAULT_HANDOVER_TEMPLATE_LANG: &str = "en";

#[derive(Debug)]
pub enum WhatsAppSendError {
    NotSent(Error),
    Rejected { status: u16, error: Error },
    DeliveryUnknown(Error),
}

impl WhatsAppSendError {
    pub fn into_error(self) -> Error {
        match self {
            Self::NotSent(error) | Self::Rejected { error, .. } | Self::DeliveryUnknown(error) => {
                error
            }
        }
    }
}

fn classify_dispatch_error(status: u16, error: Error) -> WhatsAppSendError {
    // A timeout or upstream failure can happen after Meta accepted the request.
    if (400..500).contains(&status) && status != 408 {
        WhatsAppSendError::Rejected { status, error }
    } else {
        WhatsAppSendError::DeliveryUnknown(error)
    }
}

/// Send a WhatsApp message via Meta Graph API
pub async fn send_whatsapp_message(
    access_token: &str,
    phone_number_id: &str,
    to: &str,
    text: &str,
) -> Result<()> {
    dispatch_whatsapp_reply(access_token, phone_number_id, to, text)
        .await
        .map_err(WhatsAppSendError::into_error)
}

pub async fn dispatch_whatsapp_reply(
    access_token: &str,
    phone_number_id: &str,
    to: &str,
    text: &str,
) -> std::result::Result<(), WhatsAppSendError> {
    let payload = serde_json::json!({
        "messaging_product": "whatsapp",
        "to": to,
        "type": "text",
        "text": {
            "body": text
        }
    });
    dispatch_whatsapp_messages(access_token, phone_number_id, &payload).await
}

/// Send a WhatsApp template message via Meta Graph API (e.g. Utility template
/// with body parameters and an optional dynamic URL button parameter).
pub async fn send_whatsapp_template_message(
    access_token: &str,
    phone_number_id: &str,
    to: &str,
    template_name: &str,
    lang_code: &str,
    body_params: &[&str],
    button_url_param: Option<&str>,
) -> Result<()> {
    let payload =
        build_template_payload(to, template_name, lang_code, body_params, button_url_param);
    post_whatsapp_messages(access_token, phone_number_id, &payload).await
}

fn build_template_payload(
    to: &str,
    template_name: &str,
    lang_code: &str,
    body_params: &[&str],
    button_url_param: Option<&str>,
) -> serde_json::Value {
    let mut components = Vec::new();
    if !body_params.is_empty() {
        let params: Vec<serde_json::Value> = body_params
            .iter()
            .map(|p| serde_json::json!({ "type": "text", "text": p }))
            .collect();
        components.push(serde_json::json!({
            "type": "body",
            "parameters": params,
        }));
    }
    if let Some(param) = button_url_param.map(str::trim).filter(|s| !s.is_empty()) {
        components.push(serde_json::json!({
            "type": "button",
            "sub_type": "url",
            "index": "0",
            "parameters": [
                {
                    "type": "text",
                    "text": param
                }
            ]
        }));
    }
    serde_json::json!({
        "messaging_product": "whatsapp",
        "to": to,
        "type": "template",
        "template": {
            "name": template_name,
            "language": {
                "code": lang_code
            },
            "components": components
        }
    })
}

/// Build the Meta Graph API payload for creating the Utility handover alert
/// template (`POST /{waba_id}/message_templates`).
pub fn handover_alert_template_payload(template_name: &str, lang: &str) -> serde_json::Value {
    let name = if template_name.trim().is_empty() {
        DEFAULT_HANDOVER_TEMPLATE_NAME
    } else {
        template_name.trim()
    };
    let language = if lang.trim().is_empty() {
        DEFAULT_HANDOVER_TEMPLATE_LANG
    } else {
        lang.trim()
    };
    serde_json::json!({
        "name": name,
        "language": language,
        "category": "UTILITY",
        "components": [
            {
                "type": "BODY",
                "text": "Handover needed on {{1}}: customer {{2}} requires attention ({{3}}). Review in https://replybots.io/dashboard/conversations",
                "example": {
                    "body_text": [[
                        "+91 63692 83760",
                        "+91 97109 46563",
                        "Customer needs a human"
                    ]]
                }
            },
            {
                "type": "BUTTONS",
                "buttons": [
                    {
                        "type": "URL",
                        "text": "Open WhatsApp chat",
                        "url": "https://wa.me/{{1}}",
                        "example": ["https://wa.me/919710946563"]
                    }
                ]
            }
        ]
    })
}

fn find_existing_template_status(body: &serde_json::Value, template_name: &str) -> Option<String> {
    body.get("data")?.as_array()?.iter().find_map(|entry| {
        let name = entry.get("name")?.as_str()?;
        if name == template_name {
            Some(
                entry
                    .get("status")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("EXISTS")
                    .to_string(),
            )
        } else {
            None
        }
    })
}

/// Build the Meta Graph API payload for creating the Utility onboarding
/// connected welcome template (`POST /{waba_id}/message_templates`).
pub fn connected_template_payload(template_name: &str, lang: &str) -> serde_json::Value {
    let name = if template_name.trim().is_empty() {
        DEFAULT_CONNECTED_TEMPLATE_NAME
    } else {
        template_name.trim()
    };
    let language = if lang.trim().is_empty() {
        DEFAULT_HANDOVER_TEMPLATE_LANG
    } else {
        lang.trim()
    };
    serde_json::json!({
        "name": name,
        "language": language,
        "category": "UTILITY",
        "components": [
            {
                "type": "BODY",
                "text": "Your WhatsApp number {{1}} is connected to ReplyBots. You'll receive notifications about new chats needing attention here. Dashboard: {{2}} — Notification frequency settings: {{3}}",
                "example": {
                    "body_text": [[
                        "+91 63692 83760",
                        "https://replybots.io/dashboard",
                        "https://replybots.io/dashboard/settings"
                    ]]
                }
            }
        ]
    })
}

/// Build the Meta Graph API payload for creating the Utility digest template
/// (`POST /{waba_id}/message_templates`).
pub fn digest_template_payload(template_name: &str, lang: &str) -> serde_json::Value {
    let name = if template_name.trim().is_empty() {
        DEFAULT_DIGEST_TEMPLATE_NAME
    } else {
        template_name.trim()
    };
    let language = if lang.trim().is_empty() {
        DEFAULT_HANDOVER_TEMPLATE_LANG
    } else {
        lang.trim()
    };
    serde_json::json!({
        "name": name,
        "language": language,
        "category": "UTILITY",
        "components": [
            {
                "type": "BODY",
                "text": "ReplyBots {{1}} update: {{2}} chat(s) need attention ({{3}} active). Open conversations: {{4}} — Notification settings: {{5}}",
                "example": {
                    "body_text": [[
                        "hourly",
                        "2",
                        "5",
                        "https://replybots.io/dashboard/conversations",
                        "https://replybots.io/dashboard/settings"
                    ]]
                }
            }
        ]
    })
}

/// Ensure the Utility handover alert template exists on the given WABA.
///
/// Checks `GET /{waba_id}/message_templates?name={template_name}` first and
/// returns its current status (`"APPROVED"`, `"PENDING"`, etc.) if present;
/// otherwise creates it via `POST /{waba_id}/message_templates` and returns
/// the created status (defaulting to `"CREATED"`).
pub async fn ensure_whatsapp_template(
    access_token: &str,
    waba_id: &str,
    template_name: &str,
    lang: &str,
) -> Result<String> {
    let name = if template_name.trim().is_empty() {
        DEFAULT_HANDOVER_TEMPLATE_NAME
    } else {
        template_name.trim()
    };
    let language = if lang.trim().is_empty() {
        DEFAULT_HANDOVER_TEMPLATE_LANG
    } else {
        lang.trim()
    };
    let payload = handover_alert_template_payload(name, language);
    ensure_whatsapp_template_with_payload(access_token, waba_id, name, &payload).await
}

/// Ensure any Utility template exists on the given WABA, creating it with
/// `payload` when absent.
pub async fn ensure_whatsapp_template_with_payload(
    access_token: &str,
    waba_id: &str,
    template_name: &str,
    payload: &serde_json::Value,
) -> Result<String> {
    let name = template_name.trim();
    let get_url = format!(
        "https://graph.facebook.com/{}/{}/message_templates?name={}",
        crate::META_API_VERSION,
        waba_id.trim(),
        urlencoding::encode(name)
    );
    let get_headers = Headers::new();
    get_headers.set("Authorization", &format!("Bearer {}", access_token))?;
    let get_req = Request::new_with_init(
        &get_url,
        RequestInit::new()
            .with_method(Method::Get)
            .with_headers(get_headers),
    )?;
    let mut get_resp = Fetch::Request(get_req).send().await?;
    if get_resp.status_code().to_string().starts_with('2') {
        if let Ok(json) = get_resp.json::<serde_json::Value>().await {
            if let Some(status) = find_existing_template_status(&json, name) {
                return Ok(status);
            }
        }
    }

    let post_url = format!(
        "https://graph.facebook.com/{}/{}/message_templates",
        crate::META_API_VERSION,
        waba_id.trim()
    );
    let post_headers = Headers::new();
    post_headers.set("Authorization", &format!("Bearer {}", access_token))?;
    post_headers.set("Content-Type", "application/json")?;
    let post_req = Request::new_with_init(
        &post_url,
        RequestInit::new()
            .with_method(Method::Post)
            .with_headers(post_headers)
            .with_body(Some(wasm_bindgen::JsValue::from_str(&payload.to_string()))),
    )?;
    let mut post_resp = Fetch::Request(post_req).send().await?;
    if !post_resp.status_code().to_string().starts_with('2') {
        let status = post_resp.status_code();
        let err_body = post_resp.text().await.unwrap_or_default();
        let snippet: String = err_body.chars().take(240).collect();
        return Err(Error::from(format!(
            "WhatsApp template create error (HTTP {status}): {snippet}"
        )));
    }

    let created_status = post_resp
        .json::<serde_json::Value>()
        .await
        .ok()
        .and_then(|v| {
            v.get("status")
                .and_then(|s| s.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| "CREATED".to_string());
    Ok(created_status)
}

/// Mark an inbound WhatsApp message as read and show the native typing indicator ("...").
pub async fn send_whatsapp_typing_indicator(
    access_token: &str,
    phone_number_id: &str,
    message_id: &str,
) -> Result<()> {
    let payload = serde_json::json!({
        "messaging_product": "whatsapp",
        "status": "read",
        "message_id": message_id,
        "typing_indicator": {
            "type": "text"
        }
    });
    post_whatsapp_messages(access_token, phone_number_id, &payload).await
}

async fn post_whatsapp_messages(
    access_token: &str,
    phone_number_id: &str,
    payload: &serde_json::Value,
) -> Result<()> {
    dispatch_whatsapp_messages(access_token, phone_number_id, payload)
        .await
        .map_err(WhatsAppSendError::into_error)
}

async fn dispatch_whatsapp_messages(
    access_token: &str,
    phone_number_id: &str,
    payload: &serde_json::Value,
) -> std::result::Result<(), WhatsAppSendError> {
    let url = format!(
        "https://graph.facebook.com/{}/{}/messages",
        crate::META_API_VERSION,
        phone_number_id
    );

    let headers = Headers::new();
    headers
        .set("Authorization", &format!("Bearer {}", access_token))
        .map_err(WhatsAppSendError::NotSent)?;
    headers
        .set("Content-Type", "application/json")
        .map_err(WhatsAppSendError::NotSent)?;

    let request = Request::new_with_init(
        &url,
        RequestInit::new()
            .with_method(Method::Post)
            .with_headers(headers)
            .with_body(Some(wasm_bindgen::JsValue::from_str(&payload.to_string()))),
    )
    .map_err(WhatsAppSendError::NotSent)?;

    let mut response = Fetch::Request(request)
        .send()
        .await
        .map_err(WhatsAppSendError::DeliveryUnknown)?;

    let status = response.status_code();
    if !(200..300).contains(&status) {
        let err_body = response.text().await.unwrap_or_default();
        let snippet: String = err_body.chars().take(240).collect();
        let error = Error::from(format!("WhatsApp API error (HTTP {status}): {snippet}"));
        return Err(classify_dispatch_error(status, error));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_error_distinguishes_rejection_from_unknown_delivery() {
        for status in [400, 401, 403, 429] {
            assert!(matches!(
                classify_dispatch_error(status, Error::from("rejected")),
                WhatsAppSendError::Rejected { status: actual, .. } if actual == status
            ));
        }
        for status in [408, 500, 502, 504] {
            assert!(matches!(
                classify_dispatch_error(status, Error::from("delivery unknown")),
                WhatsAppSendError::DeliveryUnknown(_)
            ));
        }
    }

    #[test]
    fn build_template_payload_with_body_and_button_url_param() {
        let payload = build_template_payload(
            "919710946563",
            "replybots_handover_alert",
            "en",
            &["Bakery Bot", "+919820011111", "Customer needs a human"],
            Some("919820011111"),
        );

        assert_eq!(payload["messaging_product"], "whatsapp");
        assert_eq!(payload["to"], "919710946563");
        assert_eq!(payload["type"], "template");
        assert_eq!(payload["template"]["name"], "replybots_handover_alert");
        assert_eq!(payload["template"]["language"]["code"], "en");

        let components = payload["template"]["components"].as_array().unwrap();
        assert_eq!(components.len(), 2);
        assert_eq!(components[0]["type"], "body");
        assert_eq!(components[0]["parameters"].as_array().unwrap().len(), 3);
        assert_eq!(components[0]["parameters"][0]["text"], "Bakery Bot");
        assert_eq!(components[0]["parameters"][1]["text"], "+919820011111");
        assert_eq!(
            components[0]["parameters"][2]["text"],
            "Customer needs a human"
        );

        assert_eq!(components[1]["type"], "button");
        assert_eq!(components[1]["sub_type"], "url");
        assert_eq!(components[1]["index"], "0");
        assert_eq!(components[1]["parameters"][0]["type"], "text");
        assert_eq!(components[1]["parameters"][0]["text"], "919820011111");
    }

    #[test]
    fn build_template_payload_without_button_url_param() {
        let payload = build_template_payload(
            "919710946563",
            "replybots_handover_alert",
            "en_US",
            &["Bakery Bot", "+919820011111", "Risk check triggered"],
            None,
        );

        let components = payload["template"]["components"].as_array().unwrap();
        assert_eq!(components.len(), 1);
        assert_eq!(components[0]["type"], "body");
        assert_eq!(payload["template"]["language"]["code"], "en_US");

        // Empty or whitespace-only button param is also omitted.
        let payload_empty = build_template_payload(
            "919710946563",
            "replybots_handover_alert",
            "en",
            &["Bakery Bot"],
            Some("   "),
        );
        assert_eq!(
            payload_empty["template"]["components"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn handover_alert_template_payload_matches_meta_utility_spec() {
        let payload = handover_alert_template_payload("replybots_handover_alert", "en");
        assert_eq!(payload["name"], "replybots_handover_alert");
        assert_eq!(payload["language"], "en");
        assert_eq!(payload["category"], "UTILITY");

        let components = payload["components"].as_array().unwrap();
        assert_eq!(components.len(), 2);

        assert_eq!(components[0]["type"], "BODY");
        assert_eq!(
            components[0]["text"],
            "Handover needed on {{1}}: customer {{2}} requires attention ({{3}}). Review in https://replybots.io/dashboard/conversations"
        );
        assert_eq!(
            components[0]["example"]["body_text"][0],
            serde_json::json!([
                "+91 63692 83760",
                "+91 97109 46563",
                "Customer needs a human"
            ])
        );

        assert_eq!(components[1]["type"], "BUTTONS");
        let buttons = components[1]["buttons"].as_array().unwrap();
        assert_eq!(buttons.len(), 1);
        assert_eq!(buttons[0]["type"], "URL");
        assert_eq!(buttons[0]["text"], "Open WhatsApp chat");
        assert_eq!(buttons[0]["url"], "https://wa.me/{{1}}");
        assert_eq!(
            buttons[0]["example"],
            serde_json::json!(["https://wa.me/919710946563"])
        );

        // Blank name/lang fall back to defaults.
        let defaulted = handover_alert_template_payload("  ", "");
        assert_eq!(defaulted["name"], DEFAULT_HANDOVER_TEMPLATE_NAME);
        assert_eq!(defaulted["language"], DEFAULT_HANDOVER_TEMPLATE_LANG);
    }

    #[test]
    fn find_existing_template_status_matches_exact_name() {
        let resp = serde_json::json!({
            "data": [
                { "name": "other_template", "status": "APPROVED" },
                { "name": "replybots_handover_alert", "status": "PENDING" }
            ]
        });
        assert_eq!(
            find_existing_template_status(&resp, "replybots_handover_alert").as_deref(),
            Some("PENDING")
        );
        assert_eq!(find_existing_template_status(&resp, "missing"), None);
    }
}
