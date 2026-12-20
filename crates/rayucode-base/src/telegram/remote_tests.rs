use std::io::{BufRead, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use rayucode_core::product::Product;

use super::*;
use crate::rayu::{RayuSession, RayuSessionUser, write_session_for};

fn test_session(account: i64, access: &str, refresh: &str, expires_at: i64) -> RayuSession {
    RayuSession {
        access_token: access.into(),
        refresh_token: refresh.into(),
        expires_at,
        user: RayuSessionUser {
            id: account,
            email: Some(format!("user{account}@example.invalid")),
            display_name: None,
            avatar_url: None,
            role: "user".into(),
        },
    }
}

fn future_ms() -> i64 {
    chrono::Utc::now().timestamp_millis() + 3_600_000
}

fn past_ms() -> i64 {
    chrono::Utc::now().timestamp_millis() - 3_600_000
}

fn mock_http(responses: Vec<(u16, &'static str, String)>) -> (String, mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for (status, reason, body) in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
            let mut reader = std::io::BufReader::new(&stream);
            let mut raw = String::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(val) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = val.trim().parse().unwrap_or(0);
                }
                raw.push_str(&line);
                if line == "\r\n" || line == "\n" {
                    break;
                }
            }
            if content_len > 0 {
                let mut buf = vec![0u8; content_len];
                if reader.read_exact(&mut buf).is_ok() {
                    raw.push_str(&String::from_utf8_lossy(&buf));
                }
            }
            let _ = tx.send(raw);
            let reply = if status == 204 {
                format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\n\r\n")
            } else {
                format!(
                    "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://{addr}"), rx)
}

struct HostedEnv {
    _lock: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    prev_auth: Option<std::ffi::OsString>,
    prev_home: Option<std::ffi::OsString>,
    prev_api: Option<std::ffi::OsString>,
}

impl HostedEnv {
    fn new(api_base: &str) -> Self {
        let lock = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().expect("tempdir");
        let prev_auth = std::env::var_os("RAYU_AUTH_CONFIG_DIR");
        let prev_home = std::env::var_os("RAYU_HOME");
        let prev_api = std::env::var_os("RAYU_API_URL");
        crate::env::set_var("RAYU_AUTH_CONFIG_DIR", dir.path());
        crate::env::set_var("RAYU_HOME", dir.path());
        crate::env::set_var("RAYU_API_URL", api_base);
        Self {
            _lock: lock,
            _dir: dir,
            prev_auth,
            prev_home,
            prev_api,
        }
    }
}

impl Drop for HostedEnv {
    fn drop(&mut self) {
        for (key, prev) in [
            ("RAYU_AUTH_CONFIG_DIR", &self.prev_auth),
            ("RAYU_HOME", &self.prev_home),
            ("RAYU_API_URL", &self.prev_api),
        ] {
            match prev {
                Some(val) => crate::env::set_var(key, val),
                None => crate::env::remove_var(key),
            }
        }
    }
}

