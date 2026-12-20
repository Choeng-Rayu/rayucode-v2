use super::*;

pub(super) async fn run_server_keepalive(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    let mut owner_closed = tokio::task::spawn_blocking(|| {
        let mut stdin = std::io::stdin();
        let mut buffer = [0u8; 256];
        loop {
            match std::io::Read::read(&mut stdin, &mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    });
    let mut client: Option<server::Client> = None;
    let mut first_attempt = true;
    let mut unhealthy_server_hold_skip = false;

    loop {
        let delay = if first_attempt {
            first_attempt = false;
            std::time::Duration::ZERO
        } else if client.is_some() {
            std::time::Duration::from_secs(30)
        } else {
            std::time::Duration::from_secs(1)
        };
        tokio::select! {
            _ = &mut owner_closed => return Ok(()),
            _ = tokio::time::sleep(delay) => {
                if client.is_some() {
                    if keepalive_server_answers_ping().await {
                        continue;
                    }
                    // Release the hold before anything else. A server that has
                    // a listener but no longer answers must not be pinned: the
                    // held connection is what kept such zombies alive for days
                    // (issue #1887). Without it the server's idle exit can run.
                    client = None;
                    unhealthy_server_hold_skip = true;
                }
                if !server::has_live_listener(&server::socket_path()).await {
                    unhealthy_server_hold_skip = false;
                    if spawn_server(provider_choice, model, provider_profile).await.is_err() {
                        continue;
                    }
                } else if unhealthy_server_hold_skip {
                    // Give the unresponsive server one full interval with no
                    // hold so it can idle-exit before we probe it again.
                    unhealthy_server_hold_skip = false;
                    continue;
                }
                if keepalive_server_answers_ping().await
                    && let Ok(connected) = server::Client::connect().await
                {
                    client = Some(connected);
                }
            }
        }
    }
}
