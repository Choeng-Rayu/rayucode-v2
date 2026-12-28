//! Gets the connection to the gateway ready before the first message of a chat.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use rayucode_core::product::Product;

/// Several chats and agents can start at once. They share one connection.
const AGAIN_AFTER: Duration = Duration::from_secs(20);
const TIMEOUT: Duration = Duration::from_secs(10);

static LAST: Mutex<Option<Instant>> = Mutex::new(None);

/// Returns at once. Nothing depends on the result: a message connects by itself if needed.
pub(crate) fn start(product: Product) {
    {
        let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.is_some_and(|at| at.elapsed() < AGAIN_AFTER) {
            return;
        }
        *last = Some(Instant::now());
    }
    tokio::spawn(async move {
        let started = Instant::now();
        // Without a sign-in there is no message to prepare for.
        if rayucode_base::rayu::gateway_credential_result_for(product)
            .await
            .is_err()
        {
            return;
        }
        match connect(&rayucode_base::rayu::gateway_base()).await {
            Ok(()) => rayucode_base::logging::debug(&format!(
                "Rayu gateway connection ready in {}ms",
                started.elapsed().as_millis()
            )),
            Err(error) => rayucode_base::logging::debug(&format!(
                "Rayu gateway connection not prepared: {error:#}"
            )),
        }
    });
}

/// A request without credentials. The answer does not matter, the connection stays open.
async fn connect(base: &str) -> anyhow::Result<()> {
    let url = format!("{base}/health");
    super::ensure_safe_bearer_endpoint(&url)?;
    let response = super::http_client()
        .get(&url)
        .timeout(TIMEOUT)
        .send()
        .await?;
    // HTTP/1.1 gives a connection back only after the whole answer was read.
    response.bytes().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn the_next_request_uses_the_prepared_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            for _ in 0..2 {
                let mut buffer = vec![0; 4096];
                let read = socket.read(&mut buffer).await.unwrap();
                seen.push(String::from_utf8_lossy(&buffer[..read]).to_string());
                socket
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\n{}")
                    .await
                    .unwrap();
            }
            seen
        });

        connect(&base).await.unwrap();
        super::super::http_client()
            .get(format!("{base}/second"))
            .send()
            .await
            .unwrap();

        let seen = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("both requests must use one connection")
            .unwrap();
        assert!(seen[0].starts_with("GET /health "));
        assert!(!seen[0].to_ascii_lowercase().contains("authorization"));
        assert!(seen[1].starts_with("GET /second "));
    }
}
