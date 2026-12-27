//! # replybots
//!
//! WhatsApp auto-reply platform for small businesses.

use worker::*;

mod ai;
mod api;
mod billing;
mod channel;
mod crypto;
mod dev_bypass;
mod email;
mod escalations;
mod events_do;
mod handlers;
mod helpers;
mod locale;
mod metrics;
mod pipeline;
mod preview_replies;
mod prompt;
mod risk;
mod safety;
mod shell;
mod storage;
mod types;
mod whatsapp;

pub use events_do::TenantEventsDO;
pub use types::*;

/// Meta Graph API version used across all Facebook/WhatsApp API calls.
pub const META_API_VERSION: &str = "v21.0";

const LOGO_SVG: &str = include_str!("../assets/logo.svg");
const WEBMANIFEST: &str = include_str!("../assets/site.webmanifest");
const BROWSERCONFIG: &str = include_str!("../assets/browserconfig.xml");
const FAVICON_16: &[u8] = include_bytes!("../assets/favicon-16.png");
const FAVICON_32: &[u8] = include_bytes!("../assets/favicon-32.png");
const APPLE_TOUCH_ICON: &[u8] = include_bytes!("../assets/apple-touch-icon.png");
const LOGO_192: &[u8] = include_bytes!("../assets/logo-192.png");
const LOGO_512: &[u8] = include_bytes!("../assets/logo-512.png");
const MSTILE_150: &[u8] = include_bytes!("../assets/mstile-150x150.png");

fn add_security_headers(resp: &mut Response, is_dev: bool) -> Result<()> {
    let headers = resp.headers_mut();
    headers.set("X-Frame-Options", "DENY")?;
    headers.set("X-Content-Type-Options", "nosniff")?;
    headers.set("Referrer-Policy", "strict-origin-when-cross-origin")?;
    headers.set(
        "Permissions-Policy",
        "camera=(), microphone=(), geolocation=(), payment=(self \"https://checkout.razorpay.com\")",
    )?;
    let (img_extra, form_action_extra) = if is_dev {
        (
            " blob:",
            " http://localhost:* http://127.0.0.1:* https://localhost:* https://127.0.0.1:*",
        )
    } else {
        ("", "")
    };
    let csp = format!(
        "default-src 'self'; \
         script-src 'self' https://checkout.razorpay.com https://connect.facebook.net https://static.cloudflareinsights.com; \
         style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: https:{img_extra}; \
         connect-src 'self' https://www.facebook.com https://graph.facebook.com https://connect.facebook.net https://*.facebook.com https://api.razorpay.com https://cloudflareinsights.com https://*.cloudflareinsights.com; \
         frame-src https://www.facebook.com https://*.facebook.com https://api.razorpay.com https://checkout.razorpay.com; \
         base-uri 'self'; \
         form-action 'self'{form_action_extra}; \
         object-src 'none'"
    );
    headers.set("Content-Security-Policy", &csp)?;
    Ok(())
}

fn serve_text(body: &str, content_type: &str) -> Result<Response> {
    let headers = Headers::new();
    headers.set("Content-Type", content_type)?;
    headers.set("Cache-Control", "public, max-age=31536000")?;
    Ok(Response::ok(body)?.with_headers(headers))
}

