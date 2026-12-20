#![allow(clippy::await_holding_lock)]

use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct EnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    prev_home: Option<std::ffi::OsString>,
    prev_auth: Option<std::ffi::OsString>,
    prev_api: Option<std::ffi::OsString>,
    prev_product: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn new(api_url: &str) -> Self {
        let lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let prev_home = std::env::var_os("RAYU_HOME");
        let prev_auth = std::env::var_os("RAYU_AUTH_CONFIG_DIR");
        let prev_api = std::env::var_os("RAYU_API_URL");
        let prev_product = std::env::var_os("RAYU_PRODUCT");
        crate::env::set_var("RAYU_HOME", dir.path());
        crate::env::set_var("RAYU_AUTH_CONFIG_DIR", dir.path());
        crate::env::set_var("RAYU_API_URL", api_url);
        crate::env::remove_var("RAYU_PRODUCT");
        Self {
            _lock: lock,
            _dir: dir,
            prev_home,
            prev_auth,
            prev_api,
            prev_product,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, val) in [
            ("RAYU_HOME", &self.prev_home),
            ("RAYU_AUTH_CONFIG_DIR", &self.prev_auth),
            ("RAYU_API_URL", &self.prev_api),
            ("RAYU_PRODUCT", &self.prev_product),
        ] {
            match val {
                Some(v) => crate::env::set_var(key, v),
                None => crate::env::remove_var(key),
            }
        }
    }
}

fn write_rayu_session(product: Product, account: i64, token: &str) {
    let session = crate::rayu::RayuSession {
        access_token: token.to_owned(),
        refresh_token: format!("refresh-{token}"),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        user: crate::rayu::RayuSessionUser {
            id: account,
            email: Some(format!("user{account}@example.invalid")),
            display_name: None,
            avatar_url: None,
            role: "user".into(),
        },
    };
    crate::rayu::write_session_for(product, &session).unwrap();
}

async fn spawn_mock_backend(
    handler: impl Fn(String, String) -> (u16, String) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let recorded = Arc::clone(&recorded);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first_line = raw.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("").to_owned();
                recorded
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone()));
                let (status, body) = handler(method, path);
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), requests)
}

