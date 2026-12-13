use super::{Server, ServerRuntime, lifecycle};
use std::sync::Arc;

impl Server {
    /// Start the loopback Claude Code / Claude Desktop bridge listeners.
    ///
    /// A bind failure (another process on the port) is a warning, never a
    /// startup failure: the daemon is still fully usable without the bridge.
    pub(super) async fn spawn_claude_bridge(
        &self,
        runtime: ServerRuntime,
        claude_listeners: Arc<()>,
    ) {
        let config = match &self.claude_bridge_config_override {
            Some(override_config) => override_config.clone(),
            None => crate::config::config().claude_bridge.clone(),
        };
        if !config.enabled {
            return;
        }
        // Unit/startup tests build real servers; they must never grab the fixed
        // 7644/7645 ports. An explicit override (used by the bridge's own tests)
        // opts back in on port 0, which binds an ephemeral port.
        if cfg!(test) && self.claude_bridge_config_override.is_none() {
            return;
        }
        // An isolated daemon (`RAYU_TEMP_SERVER`, used by every e2e/one-shot
        // server) is not the user's long-lived daemon: it must not take the
        // shared bridge ports away from it.
        if self.claude_bridge_config_override.is_none()
            && lifecycle::temporary_server_policy_from_env().is_some()
        {
            return;
        }

        let token = match crate::claude_bridge::load_or_create_token() {
            Ok(token) => token,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Claude bridge disabled: could not create its auth token: {error}"
                ));
                return;
            }
        };

        let listeners = [
            (crate::claude_bridge::Mode::Code, config.port),
            (crate::claude_bridge::Mode::Desktop, config.desktop_port),
        ];
        for (mode, port) in listeners {
            let listener = match crate::claude_bridge::bind(port) {
                Ok(listener) => listener,
                Err(error) => {
                    crate::logging::warn(&format!(
                        "Claude bridge ({}) not started on port {port}: {error}",
                        mode.as_str()
                    ));
                    continue;
                }
            };
            let bound_port = listener
                .local_addr()
                .map(|addr| addr.port())
                .unwrap_or(port);
            let bridge = match crate::claude_bridge::Bridge::new(
                mode,
                bound_port,
                token.clone(),
                config.desktop_routes.clone(),
            ) {
                Ok(bridge) => bridge,
                Err(error) => {
                    crate::logging::warn(&format!(
                        "Claude bridge ({}) not started: {error}",
                        mode.as_str()
                    ));
                    continue;
                }
            };
            crate::logging::info(&format!(
                "Claude bridge ({}) listening on 127.0.0.1:{bound_port}",
                mode.as_str()
            ));
            let keepalive = Arc::clone(&claude_listeners);
            let spawned = runtime
                .spawn_background_task(async move {
                    let _keepalive = keepalive;
                    if let Err(error) = crate::claude_bridge::serve(bridge, listener).await {
                        crate::logging::error(&format!("Claude bridge error: {error}"));
                    }
                })
                .await;
            if !spawned {
                crate::logging::warn("Claude bridge listener task could not be spawned");
            }
        }
    }
}
