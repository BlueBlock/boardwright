//! Per-request CSP nonce generation and HTTP security header middleware (Spec #2 Section 8.3).

use std::sync::atomic::Ordering;

use axum::extract::State;
use axum::http::{HeaderValue, Request, header};
use axum::middleware::Next;
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;

use crate::state::AppState;

/// Per-request cryptographic nonce embedded in `Content-Security-Policy` and `<script nonce="...">`.
#[derive(Debug, Clone)]
pub struct CspNonce(pub String);

impl CspNonce {
    #[must_use]
    pub fn generate() -> Self {
        let mut buf = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut buf);
        Self(URL_SAFE_NO_PAD.encode(buf))
    }
}

pub async fn security_headers_middleware(
    State(state): State<AppState>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let nonce = CspNonce::generate();
    req.extensions_mut().insert(nonce.clone());

    let mut res = next.run(req).await;
    let headers = res.headers_mut();

    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));

    let is_private = !state.allow_guest_access.load(Ordering::Relaxed);
    // Use `same-origin` (not `no-referrer`) in private mode: browsers still strip Referer
    // on every cross-origin link, while sending a valid `Origin` header on same-origin POST forms
    // instead of `Origin: null`.
    let referrer_val = if is_private {
        HeaderValue::from_static("same-origin")
    } else {
        HeaderValue::from_static("strict-origin-when-cross-origin")
    };
    headers.insert(header::REFERRER_POLICY, referrer_val);

    if state.urls.is_https() {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }

    // Do not overwrite an explicit handler CSP (e.g. `default-src 'none'; sandbox` on downloads).
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        let mut script_src = format!("'self' 'nonce-{}'", nonce.0);
        let mut style_src = "'self' 'unsafe-inline'".to_string();
        let mut font_src = "'self'".to_string();
        let mut img_src = "'self' data: https:".to_string();

        if let Some(static_cdn) = &state.urls.static_cdn_origin {
            script_src.push(' ');
            script_src.push_str(static_cdn);
            style_src.push(' ');
            style_src.push_str(static_cdn);
            font_src.push(' ');
            font_src.push_str(static_cdn);
            img_src.push(' ');
            img_src.push_str(static_cdn);
        }
        if let Some(media_cdn) = &state.urls.media_cdn_origin {
            img_src.push(' ');
            img_src.push_str(media_cdn);
        }

        let csp = format!(
            "default-src 'self'; script-src {script_src}; style-src {style_src}; font-src {font_src}; img-src {img_src}; frame-src 'self' https://www.youtube-nocookie.com https://player.vimeo.com; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
        );
        if let Ok(hv) = HeaderValue::from_str(&csp) {
            headers.insert(header::CONTENT_SECURITY_POLICY, hv);
        }
    }

    if is_private && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    }

    res
}