fn serve_png(body: &[u8]) -> Result<Response> {
    let headers = Headers::new();
    headers.set("Content-Type", "image/png")?;
    headers.set("Cache-Control", "public, max-age=31536000")?;
    Ok(Response::from_bytes(body.to_vec())?.with_headers(headers))
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, ctx: Context) -> Result<Response> {
    console_error_panic_hook::set_once();
    let is_dev = dev_bypass::active(&env);
    let mut resp = handle_request(req, env, &ctx).await?;
    let is_html = resp
        .headers()
        .get("Content-Type")
        .ok()
        .flatten()
        .is_some_and(|ct| ct.contains("text/html"));
    if is_html {
        add_security_headers(&mut resp, is_dev)?;
    }
    Ok(resp)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReplyQueue {
    Primary,
    DeadLetter,
}

fn reply_queue_kind(name: &str) -> Option<ReplyQueue> {
    match name {
        "replybots-replies" => Some(ReplyQueue::Primary),
        "replybots-replies-dlq" => Some(ReplyQueue::DeadLetter),
        _ => None,
    }
}

#[event(scheduled)]
async fn scheduled(_event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    console_error_panic_hook::set_once();
    escalations::run_24h_connect_reminders(&env).await;
    escalations::run_whatsapp_digests(&env).await;
}

#[event(queue)]
async fn queue(message_batch: MessageBatch<()>, env: Env, _ctx: Context) -> Result<()> {
    console_error_panic_hook::set_once();
    let kind = reply_queue_kind(&message_batch.queue())
        .ok_or_else(|| Error::from("Unexpected reply queue"))?;
    let is_dead_letter = kind == ReplyQueue::DeadLetter;

    for msg in message_batch.raw_iter() {
        let job = match serde_wasm_bindgen::from_value(msg.body()) {
            Ok(job) if pipeline::validate_reply_job(&job).is_ok() => job,
            _ => {
                console_log!("Invalid reply queue message {}", msg.id());
                if is_dead_letter {
                    msg.ack();
                } else {
                    msg.retry();
                }
                continue;
            }
        };
        let result = if is_dead_letter {
            pipeline::process_dead_letter_reply(&job, &env).await
        } else {
            pipeline::process_queued_reply(&job, &env).await
        };
        match result {
            Ok(()) => msg.ack(),
            Err(e) => {
                console_log!(
                    "Reply queue processing failed for batch_id={} (dead_letter={is_dead_letter}), retrying: {:?}",
                    job.batch_id,
                    e
                );
                msg.retry();
            }
        }
    }
    Ok(())
}

fn serve_shell(status: u16) -> Result<Response> {
    let headers = Headers::new();
    headers.set("Content-Type", "text/html; charset=utf-8")?;
    headers.set("Cache-Control", "no-store")?;
    Ok(Response::ok(shell::html())?
        .with_status(status)
        .with_headers(headers))
}

fn is_dashboard_bot_edit_route(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/dashboard/bots/") else {
        return false;
    };
    let Some(id) = rest.strip_suffix("/edit") else {
        return false;
    };
    !id.is_empty() && !id.contains('/')
}

fn is_app_route(path: &str) -> bool {
    matches!(
        path,
        "/" | "/index.html"
            | "/demo"
            | "/terms"
            | "/privacy"
            | "/data-deletion"
            | "/wizard"
            | "/dashboard"
            | "/dashboard/bots"
            | "/dashboard/channels"
            | "/dashboard/conversations"
            | "/dashboard/handovers"
            | "/dashboard/credits"
            | "/dashboard/billing"
            | "/dashboard/settings"
    ) || path.starts_with("/wizard/")
        || is_dashboard_bot_edit_route(path)
}

