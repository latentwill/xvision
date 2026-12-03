//! Per-route auth middleware for mutating dashboard routes.
//!
//! ## Purpose
//!
//! `require_auth` is an axum `from_fn`-compatible middleware that:
//!
//! 1. Reads the operator-chosen dashboard password hash from the
//!    `dashboard_auth` table.
//! 2. If no password is set (hash is NULL), all requests pass through.
//! 3. If a password IS set, the request must present either the signed
//!    `xvn_dashboard_login` cookie that `POST /api/auth/login` sets, or the
//!    password itself via `Authorization: Bearer <password>` or the
//!    `x-xvision-token` header (for API clients). The password is never
//!    accepted in the query string, where it would leak into logs.
//! 4. On failure returns `{"error": "unauthenticated"}` with HTTP 401, or
//!    HTTP 429 after too many failed password attempts from one IP.
//!
//! ## Loopback exemption
//!
//! Requests from a loopback IP (127.0.0.1, ::1) are allowed through
//! without a password. This preserves frictionless local dev. A loopback
//! request that carries a proxy forwarding header (`X-Forwarded-For`,
//! `Forwarded`, `X-Real-IP`) is NOT exempt: it came through a reverse proxy
//! on this host, so the real client may be anywhere.
//!
//! ## Usage in `server.rs`
//!
//! Attach `require_auth` as a `.route_layer` on mutating route groups:
//!
//! ```rust,ignore
//! .route("/api/agents", get(agents::list).post(agents::create))
//! .route_layer(axum::middleware::from_fn_with_state(
//!     pool.clone(),
//!     require_auth_middleware,
//! ))
//! ```
//!
//! Read-only GET routes should NOT have this layer; they remain open.

use std::net::SocketAddr;

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sqlx::SqlitePool;

use super::gate::AUTH_TOKEN_HEADER;
use super::host_guard::is_trusted_loopback;
use super::password::{self, LOGIN_COOKIE_NAME, THROTTLE};

/// Read the stored password hash. `None` means no password is set.
pub async fn get_password_hash(pool: &SqlitePool) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>("SELECT password_hash FROM dashboard_auth WHERE id = 1")
        .fetch_one(pool)
        .await
        .ok()
        .flatten()
}

// ---------------------------------------------------------------------------
// Middleware
// ---------------------------------------------------------------------------

/// Axum middleware that enforces dashboard password auth on mutating routes.
///
/// Attach via `.route_layer(axum::middleware::from_fn_with_state(pool, require_auth_middleware))`.
pub async fn require_auth_middleware(
    State(pool): State<SqlitePool>,
    peer_opt: Option<ConnectInfo<SocketAddr>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    let method = request.method().to_string();

    // Exempt direct loopback requests (not ones relayed by a local proxy).
    if let Some(ConnectInfo(peer)) = &peer_opt {
        if is_trusted_loopback(peer.ip(), request.headers()) {
            return next.run(request).await;
        }
    }

    // Read the stored password hash. If none is set, dashboard is open.
    let stored_hash = match get_password_hash(&pool).await {
        Some(h) => h,
        // No password set → dashboard is open, allow all.
        None => return next.run(request).await,
    };

    let headers = request.headers();

    // Browser path: the signed login cookie. Cheap, no password hashing.
    if extract_cookie_token(headers, LOGIN_COOKIE_NAME)
        .is_some_and(|cookie| password::login_cookie_valid(&cookie, &stored_hash))
    {
        return next.run(request).await;
    }

    // API path: the password in a header. Try every header that is present,
    // because `x-xvision-token` may carry the outer gate's token instead.
    let candidates: Vec<String> = [
        extract_bearer_token(headers),
        extract_header_token(headers, AUTH_TOKEN_HEADER),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !candidates.is_empty() {
        let ip = peer_opt.as_ref().map(|ci| ci.0.ip());
        if THROTTLE.blocked(ip) {
            return too_many_attempts();
        }
        for candidate in &candidates {
            if password::verify_and_upgrade(&pool, candidate, &stored_hash)
                .await
                .is_some()
            {
                THROTTLE.record_success(ip);
                return next.run(request).await;
            }
        }
        THROTTLE.record_failure(ip);
    }

    tracing::warn!(
        path = %path,
        method = %method,
        peer = ?peer_opt.map(|ci| ci.0.to_string()),
        "require_auth: rejected (password mismatch or missing)"
    );
    unauthenticated()
}

// ---------------------------------------------------------------------------
// Token extraction (shared with gate.rs patterns)
// ---------------------------------------------------------------------------

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ").map(|t| t.to_string())
}

fn extract_header_token(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(|s| s.to_string())
}

fn extract_cookie_token(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie_header.split(';') {
        let kv = part.trim();
        if let Some(value) = kv.strip_prefix(&format!("{name}=")) {
            return Some(value.to_string());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn too_many_attempts() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        axum::Json(serde_json::json!({"error": "too_many_attempts"})),
    )
        .into_response()
}

fn unauthenticated() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({"error": "unauthenticated"})),
    )
        .into_response()
}