#[tokio::test]
async fn hosted_relay_accepts_result_without_ok_flag_and_null_action_results() -> Result<()> {
    let (base, requests) = mock_http(vec![
        (200, "OK", r#"{"result":{"message_id":77}}"#.into()),
        (200, "OK", r#"{"ok":true}"#.into()),
        (200, "OK", r#"{"result":null}"#.into()),
        (
            200,
            "OK",
            r#"{"ok":false,"description":"Forbidden: bot was blocked by the user"}"#.into(),
        ),
    ]);
    let _env = HostedEnv::new(&base);
    write_session_for(
        Product::Cli,
        &test_session(42, "cli-access", "cli-refresh", future_ms()),
    )?;

    let transport = Transport::new(Mode::Hosted {
        account: 42,
        auth_product: Some("cli".into()),
    })?;

    assert_eq!(transport.send(999, "hello", None).await?, 77);
    transport.answer("cb-1").await?;
    transport.typing(999).await?;
    let err = transport.send(999, "blocked", None).await.unwrap_err();
    assert!(
        err.to_string().contains("bot was blocked"),
        "explicit ok:false must still fail: {err}"
    );

    let first = requests.recv().expect("first request");
    assert!(
        first
            .to_ascii_lowercase()
            .contains("x-rayu-client: cli\r\n"),
        "hosted requests must send x-rayu-client header: {first}"
    );
    Ok(())
}

#[tokio::test]
async fn hosted_link_deserializes_numeric_and_snake_case_chat_id() -> Result<()> {
    let (base, _requests) = mock_http(vec![
        (200, "OK", r#"{"linked":true,"chatId":964086904}"#.into()),
        (200, "OK", r#"{"linked":true,"chat_id":"123456789"}"#.into()),
    ]);
    let _env = HostedEnv::new(&base);
    write_session_for(
        Product::Cli,
        &test_session(42, "cli-access", "cli-refresh", future_ms()),
    )?;

    let transport = Transport::new(Mode::Hosted {
        account: 42,
        auth_product: None,
    })?;

    let first = transport.link().await?;
    assert!(first.linked);
    assert_eq!(first.chat_id.as_deref(), Some("964086904"));
    assert_eq!(first.owner_chat_id(), Some(964086904));

    let second = transport.link().await?;
    assert!(second.linked);
    assert_eq!(second.chat_id.as_deref(), Some("123456789"));
    assert_eq!(second.owner_chat_id(), Some(123456789));
    Ok(())
}

#[tokio::test]
async fn hosted_bot_resolves_configured_username() -> Result<()> {
    let (base, _requests) = mock_http(vec![(
        200,
        "OK",
        r#"{"configured":true,"username":"rayu_clawbot"}"#.into(),
    )]);
    let _env = HostedEnv::new(&base);
    write_session_for(
        Product::Cli,
        &test_session(42, "cli-access", "cli-refresh", future_ms()),
    )?;
    let transport = Transport::new(Mode::Hosted {
        account: 42,
        auth_product: None,
    })?;
    let info = transport.hosted_bot().await?;
    assert!(info.configured);
    assert_eq!(info.username.as_deref(), Some("rayu_clawbot"));
    Ok(())
}

#[tokio::test]
async fn hosted_unlink_device_and_snapshot_tolerate_204_empty_body_and_404_unlink() -> Result<()> {
    let (base, _requests) = mock_http(vec![
        (204, "No Content", String::new()),
        (404, "Not Found", r#"{"message":"not linked"}"#.into()),
        (204, "No Content", String::new()),
        (200, "OK", String::new()),
    ]);
    let _env = HostedEnv::new(&base);
    write_session_for(
        Product::Cli,
        &test_session(42, "cli-access", "cli-refresh", future_ms()),
    )?;

    let transport = Transport::new(Mode::Hosted {
        account: 42,
        auth_product: None,
    })?;

    transport.unlink().await?;
    transport.unlink().await?;
    transport
        .device("dev-host", "rayu-device-1234", "3.0.0")
        .await?;
    transport.snapshot("rayu-device-1234", Vec::new()).await?;
    Ok(())
}

#[tokio::test]
async fn hosted_preserves_transient_refresh_error_instead_of_claiming_signed_out() -> Result<()> {
    let (base, _requests) = mock_http(vec![
        (503, "Service Unavailable", r#"{"error":"upstream"}"#.into()),
        (503, "Service Unavailable", r#"{"error":"upstream"}"#.into()),
    ]);
    let _env = HostedEnv::new(&base);
    write_session_for(
        Product::Cli,
        &test_session(42, "expired-access", "valid-refresh", past_ms()),
    )?;

    let transport = Transport::new(Mode::Hosted {
        account: 42,
        auth_product: Some("cli".into()),
    })?;

    let Err(err) = transport.link().await else {
        panic!("expected transient refresh error");
    };
    let err = err.to_string();
    assert!(
        !err.contains("rayu login"),
        "transient refresh failure must not tell the user they are signed out: {err}"
    );
    Ok(())
}

#[tokio::test]
async fn hosted_falls_back_to_another_product_session_on_401_for_same_account() -> Result<()> {
    let (base, requests) = mock_http(vec![
        (401, "Unauthorized", r#"{"message":"revoked"}"#.into()),
        (200, "OK", r#"{"linked":true,"chatId":"555"}"#.into()),
    ]);
    let _env = HostedEnv::new(&base);
    // Desktop (preferred) has a revoked token; CLI has a live token for the same account.
    write_session_for(
        Product::Desktop,
        &test_session(42, "revoked-desktop-token", "desktop-refresh", future_ms()),
    )?;
    write_session_for(
        Product::Cli,
        &test_session(42, "live-cli-token", "cli-refresh", future_ms()),
    )?;

    let transport = Transport::new(Mode::Hosted {
        account: 42,
        auth_product: Some("desktop".into()),
    })?;

    let link = transport.link().await?;
    assert!(link.linked);
    assert_eq!(link.chat_id.as_deref(), Some("555"));

    let first = requests.recv().expect("first request");
    let second = requests.recv().expect("retry request");
    assert!(first.contains("Bearer revoked-desktop-token"));
    assert!(second.contains("Bearer live-cli-token"));
    assert!(
        second
            .to_ascii_lowercase()
            .contains("x-rayu-client: cli\r\n")
    );
    Ok(())
}
