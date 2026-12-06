//! Owner-only reply simulator for Access-protected Worker Previews.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::Deserialize;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use worker::*;

use crate::helpers::{generate_id, now_iso};
use crate::storage::{delete_tenant_data, save_tenant, save_whatsapp_account};
use crate::types::{Channel, InboundMessage, Plan, Tenant, WhatsAppAccount};

const PATH: &str = "/preview/replies";
const PREVIEW_SUFFIX: &str = "-replybots.srv-cf.workers.dev";
const MAX_FORM_BYTES: usize = 4_096;
const MAX_MESSAGE_CHARS: usize = 500;

pub fn enabled(env: &Env) -> bool {
    env.var("ENVIRONMENT")
        .is_ok_and(|value| value.to_string() == "preview")
}

fn preview_host(host: &str, scheme: &str) -> bool {
    scheme == "https"
        && host.strip_suffix(PREVIEW_SUFFIX).is_some_and(|prefix| {
            !prefix.is_empty()
                && prefix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn local_host(host: &str, dev: bool) -> bool {
    dev && matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

#[derive(Deserialize)]
struct AccessHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct AccessClaims {
    iss: String,
    aud: Vec<String>,
    exp: i64,
    nbf: Option<i64>,
}

impl AccessClaims {
    fn allows(&self, issuer: &str, audience: &str, now: i64) -> bool {
        self.iss == issuer
            && self.aud.iter().any(|value| value == audience)
            && now < self.exp
            && self.nbf.is_none_or(|not_before| not_before <= now)
    }
}

// Static assets sit behind an internal router that doesn't forward ctx.access.
// Verify the signed assertion using the configured application's public keys.
async fn verify_access(request: &Request, env: &Env) -> Option<()> {
    let issuer = env.var("PREVIEW_ACCESS_ISSUER").ok()?.to_string();
    let audience = env.var("PREVIEW_ACCESS_AUDIENCE").ok()?.to_string();
    let token = request.headers().get("Cf-Access-Jwt-Assertion").ok()??;
    if token.len() > 16_384 || audience.is_empty() {
        return None;
    }
    let (signed, signature) = token.rsplit_once('.')?;
    let (header, claims) = signed.split_once('.')?;
    let header: AccessHeader =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
    let claims: AccessClaims =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).ok()?).ok()?;
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    if header.alg != "RS256" || !claims.allows(&issuer, &audience, crate::helpers::now_epoch_secs())
    {
        return None;
    }

    let certs_url = Url::parse(&format!("{issuer}/cdn-cgi/access/certs")).ok()?;
    let mut response = Fetch::Url(certs_url).send().await.ok()?;
    if response.status_code() != 200 {
        return None;
    }
    let jwks: serde_json::Value = response.json().await.ok()?;
    let jwk = jwks["keys"].as_array()?.iter().find(|key| {
        key["kid"].as_str() == Some(header.kid.as_str()) && key["kty"].as_str() == Some("RSA")
    })?;

    let scope = js_sys::global().unchecked_into::<web_sys::WorkerGlobalScope>();
    let crypto = scope.crypto().ok()?.subtle();
    let options = js_sys::JSON::parse(r#"{"name":"RSASSA-PKCS1-v1_5","hash":"SHA-256"}"#).ok()?;
    let key_data = js_sys::JSON::parse(&jwk.to_string()).ok()?;
    let usages = js_sys::Array::of1(&"verify".into());
    let key = JsFuture::from(
        crypto
            .import_key_with_object(
                "jwk",
                key_data.unchecked_ref(),
                options.unchecked_ref(),
                false,
                &usages,
            )
            .ok()?,
    )
    .await
    .ok()?
    .unchecked_into::<web_sys::CryptoKey>();
    let verified = JsFuture::from(
        crypto
            .verify_with_str_and_u8_array_and_u8_array(
                "RSASSA-PKCS1-v1_5",
                &key,
                &signature,
                signed.as_bytes(),
            )
            .ok()?,
    )
    .await
    .ok()?;
    verified.as_bool().filter(|verified| *verified).map(|_| ())
}

pub async fn handle(mut request: Request, env: Env) -> Result<Response> {
    let url = request.url()?;
    let host = url.host_str().unwrap_or_default();
    if !enabled(&env) {
        return Response::error("Not Found", 404);
    }
    if !local_host(host, crate::dev_bypass::active(&env))
        && (!preview_host(host, url.scheme()) || verify_access(&request, &env).await.is_none())
    {
        return Response::error("Not Found", 404);
    }

    match request.method() {
        Method::Get => return page(200, "", None),
        Method::Post => {}
        _ => return Response::error("Method Not Allowed", 405),
    }

    if request.headers().get("Origin")?.as_deref()
        != Some(url.origin().ascii_serialization().as_str())
    {
        return Response::error("Forbidden", 403);
    }

    let content_type = request.headers().get("Content-Type")?.unwrap_or_default();
    if content_type.split(';').next() != Some("application/x-www-form-urlencoded") {
        return Response::error("Unsupported Media Type", 415);
    }
    let length = request
        .headers()
        .get("Content-Length")?
        .and_then(|header| header.parse::<usize>().ok());
    if !length.is_some_and(|length| length <= MAX_FORM_BYTES) {
        return Response::error("Request body length must be at most 4096 bytes", 413);
    }
    let body = request.text().await?;
    let message = body
        .strip_prefix("message=")
        .filter(|_| body.len() <= MAX_FORM_BYTES)
        .and_then(|encoded| {
            urlencoding::decode(&encoded.replace('+', " "))
                .ok()
                .map(|v| v.into_owned())
        });
    let Some(message) = message
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.chars().count() <= MAX_MESSAGE_CHARS)
    else {
        return page(
            400,
            "",
            Some("Enter a synthetic message of 1 to 500 characters."),
        );
    };

    let db = env.d1("DB")?;
    if !crate::storage::take_preview_reply_slot(&db).await? {
        return page(
            429,
            message,
            Some("The preview simulator has reached its hourly limit."),
        );
    }

    match run_fixture(&db, &env, message).await {
        Ok(Some(reply)) => page(200, message, Some(&reply)),
        Ok(None) => page(
            200,
            message,
            Some("The reply pipeline did not produce a reply."),
        ),
        Err(error) => {
            console_error!("Preview reply simulator failed: {error:?}");
            page(
                502,
                message,
                Some("The preview could not generate a reply."),
            )
        }
    }
}

async fn run_fixture(db: &D1Database, env: &Env, body: &str) -> Result<Option<String>> {
    let tenant_id = format!("preview-reply-{}", generate_id());
    let account_id = generate_id();
    let now = now_iso();
    let tenant = Tenant {
        id: tenant_id.clone(),
        email: format!("{tenant_id}@example.invalid"),
        name: Some("Preview bakery".into()),
        plan: Plan::Free,
        created_at: now.clone(),
        updated_at: now.clone(),
        ..Tenant::default()
    };
    let account = WhatsAppAccount {
        id: account_id.clone(),
        tenant_id: tenant_id.clone(),
        name: "Preview bakery".into(),
        phone_number: "preview-bot".into(),
        phone_number_id: account_id.clone(),
        waba_id: None,
        auto_reply: crate::types::ReplyConfig {
            bot_prompt: "You answer for a fictional bakery. It opens daily from 8 am to 6 pm. You sell bread and pastries. Keep replies to two short sentences.".into(),
            ..Default::default()
        },
        canned_safety: Default::default(),
        created_at: now.clone(),
        updated_at: now,
    };
    let inbound = InboundMessage {
        id: generate_id(),
        channel: Channel::WhatsApp,
        sender: "preview-customer".into(),
        sender_name: Some("Preview customer".into()),
        recipient: "preview-bot".into(),
        reply_to: "preview-customer".into(),
        body: body.into(),
        has_attachment: false,
        tenant_id: tenant_id.clone(),
        channel_account_id: account_id,
        raw_metadata: serde_json::Value::Null,
    };

    let result = async {
        save_tenant(db, &tenant).await?;
        save_whatsapp_account(db, &account).await?;
        crate::pipeline::simulate_preview_reply(&inbound, db, env).await
    }
    .await;

    // This run owns freshly generated IDs and has no sign-in credentials.
    // The buffer is usually already drained, including on a failed AI call.
    let batch_key = format!("{tenant_id}:whatsapp:{}", inbound.conversation_key());
    let buffer_cleanup = async {
        db.prepare("DELETE FROM pending_inbound WHERE batch_key = ?")
            .bind(&[batch_key.into()])?
            .run()
            .await
    }
    .await;
    let tenant_cleanup = delete_tenant_data(db, &tenant_id).await;
    buffer_cleanup?;
    tenant_cleanup?;
    result
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn page(status: u16, message: &str, result: Option<&str>) -> Result<Response> {
    let result = result.map_or_else(String::new, |reply| {
        format!(
            "<section aria-live=\"polite\"><h2>Result</h2><p dir=\"auto\">{}</p></section>",
            escape_html(reply)
        )
    });
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>Reply preview · replybots</title>
<link rel="stylesheet" href="/css/reply-preview.css">
<body>
<main>
<p><a href="/">replybots</a></p>
<h1>Reply preview</h1>
<p>Test a synthetic customer message against a fictional bakery bot. It opens daily from 8 am to 6 pm.</p>
<form method="post" action="{PATH}">
<label for="message">Customer message</label>
<textarea id="message" name="message" required maxlength="{MAX_MESSAGE_CHARS}" rows="4" placeholder="What time do you open today?">{}</textarea>
<button type="submit">Generate preview reply</button>
</form>
{result}
<p class="note">This preview runs the reply pipeline inline and displays the result here. It sends no WhatsApp messages or notifications.</p>
</main>
</body>
</html>"#,
        escape_html(message)
    );
    let headers = Headers::new();
    headers.set("Content-Type", "text/html; charset=utf-8")?;
    headers.set("Cache-Control", "private, no-store")?;
    Ok(Response::ok(html)?
        .with_status(status)
        .with_headers(headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_remote_testing_to_access_protected_preview_ingress() {
        let preview = "pr-175-replybots.srv-cf.workers.dev";
        assert!(preview_host(preview, "https"));
        assert!(!preview_host(preview, "http"));
        for excluded in [
            "replybots.io",
            "replybots.srv-cf.workers.dev",
            "pr-175-replybots.other.workers.dev",
            "foo.bar-replybots.srv-cf.workers.dev",
            "pr-175-replybots.srv-cf.workers.dev.example.org",
        ] {
            assert!(!preview_host(excluded, "https"));
        }
    }

    #[test]
    fn requires_matching_application_and_time_for_access_claims() {
        let claims = AccessClaims {
            iss: "issuer".into(),
            aud: vec!["app".into()],
            exp: 20,
            nbf: Some(10),
        };
        assert!(claims.allows("issuer", "app", 10));
        assert!(!claims.allows("issuer", "other app", 10));
        assert!(!claims.allows("other issuer", "app", 10));
        assert!(!claims.allows("issuer", "app", 9));
        assert!(!claims.allows("issuer", "app", 20));
    }

    #[test]
    fn allows_local_dev_only_with_the_explicit_bypass() {
        assert!(local_host("localhost", true));
        assert!(!local_host("localhost", false));
        assert!(!local_host("example.org", true));
    }

    #[test]
    fn escapes_message_and_reply_as_text_content() {
        assert_eq!(escape_html("</textarea>&"), "&lt;/textarea&gt;&amp;");
    }
}
