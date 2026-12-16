use super::ModelCatalogRefreshSummary;
use crate::protocol::{NotificationType, ServerEvent};
use tokio::sync::mpsc;

/// Synchronize a newly saved `rayu.env` API key into the daemon process when
/// relevant to Rayu auth. Returns `true` when `rayu.env` changed on disk.
pub(super) fn sync_rayu_env_if_relevant(product_scoped: bool) -> bool {
    if product_scoped || !crate::rayu::other_providers_enabled() {
        crate::rayu::sync_daemon_env_key_from_saved_file()
    } else {
        false
    }
}

/// Synchronize a newly saved `rayu.env` API key into the daemon process when
/// relevant and return `(suppress_logout_catalog_card, shared_env_changed)`.
pub(super) fn prepare_rayu_auth_sync(
    product_scoped: bool,
    client_product: rayucode_core::product::Product,
) -> (bool, bool) {
    let rayu_relevant = product_scoped || !crate::rayu::other_providers_enabled();
    let shared_env_changed = if rayu_relevant {
        crate::rayu::sync_daemon_env_key_from_saved_file()
    } else {
        false
    };
    let suppress_logout = rayu_relevant && !crate::rayu::has_credentials_for(client_product);
    (suppress_logout, shared_env_changed)
}

pub(super) fn send_catalog_activity(
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
    message: &str,
) {
    if client_event_tx
        .send(ServerEvent::Notification {
            from_session: "rayu".to_string(),
            from_name: Some("Rayu".to_string()),
            notification_type: NotificationType::Message {
                scope: Some("catalog_activity".to_string()),
                channel: None,
                tldr: None,
            },
            message: message.to_string(),
        })
        .is_err()
    {
        crate::logging::debug("Catalog activity notification skipped: client channel closed");
    }
}

pub(super) fn format_auth_catalog_refresh_complete(
    provider_name: Option<&str>,
    provider_model: Option<&str>,
    summary: &ModelCatalogRefreshSummary,
    has_warning: bool,
) -> String {
    let provider_label = provider_name.unwrap_or("provider");
    let title = provider_model
        .map(|model| format!("**Model ready:** `{model}`"))
        .unwrap_or_else(|| "**Model access refreshed**".to_string());
    let changed = summary.models_added > 0
        || summary.models_removed > 0
        || summary.routes_added > 0
        || summary.routes_removed > 0
        || summary.routes_changed > 0;
    let catalog_status = if has_warning {
        if changed {
            format!("{provider_label} catalog changed; some routes missing. Use `/model`.")
        } else {
            format!("{provider_label} catalog unchanged; some routes missing. Use `/model`.")
        }
    } else if changed {
        format!(
            "{provider_label} catalog changed: models +{}/-{}, routes +{}/-{}/~{}. Use `/model`.",
            summary.models_added,
            summary.models_removed,
            summary.routes_added,
            summary.routes_removed,
            summary.routes_changed,
        )
    } else {
        format!(
            "{provider_label} catalog unchanged: {} models, {} routes. Use `/model`.",
            summary.model_count_after, summary.route_count_after,
        )
    };
    format!("{title}\n{catalog_status}")
}