async fn handle_request(req: Request, env: Env, ctx: &Context) -> Result<Response> {
    let url = req.url()?;
    let path = url.path();
    let method = req.method();

    let host = url.host_str().unwrap_or("");
    let req_base = format!("{}://{}", url.scheme(), host);

    match path {
        "/preview/replies" => return preview_replies::handle(req, env).await,
        "/robots.txt" => {
            let body = format!(
                "User-agent: *\nAllow: /\nAllow: /demo\nAllow: /terms\nAllow: /privacy\nAllow: /data-deletion\nDisallow: /api\nDisallow: /dashboard\nDisallow: /wizard\nDisallow: /auth\nDisallow: /webhook\nDisallow: /whatsapp\n\nSitemap: {req_base}/sitemap.txt\n"
            );
            return serve_text(&body, "text/plain");
        }
        "/sitemap.txt" => {
            let body = format!(
                "{req_base}/\n{req_base}/demo\n{req_base}/terms\n{req_base}/privacy\n{req_base}/data-deletion\n"
            );
            return serve_text(&body, "text/plain");
        }
        "/logo.svg" => return serve_text(LOGO_SVG, "image/svg+xml"),
        "/site.webmanifest" => return serve_text(WEBMANIFEST, "application/manifest+json"),
        "/browserconfig.xml" => return serve_text(BROWSERCONFIG, "application/xml"),
        "/favicon-16.png" => return serve_png(FAVICON_16),
        "/favicon-32.png" => return serve_png(FAVICON_32),
        "/apple-touch-icon.png" => return serve_png(APPLE_TOUCH_ICON),
        "/logo-192.png" => return serve_png(LOGO_192),
        "/logo-512.png" => return serve_png(LOGO_512),
        "/mstile-150x150.png" => return serve_png(MSTILE_150),
        _ => {}
    }

    if (path == "/api/bootstrap" && method == Method::Get)
        || (path == "/api/demo/chat" && method == Method::Post)
    {
        return api::handle(req, env, path).await;
    }

    let public_base = env
        .var("PUBLIC_BASE_URL")
        .map(|v| v.to_string())
        .unwrap_or_default();
    if public_base.is_empty() {
        console_log!("PUBLIC_BASE_URL is not set");
        return Response::error(
            "Service unavailable: PUBLIC_BASE_URL is not configured",
            503,
        );
    }

    if path == "/health" {
        return handlers::health::handle_health(req, env).await;
    }

    if path == "/webhook/razorpay" && method == Method::Post {
        return billing::webhook::handle_razorpay_webhook(req, env).await;
    }
    if path == "/webhook"
        || path.starts_with("/webhook/")
        || path == "/webhooks"
        || path.starts_with("/webhooks/")
        || path == "/api/webhook"
        || path.starts_with("/api/webhook/")
    {
        return handlers::handle_webhook(req, env, ctx, path, method).await;
    }

    if path == "/api" || path.starts_with("/api/") {
        return api::handle(req, env, path).await;
    }

    if path == "/data-deletion" && method != Method::Get && method != Method::Head {
        return handlers::handle_data_deletion(req, env, method).await;
    }

    let needs_essentials = path.starts_with("/auth") || path.starts_with("/whatsapp/signup");
    if needs_essentials && !handlers::health::essentials_missing(&env).is_empty() {
        let headers = Headers::new();
        headers.set("Retry-After", "60")?;
        headers.set("Cache-Control", "no-store")?;
        return Ok(Response::error("Temporarily unavailable", 503)?.with_headers(headers));
    }

    if path.starts_with("/auth/") {
        return handlers::handle_auth(req, env, path, method).await;
    }

    if path.starts_with("/whatsapp/signup/") {
        return handlers::handle_whatsapp_signup(req, env, path, method).await;
    }

    if is_app_route(path) {
        return serve_shell(200);
    }

    serve_shell(404)
}

#[cfg(test)]
mod route_tests {
    use super::*;

    #[test]
    fn reply_queue_names_select_separate_handlers() {
        assert_eq!(
            reply_queue_kind("replybots-replies"),
            Some(ReplyQueue::Primary)
        );
        assert_eq!(
            reply_queue_kind("replybots-replies-dlq"),
            Some(ReplyQueue::DeadLetter)
        );
        assert_eq!(reply_queue_kind("replybots-replies-preview"), None);
    }

    #[test]
    fn app_routes_include_conversations_handovers_and_single_segment_bot_edit() {
        assert!(is_app_route("/dashboard"));
        assert!(is_app_route("/dashboard/conversations"));
        assert!(is_app_route("/dashboard/handovers"));
        assert!(is_app_route("/dashboard/bots/wa-123/edit"));
        assert!(is_app_route("/dashboard/bots/abc_456/edit"));

        assert!(!is_app_route("/dashboard/bots//edit"));
        assert!(!is_app_route("/dashboard/bots/edit"));
        assert!(!is_app_route("/dashboard/bots/wa-123/extra/edit"));
        assert!(!is_app_route("/dashboard/bots/wa-123"));
        assert!(!is_app_route("/dashboard/unknown"));
    }
}
