//! `POST /api/auth/login` — verify the dashboard password and set a cookie.
//!
//! This endpoint is NOT behind `require_auth_middleware` (it's the login
//! path itself). When no dashboard password is set, it returns 200 with
//! `password_set: false` — the frontend can skip auth entirely.

use std::net::SocketAddr;

use axum::{
    extract::{ConnectInfo, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::state::AppState;

use super::password::{self, THROTTLE};

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct LoginResponse {
    pub ok: bool,
    /// True when a dashboard password is configured (i.e. auth is active).
    /// False means the dashboard is open — no login needed.
    pub password_set: bool,
    /// Human-readable message for the frontend.
    pub message: String,
}

fn reply(status: StatusCode, ok: bool, password_set: bool, message: &str) -> Response {
    (
        status,
        Json(LoginResponse {
            ok,
            password_set,
            message: message.into(),
        }),
    )
        .into_response()
}

/// `POST /api/auth/login`
///
/// On success sets the signed `xvn_dashboard_login` cookie (never the
/// password). Five failed attempts from one IP lock that IP out for five
/// minutes (HTTP 429).
pub async fn login(
    State(state): State<AppState>,
    peer_opt: Option<ConnectInfo<SocketAddr>>,
    Json(body): Json<LoginRequest>,
) -> Response {
    let stored_hash: Option<String> = match sqlx::query_scalar::<_, Option<String>>(
        "SELECT password_hash FROM dashboard_auth WHERE id = 1",
    )
    .fetch_one(&state.pool)
    .await
    {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %e, "failed to read dashboard_auth for login");
            return reply(StatusCode::INTERNAL_SERVER_ERROR, false, false, "internal error");
        }
    };

    let Some(expected_hash) = stored_hash else {
        // No password set — dashboard is open. Return success so the
        // frontend doesn't bother showing a login screen.
        return reply(StatusCode::OK, true, false, "dashboard is open (no password set)");
    };

    let ip = peer_opt.map(|ci| ci.0.ip());
    if THROTTLE.blocked(ip) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            false,
            true,
            "too many failed attempts; try again in a few minutes",
        );
    }

    let Some(current_hash) = password::verify_and_upgrade(&state.pool, &body.password, &expected_hash).await
    else {
        THROTTLE.record_failure(ip);
        return reply(StatusCode::UNAUTHORIZED, false, true, "incorrect password");
    };
    THROTTLE.record_success(ip);

    let mut response = reply(StatusCode::OK, true, true, "authenticated");
    for cookie in password::login_set_cookies(&current_hash) {
        if let Ok(value) = cookie.parse() {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}