#[tokio::test]
async fn reconcile_upgrades_pending_hosted_link_preserving_generation_and_selected() {
    let (api_url, _) = spawn_mock_backend(|method, path| match (method.as_str(), path.as_str()) {
        ("GET", "/telegram/link") => (
            200,
            r#"{"linked":true,"chatId":778899,"botUsername":"rayu_clawbot"}"#.into(),
        ),
        _ => (404, r#"{"message":"not found"}"#.into()),
    })
    .await;
    let _env = EnvGuard::new(&api_url);
    write_rayu_session(Product::Cli, 42, "tok-42");

    let mut pending = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 42,
            auth_product: Some("cli".into()),
        },
    );
    pending.selected = Some("ses_keep_me".into());
    pending.pending_until = Some(1); // even expired pending upgrades cleanly
    pending.pairing_url = Some("https://t.me/rayu_clawbot?start=old".into());
    pending.pairing_code = Some("old".into());
    let generation = pending.generation;
    assert!(replace(None, Some(&pending)).unwrap());

    let outcome = reconcile_hosted_link(Some(Product::Cli)).await.unwrap();
    assert!(outcome.changed);
    assert!(outcome.error.is_none());
    let updated = outcome.link.expect("reconciled link");
    assert_eq!(updated.generation, generation);
    assert_eq!(updated.owner, Some(778899));
    assert_eq!(updated.selected.as_deref(), Some("ses_keep_me"));
    assert!(updated.pending_until.is_none());
    assert!(updated.pairing_url.is_none());
    assert!(updated.pairing_code.is_none());

    let persisted = load().unwrap().expect("persisted link");
    assert_eq!(persisted.generation, generation);
    assert_eq!(persisted.owner, Some(778899));
    // Subsequent complete_pending_owner call is a no-op (prevents duplicate welcomes).
    assert!(
        super::super::complete_pending_owner(generation, 778899, None)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn reconcile_adopts_existing_backend_link_when_local_missing_with_hosted_bot_fallback() {
    let (api_url, requests) =
        spawn_mock_backend(|method, path| match (method.as_str(), path.as_str()) {
            ("GET", "/telegram/link") => (200, r#"{"linked":true,"chat_id":"554433"}"#.into()),
            ("GET", "/telegram/bot") => (
                200,
                r#"{"configured":true,"username":"@rayu_hosted_bot"}"#.into(),
            ),
            _ => (404, r#"{"message":"not found"}"#.into()),
        })
        .await;
    let _env = EnvGuard::new(&api_url);
    write_rayu_session(Product::Cli, 9, "tok-9");

    let outcome = reconcile_hosted_link(Some(Product::Cli)).await.unwrap();
    assert!(outcome.changed);
    assert!(outcome.error.is_none());
    let adopted = outcome.link.expect("adopted link");
    assert_eq!(adopted.owner, Some(554433));
    assert_eq!(adopted.username, "rayu_hosted_bot");
    assert!(adopted.pending_until.is_none());

    let hits = requests.lock().unwrap().clone();
    assert!(hits.contains(&("GET".into(), "/telegram/link".into())));
    assert!(hits.contains(&("GET".into(), "/telegram/bot".into())));
}

#[tokio::test]
async fn reconcile_clears_stale_local_linked_file_when_backend_reports_unlinked() {
    let (api_url, _) = spawn_mock_backend(|method, path| match (method.as_str(), path.as_str()) {
        ("GET", "/telegram/link") => (200, r#"{"linked":false,"chatId":null}"#.into()),
        _ => (404, r#"{"message":"not found"}"#.into()),
    })
    .await;
    let _env = EnvGuard::new(&api_url);
    write_rayu_session(Product::Cli, 42, "tok-42");

    let mut stale = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 42,
            auth_product: Some("cli".into()),
        },
    );
    stale.owner = Some(999);
    stale.clear_pending_pairing();
    assert!(replace(None, Some(&stale)).unwrap());

    let outcome = reconcile_hosted_link(Some(Product::Cli)).await.unwrap();
    assert!(outcome.changed);
    assert!(outcome.link.is_none());
    assert!(outcome.error.is_none());
    assert!(load().unwrap().is_none());
}

#[tokio::test]
async fn reconcile_preserves_local_link_and_surfaces_error_when_linked_missing_chat_id() {
    let (api_url, _) = spawn_mock_backend(|method, path| match (method.as_str(), path.as_str()) {
        ("GET", "/telegram/link") => (200, r#"{"linked":true,"chatId":null}"#.into()),
        _ => (404, r#"{"message":"not found"}"#.into()),
    })
    .await;
    let _env = EnvGuard::new(&api_url);
    write_rayu_session(Product::Cli, 42, "tok-42");

    let mut local = Link::new(
        "rayu_clawbot".into(),
        Mode::Hosted {
            account: 42,
            auth_product: Some("cli".into()),
        },
    );
    local.owner = Some(12345);
    local.clear_pending_pairing();
    assert!(replace(None, Some(&local)).unwrap());

    let outcome = reconcile_hosted_link(Some(Product::Cli)).await.unwrap();
    assert!(!outcome.changed);
    assert!(
        outcome
            .error
            .as_deref()
            .is_some_and(|e| e.contains("valid chat ID")),
        "expected explicit chat ID error, got: {:?}",
        outcome.error
    );
    assert_eq!(load().unwrap().and_then(|l| l.owner), Some(12345));
}

#[tokio::test]
async fn hosted_pairing_adopts_existing_backend_link_when_not_replacing() {
    let (api_url, requests) =
        spawn_mock_backend(|method, path| match (method.as_str(), path.as_str()) {
            ("GET", "/telegram/link") => (200, r#"{"linked":true,"chatId":888001}"#.into()),
            ("GET", "/telegram/bot") => (
                200,
                r#"{"configured":true,"username":"rayu_clawbot"}"#.into(),
            ),
            _ => (500, r#"{"message":"unexpected"}"#.into()),
        })
        .await;
    let _env = EnvGuard::new(&api_url);
    write_rayu_session(Product::Cli, 15, "tok-15");

    let outcome = hosted_pairing_outcome_for(Some(Product::Cli), false)
        .await
        .unwrap();
    match outcome {
        HostedPairingOutcome::AlreadyLinked(link) => {
            assert_eq!(link.owner, Some(888001));
            assert_eq!(link.username, "rayu_clawbot");
        }
        HostedPairingOutcome::Pending { .. } => panic!("expected AlreadyLinked"),
    }
    assert_eq!(load().unwrap().and_then(|l| l.owner), Some(888001));
    let hits = requests.lock().unwrap().clone();
    assert!(!hits.iter().any(|(_, p)| p == "/telegram/pair"));
}

#[tokio::test]
async fn hosted_pairing_replaces_when_requested_and_parses_expires_at_and_deep_link() {
    let (api_url, requests) =
        spawn_mock_backend(|method, path| match (method.as_str(), path.as_str()) {
            ("GET", "/telegram/link") => (200, r#"{"linked":true,"chatId":888001}"#.into()),
            ("DELETE", "/telegram/link") => (204, String::new()),
            ("POST", "/telegram/pair") => (
                200,
                r#"{"code":"fresh_code_99","deepLink":"https://t.me/rayu_clawbot?start=fresh_code_99","expiresAt":"2030-01-01T00:10:00Z"}"#.into(),
            ),
            ("GET", "/telegram/bot") => (
                200,
                r#"{"configured":true,"username":"rayu_clawbot"}"#.into(),
            ),
            _ => (404, r#"{"message":"not found"}"#.into()),
        })
        .await;
    let _env = EnvGuard::new(&api_url);
    write_rayu_session(Product::Cli, 15, "tok-15");

    let outcome = hosted_pairing_outcome_for(Some(Product::Cli), true)
        .await
        .unwrap();
    match outcome {
        HostedPairingOutcome::Pending { link, url, code } => {
            assert_eq!(code, "fresh_code_99");
            assert_eq!(url, "https://t.me/rayu_clawbot?start=fresh_code_99");
            assert_eq!(link.username, "rayu_clawbot");
            assert_eq!(link.pending_until, Some(1893456600));
            assert_eq!(link.owner, None);
        }
        HostedPairingOutcome::AlreadyLinked(_) => panic!("expected Pending after replace"),
    }
    let hits = requests.lock().unwrap().clone();
    assert!(hits.contains(&("DELETE".into(), "/telegram/link".into())));
    assert!(hits.contains(&("POST".into(), "/telegram/pair".into())));
}

#[test]
fn is_setup_active_reflects_setup_lock_lifetime() {
    let _env = EnvGuard::new("http://127.0.0.1:9");
    assert!(!super::super::is_setup_active());
    let guard = super::super::claim_setup().unwrap();
    assert!(super::super::is_setup_active());
    drop(guard);
    assert!(!super::super::is_setup_active());
}
