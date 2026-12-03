//! End-to-end tests for the operator dashboard password (M-13): argon2id
//! storage, the signed login cookie, no query-string channel, the legacy
//! SHA-256 upgrade, and the failed-attempt throttle.
//!
//! Requests come from non-loopback peers so `require_auth` applies. Each test
//! uses its own peer IP because the throttle is process-wide.

use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::connect_info::ConnectInfo,
    http::{header, Request, StatusCode},
    Router,
};
use tempfile::TempDir;
use tower::ServiceExt;
use xvision_dashboard::{auth::session::hash_token, server::build_router, AppState};

struct Reply {
    status: StatusCode,
    cookies: Vec<String>,
}

async fn boot() -> (Router, AppState, TempDir) {
    let tmp = TempDir::new().unwrap();
    let state = AppState::new(tmp.path().to_path_buf())
        .await
        .expect("init dashboard state");
    state
        .run_dashboard_migrations()
        .await
        .expect("dashboard migrations");
    (build_router(state.clone()), state, tmp)
}

async fn send(
    app: &Router,
    peer: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    json: Option<serde_json::Value>,
) -> Reply {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = match json {
        Some(v) => {
            request = request.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut request = request.body(body).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 49152)));
    let response = app.clone().oneshot(request).await.unwrap();
    Reply {
        status: response.status(),
        cookies: response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect(),
    }
}

async fn stored_hash(state: &AppState) -> String {
    sqlx::query_scalar::<_, Option<String>>("SELECT password_hash FROM dashboard_auth WHERE id = 1")
        .fetch_one(&state.pool)
        .await
        .unwrap()
        .expect("password set")
}

async fn login(app: &Router, peer: &str, password: &str) -> Reply {
    send(
        app,
        peer,
        "POST",
        "/api/auth/login",
        &[],
        Some(serde_json::json!({ "password": password })),
    )
    .await
}

/// `name=value` from a `Set-Cookie` header, if it sets `name`.
fn cookie_pair(cookies: &[String], name: &str) -> Option<String> {
    cookies
        .iter()
        .find(|c| c.starts_with(&format!("{name}=")))
        .map(|c| c.split(';').next().unwrap().to_string())
}

#[tokio::test]
async fn password_is_argon2id_and_only_header_or_login_cookie_authenticate() {
    let (app, state, _tmp) = boot().await;
    let peer = "203.0.113.10";

    let set = send(
        &app,
        peer,
        "PUT",
        "/api/settings/dashboard-auth",
        &[],
        Some(serde_json::json!({ "password": "pw-one" })),
    )
    .await;
    assert_eq!(set.status, StatusCode::OK);
    assert!(stored_hash(&state).await.starts_with("$argon2id$"));

    assert_eq!(
        send(&app, peer, "GET", "/api/health", &[], None).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, peer, "GET", "/api/health?token=pw-one", &[], None)
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "the password must not be accepted in the query string"
    );
    assert_eq!(
        send(
            &app,
            peer,
            "GET",
            "/api/health",
            &[("cookie", "xvn_dashboard_password=pw-one")],
            None
        )
        .await
        .status,
        StatusCode::UNAUTHORIZED,
        "the old plaintext password cookie is no longer accepted"
    );
    assert_eq!(
        send(
            &app,
            peer,
            "GET",
            "/api/health",
            &[("authorization", "Bearer pw-one")],
            None
        )
        .await
        .status,
        StatusCode::OK
    );

    assert_eq!(login(&app, peer, "wrong").await.status, StatusCode::UNAUTHORIZED);
    let ok = login(&app, peer, "pw-one").await;
    assert_eq!(ok.status, StatusCode::OK);
    let cookie = cookie_pair(&ok.cookies, "xvn_dashboard_login").expect("login cookie");
    assert!(
        !cookie.contains("pw-one"),
        "the cookie must not carry the password"
    );
    assert!(
        ok.cookies
            .iter()
            .any(|c| c.starts_with("xvn_dashboard_password=;") && c.contains("Max-Age=0")),
        "login clears the legacy password cookie"
    );
    assert_eq!(
        send(
            &app,
            peer,
            "GET",
            "/api/health",
            &[("cookie", cookie.as_str())],
            None
        )
        .await
        .status,
        StatusCode::OK
    );

    // Changing the password invalidates existing login cookies.
    let change = send(
        &app,
        peer,
        "PUT",
        "/api/settings/dashboard-auth",
        &[("cookie", cookie.as_str())],
        Some(serde_json::json!({ "password": "pw-two", "current_password": "pw-one" })),
    )
    .await;
    assert_eq!(change.status, StatusCode::OK);
    assert_eq!(
        send(
            &app,
            peer,
            "GET",
            "/api/health",
            &[("cookie", cookie.as_str())],
            None
        )
        .await
        .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn legacy_sha256_hash_is_accepted_once_and_upgraded() {
    let (app, state, _tmp) = boot().await;
    let peer = "203.0.113.20";
    sqlx::query("UPDATE dashboard_auth SET password_hash = ?1 WHERE id = 1")
        .bind(hash_token("legacy-pw"))
        .execute(&state.pool)
        .await
        .unwrap();

    assert_eq!(login(&app, peer, "legacy-pw").await.status, StatusCode::OK);
    assert!(
        stored_hash(&state).await.starts_with("$argon2id$"),
        "hash upgraded on login"
    );
    assert_eq!(login(&app, peer, "legacy-pw").await.status, StatusCode::OK);
    assert_eq!(login(&app, peer, "other").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn repeated_failures_are_throttled_per_ip() {
    let (app, state, _tmp) = boot().await;
    sqlx::query("UPDATE dashboard_auth SET password_hash = ?1 WHERE id = 1")
        .bind(hash_token("right"))
        .execute(&state.pool)
        .await
        .unwrap();

    let peer = "203.0.113.30";
    for _ in 0..5 {
        assert_eq!(login(&app, peer, "wrong").await.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        login(&app, peer, "right").await.status,
        StatusCode::TOO_MANY_REQUESTS,
        "locked out even with the right password"
    );
    assert_eq!(
        send(
            &app,
            peer,
            "GET",
            "/api/health",
            &[("authorization", "Bearer right")],
            None
        )
        .await
        .status,
        StatusCode::TOO_MANY_REQUESTS,
        "header auth shares the throttle"
    );
    assert_eq!(login(&app, "203.0.113.31", "right").await.status, StatusCode::OK);
}
