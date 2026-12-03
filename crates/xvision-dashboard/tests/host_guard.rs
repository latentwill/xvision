//! End-to-end tests for the `Host` allowlist + same-origin guard (M-11),
//! wired the way `serve` wires it: host guard outermost, then the auth gate.

use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::connect_info::ConnectInfo,
    http::{Request, StatusCode},
    Router,
};
use tempfile::TempDir;
use tower::ServiceExt;
use xvision_dashboard::{
    auth::{AuthState, HostGuard},
    server::{build_router, wrap_with_auth, wrap_with_host_guard},
    AppState,
};

async fn boot() -> (Router, TempDir) {
    let tmp = TempDir::new().unwrap();
    let state = AppState::new(tmp.path().to_path_buf())
        .await
        .expect("init dashboard state");
    state
        .run_dashboard_migrations()
        .await
        .expect("dashboard migrations");
    let bind: SocketAddr = "127.0.0.1:8788".parse().unwrap();
    let app = wrap_with_host_guard(
        wrap_with_auth(build_router(state), AuthState::loopback_only()),
        HostGuard::new(&bind, "xvision.example.com"),
    );
    (app, tmp)
}

async fn send(app: &Router, method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = if method == "POST" {
        request = request.header("content-type", "application/json");
        Body::from(r#"{"password":"x"}"#)
    } else {
        Body::empty()
    };
    let mut request = request.body(body).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new("127.0.0.1".parse().unwrap(), 49152)));
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn rebound_host_is_rejected_before_auth() {
    let (app, _tmp) = boot().await;
    assert_eq!(
        send(&app, "GET", "/api/health", &[("host", "localhost:8788")]).await,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, "GET", "/api/health", &[("host", "xvision.example.com")]).await,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, "GET", "/api/health", &[("host", "evil.example:8788")]).await,
        StatusCode::MISDIRECTED_REQUEST
    );
}

#[tokio::test]
async fn cross_origin_write_is_rejected_and_same_origin_write_passes() {
    let (app, _tmp) = boot().await;
    let same = [
        ("host", "localhost:8788"),
        ("origin", "http://localhost:8788"),
        ("sec-fetch-site", "same-origin"),
    ];
    assert_eq!(send(&app, "POST", "/api/auth/login", &same).await, StatusCode::OK);

    let cross = [
        ("host", "localhost:8788"),
        ("origin", "https://evil.example"),
        ("sec-fetch-site", "cross-site"),
    ];
    assert_eq!(
        send(&app, "POST", "/api/auth/login", &cross).await,
        StatusCode::FORBIDDEN
    );
}
