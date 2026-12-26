//! Requests an editor makes while no turn is running.
//!
//! A newer engine can take over in that time, which closes every connection.
//! The other windows connect again on their own. An editor talks to this
//! process only, so this process does it, as soon as the editor has something
//! to say.
use super::*;

/// An engine that announces its replacement is gone after this time. If the
/// replacement failed, it accepts requests again.
const UPGRADE_TIME: std::time::Duration = std::time::Duration::from_secs(1);

impl AcpRuntime {
    /// A request that cannot be sent never reached the engine. It is safe to
    /// send it over a new connection.
    pub(super) async fn send_idle(&self, session: &DaemonSession, request: &Request) -> Result<()> {
        let Err(ended) = session.send(request).await else {
            return Ok(());
        };
        crate::logging::info(&format!(
            "ACP session {} connects again: {ended:#}",
            session.session_id
        ));
        self.reopen(session).await?;
        session.send(request).await
    }

    /// The engine answered that it is being replaced at this moment.
    pub(super) async fn send_after_upgrade(
        &self,
        session: &DaemonSession,
        request: &Request,
    ) -> Result<()> {
        tokio::time::sleep(UPGRADE_TIME).await;
        self.send_idle(session, request).await
    }

    /// Continue the same chat over a new connection.
    async fn reopen(&self, session: &DaemonSession) -> Result<()> {
        let cwd = match &session.working_dir {
            Some(dir) => dir.clone(),
            None => std::env::current_dir()?,
        };
        let opened = self
            .attach_existing_session(session.session_id.clone(), cwd, false)
            .await?;
        *session.reader.lock().await = opened.reader.into_inner();
        *session.writer.lock().await = opened.writer.into_inner();

        // The editor's MCP servers still run in this process. The new engine has
        // to learn that they answer here.
        let bridge = session.mcp_bridge.lock().await.clone();
        if let Some(bridge) = bridge
            && let Err(err) = session.register_mcp_tools(&bridge).await
        {
            crate::logging::warn(&format!(
                "Failed to register ACP session MCP tools again: {err:#}"
            ));
        }
        Ok(())
    }

    pub(super) async fn apply_permission_mode_idle(
        &self,
        session: &DaemonSession,
        mode: PermissionMode,
    ) -> Result<()> {
        let id = session.next_id();
        self.send_idle(session, &Request::SetPermissionMode { id, mode })
            .await?;
        wait_for_ack_or_error(session, id).await
    }

    pub(super) async fn request_split(&self, session: &DaemonSession) -> Result<String> {
        let id = session.next_id();
        let request = Request::Split {
            id,
            up_to_message_index: None,
            up_to_message_id: None,
        };
        self.send_idle(session, &request).await?;
        loop {
            match session.read_event().await? {
                ServerEvent::Ack { .. } => {}
                ServerEvent::SplitResponse {
                    id: event_id,
                    new_session_id,
                    ..
                } if event_id == id => return Ok(new_session_id),
                ServerEvent::Error {
                    id: event_id,
                    message,
                    ..
                } if event_id == id => anyhow::bail!(message),
                _ => {}
            }
        }
    }

    pub(super) async fn request_model_catalog(
        &self,
        session: &DaemonSession,
    ) -> Result<ServerEvent> {
        let id = session.next_id();
        let request = Request::GetModelCatalog {
            id,
            subscribe_usage_updates: false,
        };
        self.send_idle(session, &request).await?;
        loop {
            match session.read_event().await? {
                ServerEvent::Ack { .. } => {}
                event @ ServerEvent::History { id: event_id, .. } if event_id == id => {
                    return Ok(event);
                }
                ServerEvent::Error {
                    id: event_id,
                    message,
                    ..
                } if event_id == id => anyhow::bail!(message),
                _ => {}
            }
        }
    }
}

#[cfg(all(test, unix))]
#[path = "idle_requests_tests.rs"]
mod tests;
