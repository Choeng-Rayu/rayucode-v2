#![cfg_attr(test, allow(clippy::items_after_test_module))]

use crate::agent::Agent;
use crate::auth::lifecycle::{AuthActivationRequest, AuthActivationResult};
#[cfg(test)]
use crate::protocol::NotificationType;
use crate::protocol::{AuthChanged, ServerEvent};
use crate::provider::{ModelCatalogRefreshSummary, ModelRoute, Provider, RouteSelection};
use rayucode_provider_core::ModelCatalogSnapshot;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::Instant;
use tokio::sync::{Mutex, mpsc};

use super::SessionAgents;
static AUTH_REFRESH_GENERATIONS: OnceLock<StdMutex<HashMap<String, u64>>> = OnceLock::new();
static NEXT_AUTH_REFRESH_GENERATION: AtomicU64 = AtomicU64::new(1);
type RayuAuthNotifyMap = HashMap<(rayucode_core::product::Product, String), (u64, Instant)>;
static RECENT_RAYU_AUTH_NOTIFICATIONS: OnceLock<StdMutex<RayuAuthNotifyMap>> = OnceLock::new();
const RAYU_AUTH_NOTIFY_COALESCE_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// Secret-free fingerprint of `product`'s current Rayu auth state (session token,
/// user id, and configured API key). Used strictly to coalesce duplicate
/// unsolicited `notify_auth_changed("rayu")` storms within a short window when
/// credentials did not actually change.
fn rayu_auth_state_fingerprint(product: rayucode_core::product::Product) -> u64 {
    let mut parts = String::new();
    if let Some(session) = crate::rayu::read_session_for(product) {
        parts.push_str("session:");
        parts.push_str(&session.user.id.to_string());
        parts.push('|');
        parts.push_str(&session.expires_at.to_string());
        parts.push('|');
        parts.push_str(&session.access_token);
        parts.push('|');
        parts.push_str(&session.refresh_token);
    } else {
        parts.push_str("session:none");
    }
    parts.push('|');
    if let Some(key) = crate::rayu::configured_api_key() {
        parts.push_str("key:");
        parts.push_str(&key);
    } else {
        parts.push_str("key:none");
    }
    rayucode_provider_core::stable_hash_str(&parts)
}

/// Returns `true` when an unsolicited product-scoped Rayu `notify_auth_changed`
/// repeats the exact same credential state for `(product, scope_key)` within
/// [`RAYU_AUTH_NOTIFY_COALESCE_WINDOW`], so the daemon can coalesce storm
/// duplicates without delaying genuine logins, logouts, or token rotations.
fn should_coalesce_duplicate_rayu_auth_notify(
    product: rayucode_core::product::Product,
    scope_key: &str,
) -> bool {
    let fingerprint = rayu_auth_state_fingerprint(product);
    let now = Instant::now();
    let mut map = RECENT_RAYU_AUTH_NOTIFICATIONS
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (product, scope_key.to_string());
    if let Some(&(prev_fp, prev_at)) = map.get(&key)
        && prev_fp == fingerprint
        && now.saturating_duration_since(prev_at) < RAYU_AUTH_NOTIFY_COALESCE_WINDOW
    {
        return true;
    }
    if map.len() >= 256 {
        map.retain(|_, (_, at)| {
            now.saturating_duration_since(*at) < RAYU_AUTH_NOTIFY_COALESCE_WINDOW
        });
    }
    map.insert(key, (fingerprint, now));
    false
}

struct AuthRefreshTargets {
    providers: Vec<Arc<dyn Provider>>,
    session_providers: Vec<Arc<dyn Provider>>,
    deferred_agents: Vec<Weak<Mutex<Agent>>>,
}

fn begin_auth_refresh(session_id: &str) -> u64 {
    let generation = NEXT_AUTH_REFRESH_GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut generations = AUTH_REFRESH_GENERATIONS
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    generations.insert(session_id.to_string(), generation);
    generation
}

fn auth_refresh_is_current(session_id: &str, generation: u64) -> bool {
    let generations = AUTH_REFRESH_GENERATIONS
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    generations.get(session_id).copied() == Some(generation)
}

fn finish_auth_refresh(session_id: &str, generation: u64) {
    let mut generations = AUTH_REFRESH_GENERATIONS
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if generations.get(session_id).copied() == Some(generation) {
        generations.remove(session_id);
    }
}

fn available_models_snapshot_into_event(snapshot: ModelCatalogSnapshot) -> ServerEvent {
    ServerEvent::AvailableModelsUpdated {
        provider_name: snapshot.provider_name,
        provider_model: snapshot.provider_model,
        available_models: snapshot.available_models,
        available_model_routes: snapshot.model_routes,
    }
}

async fn available_models_snapshot(agent: &Arc<Mutex<Agent>>) -> ModelCatalogSnapshot {
    let agent_guard = agent.lock().await;
    super::available_models_cache::for_agent(&agent_guard).snapshot()
}

fn available_models_snapshot_from_provider(provider: &Arc<dyn Provider>) -> ModelCatalogSnapshot {
    let mut snapshot = ModelCatalogSnapshot::from_provider(provider.as_ref());
    crate::model_usage::enrich_routes(&mut snapshot.model_routes);
    snapshot
}

pub(super) async fn available_models_updated_event(agent: &Arc<Mutex<Agent>>) -> ServerEvent {
    let agent_guard = agent.lock().await;
    super::available_models_cache::for_agent(&agent_guard)
        .event
        .clone()
}

pub(super) async fn try_available_models_catalog_offloaded(
    agent: &Arc<Mutex<Agent>>,
) -> Option<Arc<super::available_models_cache::Catalog>> {
    match super::available_models_cache::try_for_agent(agent, |_| ()).await {
        Ok(catalog) => catalog.map(|(catalog, ())| catalog),
        Err(error) => {
            crate::logging::warn(&format!("Model catalog build task failed: {error}"));
            None
        }
    }
}

#[path = "provider_control/catalog_activity.rs"]
mod catalog_activity;
use catalog_activity::{format_auth_catalog_refresh_complete, send_catalog_activity};

#[path = "provider_control/deferred_operations.rs"]
mod deferred_operations;
use deferred_operations::{
    apply_auth_route_to_agent, apply_auth_runtime_model_to_agent, auth_refresh_targets,
    log_provider_control_completed, log_provider_control_deferred,
    log_provider_control_lock_acquired, spawn_deferred_agent_mutation,
    spawn_deferred_auth_refreshes, spawn_deferred_provider_operation,
};

fn send_model_changed_result(
    id: u64,
    result: anyhow::Result<(
        String,
        String,
        Option<rayucode_provider_core::ResolvedCredential>,
        Option<String>,
    )>,
    fallback_model: String,
    agent: &Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    match result {
        Ok((updated, provider_name, resolved_credential, reasoning_effort)) => {
            crate::telemetry::record_model_switch();
            crate::logging::event_info(
                "server_model_changed",
                vec![
                    ("id", id.to_string()),
                    ("model", updated.clone()),
                    ("provider", provider_name.clone()),
                ],
            );
            let _ = client_event_tx.send(ServerEvent::ModelChanged {
                id,
                model: updated,
                provider_name: Some(provider_name),
                context_window: Some(agent.provider_context_window() as u64),
                error: None,
                resolved_credential,
                provider_oauth_email: super::provider_oauth_email(agent.provider_handle().as_ref()),
                provider_oauth_account_label: agent.provider_handle().serving_oauth_account_label(),
                reasoning_effort,
            });
        }
        Err(error) => {
            crate::logging::event_error(
                "server_model_change_failed",
                vec![
                    ("id", id.to_string()),
                    ("fallback_model", fallback_model.clone()),
                    ("error", error.to_string()),
                ],
            );
            let _ = client_event_tx.send(ServerEvent::ModelChanged {
                id,
                model: fallback_model,
                provider_name: None,
                context_window: Some(agent.provider_context_window() as u64),
                error: Some(error.to_string()),
                resolved_credential: None,
                provider_oauth_email: None,
                provider_oauth_account_label: None,
                reasoning_effort: None,
            });
        }
    }
}

fn apply_cycle_model(
    id: u64,
    direction: i8,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let models = agent.available_models_for_switching();
    if models.is_empty() {
        let _ = client_event_tx.send(ServerEvent::ModelChanged {
            id,
            model: agent.provider_model(),
            provider_name: None,
            context_window: Some(agent.provider_context_window() as u64),
            error: Some("Model switching is not available for this provider.".to_string()),
            resolved_credential: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            reasoning_effort: None,
        });
        return;
    }

    let current = agent.provider_model();
    let current_index = models.iter().position(|m| *m == current).unwrap_or(0);
    let len = models.len();
    let next_index = if direction >= 0 {
        (current_index + 1) % len
    } else {
        (current_index + len - 1) % len
    };
    let next_model = models[next_index].clone();
    crate::logging::event_info(
        "server_cycle_model_request",
        vec![
            ("id", id.to_string()),
            ("direction", (direction as i64).to_string()),
            ("current_model", current.clone()),
            ("next_model", next_model.clone()),
            ("available_models", len.to_string()),
        ],
    );
    let result = {
        let result = agent.set_model(&next_model);
        if result.is_ok() {
            agent.reset_provider_session();
        }
        result.map(|_| {
            (
                agent.provider_model(),
                agent.provider_name(),
                agent.active_resolved_credential(),
                agent.provider_reasoning_effort(),
            )
        })
    };
    send_model_changed_result(id, result, current, agent, client_event_tx);
}

pub(super) async fn handle_cycle_model(
    id: u64,
    direction: i8,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if let Ok(mut agent_guard) = agent.try_lock() {
        apply_cycle_model(id, direction, &mut agent_guard, client_event_tx);
    } else {
        spawn_deferred_agent_mutation(
            "cycle_model",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            move |agent_guard, client_event_tx| {
                apply_cycle_model(id, direction, agent_guard, client_event_tx);
            },
        );
    }
}

fn premium_mode_label(mode: crate::provider::copilot::PremiumMode) -> &'static str {
    use crate::provider::copilot::PremiumMode;
    match mode {
        PremiumMode::Zero => "zero premium requests",
        PremiumMode::OnePerSession => "one premium per session",
        PremiumMode::Normal => "normal",
    }
}

fn apply_set_premium_mode(
    id: u64,
    mode: u8,
    premium_mode: crate::provider::copilot::PremiumMode,
    agent: &Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    agent.set_premium_mode(premium_mode);
    crate::logging::info(&format!(
        "Server: premium mode set to {} ({})",
        mode,
        premium_mode_label(premium_mode)
    ));
    if let Err(error) = client_event_tx.send(ServerEvent::Ack { id }) {
        crate::logging::debug(&format!(
            "Model change acknowledgement client disconnected: {error}"
        ));
    }
}

pub(super) async fn handle_set_premium_mode(
    id: u64,
    mode: u8,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if !crate::rayu::other_providers_enabled() {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: crate::rayu::other_providers_disabled_message().to_string(),
            retry_after_secs: None,
        });
        return;
    }
    use crate::provider::copilot::PremiumMode;

    let premium_mode = match mode {
        2 => PremiumMode::Zero,
        1 => PremiumMode::OnePerSession,
        _ => PremiumMode::Normal,
    };
    if let Ok(agent_guard) = agent.try_lock() {
        apply_set_premium_mode(id, mode, premium_mode, &agent_guard, client_event_tx);
    } else {
        spawn_deferred_agent_mutation(
            "set_premium_mode",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            move |agent_guard, client_event_tx| {
                apply_set_premium_mode(id, mode, premium_mode, agent_guard, client_event_tx);
            },
        );
    }
}

fn apply_set_model(
    id: u64,
    model: String,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    crate::logging::event_info(
        "server_set_model_request",
        vec![
            ("id", id.to_string()),
            ("requested_model", model.clone()),
            ("current_model", agent.provider_model()),
            ("current_provider", agent.provider_name()),
        ],
    );

    let current = agent.provider_model();
    let result = {
        let result = agent.set_model(&model);
        if result.is_ok() {
            agent.reset_provider_session();
        }
        result.map(|_| {
            (
                agent.provider_model(),
                agent.provider_name(),
                agent.active_resolved_credential(),
                agent.provider_reasoning_effort(),
            )
        })
    };
    send_model_changed_result(id, result, current, agent, client_event_tx);
}

pub(super) fn automatic_failover_source_is_pool_member(agent: &Agent) -> bool {
    if !crate::rayu::other_providers_enabled() {
        return false;
    }
    let provider = agent.provider_handle();
    let name = provider.name().to_ascii_lowercase();
    let name = match name.as_str() {
        "anthropic" | "claude" => "claude",
        "openai" => "openai",
        "copilot" | "gemini" | "cursor" | "antigravity" | "bedrock" | "openrouter" => name.as_str(),
        _ => return false,
    };
    let key = match (name, provider.active_resolved_credential()) {
        ("claude" | "openai", Some(rayucode_provider_core::ResolvedCredential::Oauth)) => {
            // Unpinned sessions run on the global active login, which is
            // exactly the account the router just proposed leaving.
            let Some(label) = provider.oauth_account_label().or_else(|| {
                if name == "openai" {
                    crate::auth::codex::active_account_label()
                } else {
                    crate::auth::claude::active_account_label()
                }
            }) else {
                return false;
            };
            let exists = if name == "openai" {
                crate::auth::codex::list_accounts()
                    .unwrap_or_else(|error| {
                        crate::logging::warn(&format!(
                            "Failed to inspect OpenAI accounts for pool routing: {error}"
                        ));
                        Vec::new()
                    })
                    .iter()
                    .any(|account| account.label == label)
            } else {
                crate::auth::claude::list_accounts()
                    .unwrap_or_else(|error| {
                        crate::logging::warn(&format!(
                            "Failed to inspect Claude accounts for pool routing: {error}"
                        ));
                        Vec::new()
                    })
                    .iter()
                    .any(|account| account.label == label)
            };
            if !exists {
                return false;
            }
            crate::auth::account_pool::account_key(name, Some(&label))
        }
        ("claude", Some(rayucode_provider_core::ResolvedCredential::ApiKey)) => {
            "anthropic-api".to_string()
        }
        ("openai", Some(rayucode_provider_core::ResolvedCredential::ApiKey)) => {
            "openai-api".to_string()
        }
        ("claude" | "openai", _) => return false,
        _ => name.to_string(),
    };
    let api_key = key.ends_with("-api")
        || provider.active_resolved_credential()
            == Some(rayucode_provider_core::ResolvedCredential::ApiKey)
        || crate::provider_catalog::login_providers()
            .iter()
            .any(|login| {
                login.id == key
                    && login.auth_kind == crate::provider_catalog::LoginProviderAuthKind::ApiKey
            });
    let pool = crate::auth::account_pool::AccountPool::load();
    !pool.excluded.contains(&key)
        && pool.is_member(
            &key,
            crate::auth::account_pool::default_member(&key, api_key),
        )
}

fn apply_set_route(
    id: u64,
    selection: crate::provider::RouteSelection,
    automatic_failover: bool,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    crate::logging::event_info(
        "server_set_route_request",
        vec![
            ("id", id.to_string()),
            ("requested_model", selection.model.clone()),
            ("requested_provider", selection.provider_label.clone()),
            ("requested_api_method", selection.api_method.clone()),
            ("current_model", agent.provider_model()),
            ("current_provider", agent.provider_name()),
        ],
    );

    let current = agent.provider_model();
    let result = {
        let ineligible = if !automatic_failover {
            None
        } else if crate::config::Config::load()
            .provider
            .cross_provider_failover
            != crate::config::CrossProviderFailoverMode::Countdown
        {
            Some("countdown auto-switch is disabled")
        } else if !automatic_failover_source_is_pool_member(agent) {
            Some("source account is not in the auto-switch group")
        } else if !crate::provider::MultiProvider::is_failover_route_pool_approved(
            &selection.routed_model_spec(),
        ) {
            Some("target account is not eligible in the auto-switch group")
        } else {
            None
        };
        let result = if let Some(why) = ineligible {
            Err(anyhow::anyhow!("Auto-switch canceled: {why}."))
        } else {
            agent.set_route_selection(&selection)
        };
        if result.is_ok() {
            agent.reset_provider_session();
        }
        result.map(|_| {
            (
                agent.provider_model(),
                agent.provider_name(),
                agent.active_resolved_credential(),
                agent.provider_reasoning_effort(),
            )
        })
    };
    send_model_changed_result(id, result, current, agent, client_event_tx);
}

pub(super) async fn handle_set_model(
    id: u64,
    model: String,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if let Ok(mut agent_guard) = agent.try_lock() {
        apply_set_model(id, model, &mut agent_guard, client_event_tx);
    } else {
        spawn_deferred_agent_mutation(
            "set_model",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            move |agent_guard, client_event_tx| {
                apply_set_model(id, model, agent_guard, client_event_tx);
            },
        );
    }
}

pub(super) async fn handle_set_route(
    id: u64,
    selection: crate::provider::RouteSelection,
    automatic_failover: bool,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if let Ok(mut agent_guard) = agent.try_lock() {
        apply_set_route(
            id,
            selection,
            automatic_failover,
            &mut agent_guard,
            client_event_tx,
        );
    } else {
        spawn_deferred_agent_mutation(
            "set_route",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            move |agent_guard, client_event_tx| {
                apply_set_route(
                    id,
                    selection,
                    automatic_failover,
                    agent_guard,
                    client_event_tx,
                );
            },
        );
    }
}

pub(super) async fn handle_refresh_models(
    id: u64,
    provider: &Arc<dyn Provider>,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let provider_clone = provider.clone();
    // Never pin the Agent strongly across an async network catalog refresh;
    // otherwise disconnecting during a slow refresh blocks session restore.
    let agent_weak = Arc::downgrade(agent);
    let client_event_tx_clone = client_event_tx.clone();
    crate::runtime_activity::spawn(async move {
        send_catalog_activity(
            &client_event_tx_clone,
            &crate::message::format_model_refresh_progress_markdown(
                "Starting provider model catalog refresh",
                Some(5),
            ),
        );

        let refresh_started = Instant::now();
        let refresh_future = provider_clone.refresh_model_catalog();
        tokio::pin!(refresh_future);
        let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(2));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let result = loop {
            tokio::select! {
                result = &mut refresh_future => break result,
                _ = heartbeat.tick() => {
                    if client_event_tx_clone.is_closed() {
                        continue;
                    }
                    let elapsed_secs = refresh_started.elapsed().as_secs();
                    if elapsed_secs > 0 {
                        send_catalog_activity(
                            &client_event_tx_clone,
                            &crate::message::format_model_refresh_progress_markdown(
                                &format!("Waiting on provider APIs ({elapsed_secs}s elapsed)"),
                                None,
                            ),
                        );
                    }
                }
            }
        };
        // Unified refresh can return an error after publishing fresh catalogs
        // for other providers. Send the current snapshot on both paths.
        crate::bus::Bus::global().publish_models_updated();
        if let Some(agent_arc) = agent_weak.upgrade() {
            let same_product = match agent_arc.try_lock() {
                Ok(guard) => {
                    guard.provider_handle().client_product() == provider_clone.client_product()
                }
                Err(_) => true,
            };
            let event = if same_product {
                available_models_updated_event(&agent_arc).await
            } else {
                let snapshot = available_models_snapshot_from_provider(&provider_clone);
                available_models_snapshot_into_event(snapshot)
            };
            drop(agent_arc);
            let _ = client_event_tx_clone.send(event);
        } else if !client_event_tx_clone.is_closed() {
            let snapshot = available_models_snapshot_from_provider(&provider_clone);
            let _ = client_event_tx_clone.send(available_models_snapshot_into_event(snapshot));
        }
        match result {
            Ok(_) => {
                send_catalog_activity(
                    &client_event_tx_clone,
                    &crate::message::format_model_refresh_progress_markdown(
                        "Updating model picker",
                        Some(95),
                    ),
                );
                send_catalog_activity(
                    &client_event_tx_clone,
                    &crate::message::format_model_refresh_progress_markdown(
                        "Model list refresh complete",
                        Some(100),
                    ),
                );
            }
            Err(err) => {
                send_catalog_activity(
                    &client_event_tx_clone,
                    &crate::message::format_model_refresh_progress_markdown(
                        "Model list refresh failed",
                        None,
                    ),
                );
                let _ = client_event_tx_clone.send(ServerEvent::Error {
                    id,
                    message: format!("Failed to refresh models: {}", err),
                    retry_after_secs: None,
                });
            }
        }
    });
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

/// Apply at a turn boundary, without blocking the connection's request reader.
pub(super) async fn handle_set_context_cap(
    id: u64,
    session_id: String,
    max_context_tokens: Option<usize>,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let agent = Arc::downgrade(agent);
    let client_event_tx = client_event_tx.clone();
    crate::runtime_activity::spawn(async move {
        let Some(agent_arc) = agent.upgrade() else {
            return;
        };
        let mut agent = agent_arc.lock().await;
        if Arc::strong_count(&agent_arc) == 1 && client_event_tx.is_closed() {
            return;
        }
        if agent.session_id() != session_id {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!(
                    "target session changed before context cap could be applied: {session_id}"
                ),
                retry_after_secs: None,
            });
            return;
        }
        match agent.set_context_cap(max_context_tokens).await {
            Ok(effective_budget) => {
                let _ = client_event_tx.send(ServerEvent::ContextCapChanged {
                    id,
                    session_id: agent.session_id().to_string(),
                    max_context_tokens: max_context_tokens.filter(|cap| *cap > 0),
                    effective_budget,
                });
            }
            Err(error) => {
                let _ = client_event_tx.send(ServerEvent::Error {
                    id,
                    message: crate::util::format_error_chain(&error),
                    retry_after_secs: None,
                });
            }
        }
    });
}

pub(super) async fn handle_set_reasoning_effort(
    id: u64,
    effort: String,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let result = if let Ok(mut agent_guard) = agent.try_lock() {
        agent_guard.set_reasoning_effort(&effort)
    } else {
        spawn_deferred_reasoning_effort_change(
            id,
            effort,
            Arc::clone(agent),
            client_event_tx.clone(),
        );
        return;
    };

    send_reasoning_effort_result(id, result, client_event_tx);
}

fn send_reasoning_effort_result(
    id: u64,
    result: anyhow::Result<Option<String>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    match result {
        Ok(effort) => {
            let _ = client_event_tx.send(ServerEvent::ReasoningEffortChanged {
                id,
                effort,
                error: None,
            });
        }
        Err(e) => {
            let _ = client_event_tx.send(ServerEvent::ReasoningEffortChanged {
                id,
                effort: None,
                error: Some(e.to_string()),
            });
        }
    }
}

fn spawn_deferred_reasoning_effort_change(
    id: u64,
    effort: String,
    agent: Arc<Mutex<Agent>>,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
) {
    let queued_at = log_provider_control_deferred("set_reasoning_effort", id);
    let agent = Arc::downgrade(&agent);
    crate::runtime_activity::spawn(async move {
        let Some(agent_arc) = agent.upgrade() else {
            return;
        };
        let mut agent_guard = agent_arc.lock().await;
        if Arc::strong_count(&agent_arc) == 1 && client_event_tx.is_closed() {
            return;
        }
        log_provider_control_lock_acquired("set_reasoning_effort", id, queued_at);
        let result = agent_guard.set_reasoning_effort(&effort);
        crate::logging::info(&format!(
            "Deferred reasoning effort change completed request_id={} requested={} success={}",
            id,
            effort,
            result.is_ok()
        ));
        send_reasoning_effort_result(id, result, &client_event_tx);
        log_provider_control_completed("set_reasoning_effort", id, queued_at);
    });
}

pub(super) async fn handle_set_service_tier(
    id: u64,
    service_tier: String,
    agent: &Arc<Mutex<Agent>>,
    provider: Option<Arc<dyn Provider>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let apply = move |provider: Arc<dyn Provider>,
                      client_event_tx: &mpsc::UnboundedSender<ServerEvent>| {
        match provider.set_service_tier(&service_tier) {
            Ok(()) => {
                let _ = client_event_tx.send(ServerEvent::ServiceTierChanged {
                    id,
                    pending: false,
                    service_tier: provider.service_tier(),
                    error: None,
                });
            }
            Err(e) => {
                let _ = client_event_tx.send(ServerEvent::ServiceTierChanged {
                    id,
                    pending: false,
                    service_tier: None,
                    error: Some(e.to_string()),
                });
            }
        }
    };

    if let Some(provider) = provider {
        // Configures the next provider request, even while the turn owns Agent.
        // The provider cannot rewrite a request already accepted upstream.
        apply(provider, client_event_tx);
    } else if let Ok(agent_guard) = agent.try_lock() {
        apply(agent_guard.provider_handle(), client_event_tx);
    } else {
        let _ = client_event_tx.send(ServerEvent::ServiceTierChanged {
            id,
            pending: true,
            service_tier: None,
            error: None,
        });
        spawn_deferred_provider_operation(
            "set_service_tier",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            apply,
        );
    }
}

pub(super) async fn handle_set_transport(
    id: u64,
    transport: String,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let apply = move |provider: Arc<dyn Provider>,
                      client_event_tx: &mpsc::UnboundedSender<ServerEvent>| {
        match provider.set_transport(&transport) {
            Ok(()) => {
                let _ = client_event_tx.send(ServerEvent::TransportChanged {
                    id,
                    transport: provider.transport(),
                    error: None,
                });
            }
            Err(e) => {
                let _ = client_event_tx.send(ServerEvent::TransportChanged {
                    id,
                    transport: None,
                    error: Some(e.to_string()),
                });
            }
        }
    };

    if let Ok(agent_guard) = agent.try_lock() {
        apply(agent_guard.provider_handle(), client_event_tx);
    } else {
        spawn_deferred_provider_operation(
            "set_transport",
            id,
            Arc::clone(agent),
            client_event_tx.clone(),
            apply,
        );
    }
}

pub(super) async fn handle_set_compaction_mode(
    id: u64,
    mode: crate::config::CompactionMode,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if let Ok(agent_guard) = agent.try_lock() {
        let registry = agent_guard.registry();
        drop(agent_guard);
        apply_set_compaction_mode(id, mode, registry, client_event_tx).await;
    } else {
        spawn_deferred_set_compaction_mode(id, mode, Arc::clone(agent), client_event_tx.clone());
    }
}

async fn apply_set_compaction_mode(
    id: u64,
    mode: crate::config::CompactionMode,
    registry: crate::tool::Registry,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let result = {
        let compaction = registry.compaction();
        let mut manager = compaction.write().await;
        manager.set_mode(mode);
        Ok::<(), anyhow::Error>(())
    };

    match result {
        Ok(()) => {
            let updated_mode = registry.compaction().read().await.mode();
            let _ = client_event_tx.send(ServerEvent::CompactionModeChanged {
                id,
                mode: updated_mode,
                error: None,
            });
        }
        Err(e) => {
            let fallback_mode = registry.compaction().read().await.mode();
            let _ = client_event_tx.send(ServerEvent::CompactionModeChanged {
                id,
                mode: fallback_mode,
                error: Some(e.to_string()),
            });
        }
    }
}

fn spawn_deferred_set_compaction_mode(
    id: u64,
    mode: crate::config::CompactionMode,
    agent: Arc<Mutex<Agent>>,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
) {
    let queued_at = log_provider_control_deferred("set_compaction_mode", id);
    let agent = Arc::downgrade(&agent);
    crate::runtime_activity::spawn(async move {
        let Some(agent_arc) = agent.upgrade() else {
            return;
        };
        let registry = {
            let agent_guard = agent_arc.lock().await;
            if Arc::strong_count(&agent_arc) == 1 && client_event_tx.is_closed() {
                return;
            }
            log_provider_control_lock_acquired("set_compaction_mode", id, queued_at);
            agent_guard.registry()
        };
        drop(agent_arc);
        apply_set_compaction_mode(id, mode, registry, &client_event_tx).await;
        log_provider_control_completed("set_compaction_mode", id, queued_at);
    });
}

fn is_product_scoped_rayu_auth_change(
    provider_hint: Option<&str>,
    auth: Option<&AuthChanged>,
) -> bool {
    let hint_is_rayu = provider_hint.is_some_and(|hint| {
        let trimmed = hint.trim();
        trimmed.eq_ignore_ascii_case("rayu")
    });
    let typed_is_rayu = auth.is_some_and(|a| a.provider.as_str().eq_ignore_ascii_case("rayu"));
    let other_provider_named = provider_hint.is_some_and(|hint| {
        let trimmed = hint.trim();
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("rayu")
    }) || auth
        .is_some_and(|a| !a.provider.as_str().eq_ignore_ascii_case("rayu"));
    hint_is_rayu
        || typed_is_rayu
        || (!other_provider_named && !crate::rayu::other_providers_enabled())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_notify_auth_changed(
    id: u64,
    provider_hint: Option<String>,
    auth: Option<AuthChanged>,
    prefer_strongest: bool,
    client_product: rayucode_core::product::Product,
    provider: &Arc<dyn Provider>,
    provider_template: &Arc<dyn Provider>,
    sessions: &SessionAgents,
    client_session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let refresh_started = Instant::now();
    let product_scoped =
        is_product_scoped_rayu_auth_change(provider_hint.as_deref(), auth.as_ref());
    let (suppress_logout_catalog_card, shared_env_changed) =
        catalog_activity::prepare_rayu_auth_sync(product_scoped, client_product);
    let shared_api_key_change = shared_env_changed
        || auth
            .as_ref()
            .and_then(|a| a.credential_source.as_ref())
            .is_some_and(|src| {
                matches!(
                    src,
                    crate::protocol::AuthCredentialSource::ApiKeyFile
                        | crate::protocol::AuthCredentialSource::ProcessEnv
                )
            });
    let effective_product_scoped = product_scoped && !shared_api_key_change;
    let product_filter = effective_product_scoped.then_some(client_product);
    if effective_product_scoped
        && auth.is_none()
        && !prefer_strongest
        && should_coalesce_duplicate_rayu_auth_notify(client_product, client_session_id)
    {
        crate::logging::debug(&format!(
            "Coalesced duplicate Rayu notify_auth_changed (product={}, session_id={})",
            client_product.as_str(),
            client_session_id
        ));
        let _ = client_event_tx.send(ServerEvent::Done { id });
        return;
    }
    if effective_product_scoped {
        crate::auth::AuthStatus::invalidate_cache_for(client_product);
    } else {
        crate::auth::AuthStatus::invalidate_cache();
    }
    provider.set_client_product(client_product);
    let (session_id, before_snapshot) = if let Ok(agent_guard) = agent.try_lock() {
        (
            agent_guard.session_id().to_string(),
            super::available_models_cache::for_agent(&agent_guard).snapshot(),
        )
    } else {
        crate::logging::event_warn(
            "SERVER_PROVIDER_CONTROL_DEFERRED",
            vec![
                ("phase", "fallback_snapshot".to_string()),
                ("operation", "notify_auth_changed".to_string()),
                ("request_id", id.to_string()),
                ("session_id", client_session_id.to_string()),
                ("reason", "agent_busy".to_string()),
            ],
        );
        (
            client_session_id.to_string(),
            available_models_snapshot_from_provider(provider),
        )
    };
    let auth_refresh_generation = begin_auth_refresh(&session_id);
    let activation_request = AuthActivationRequest::new(provider_hint, auth);
    if !suppress_logout_catalog_card {
        let activity = crate::bus::UiActivity::auth(
            Some(session_id.clone()),
            "",
            Some("Auth: refreshing providers..."),
        );
        crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(activity));
    }
    let targets =
        auth_refresh_targets(provider_template, provider, agent, sessions, product_filter).await;
    let client_event_tx_clone = client_event_tx.clone();
    // Hold only a Weak handle so auth refresh settlement (up to 10s) or a
    // busy requesting session can never pin a disconnected session's Agent
    // and trigger "still has a runtime owner" on reconnect.
    let agent_weak = Arc::downgrade(agent);
    crate::runtime_activity::spawn(async move {
        if !auth_refresh_is_current(&session_id, auth_refresh_generation) {
            return;
        }
        let activation =
            crate::auth::lifecycle::activate_auth_change_for(&activation_request, product_filter);
        super::account_usage::request_after_auth_change(id, client_event_tx_clone.clone());
        if let Some(provider_id) = activation.provider_id.as_deref() {
            // A renewed login must get a real request instead of inheriting the
            // previous credential's cached runtime failure.
            crate::provider::clear_provider_unavailable_for_account(provider_id);
        }
        crate::auth::AuthStatus::check_fast_for(client_product).log_snapshot("auth_changed");
        let mut bus_rx = crate::bus::Bus::global().subscribe();
        let AuthRefreshTargets {
            providers,
            session_providers,
            deferred_agents,
        } = targets;
        let mut refresh_providers = providers.clone();
        for candidate in &session_providers {
            if !refresh_providers
                .iter()
                .any(|existing| Arc::ptr_eq(existing, candidate))
            {
                refresh_providers.push(Arc::clone(candidate));
            }
        }
        for provider in providers {
            provider.on_auth_changed();
        }
        for provider in session_providers {
            provider.on_auth_changed_preserve_current_provider();
        }
        // Spawn other busy sessions' deferred refreshes BEFORE waiting on the
        // requesting session's own Agent lock so a busy requesting session
        // never blocks or delays unrelated sessions.
        spawn_deferred_auth_refreshes(deferred_agents, product_filter);

        // Auth refresh is global so every live session learns about newly
        // configured credentials, but the automatic post-login model switch is
        // session-local. A user logging Groq/Cerebras into one workspace should
        // not silently move unrelated sessions off their chosen provider/model.
        let Some(agent_arc) = agent_weak.upgrade() else {
            crate::bus::Bus::global().publish_models_updated();
            finish_auth_refresh(&session_id, auth_refresh_generation);
            return;
        };
        if auth_refresh_is_current(&session_id, auth_refresh_generation) {
            apply_auth_runtime_model_to_agent(
                &activation,
                activation.activated_model.as_deref(),
                &agent_arc,
                None,
            )
            .await;
        }
        let auth_selection_generation = {
            let agent_guard = agent_arc.lock().await;
            agent_guard.provider_model_selection_generation()
        };

        crate::bus::Bus::global().publish_models_updated();
        if !suppress_logout_catalog_card {
            let activity = crate::bus::UiActivity::catalog(
                Some(session_id.clone()),
                "",
                Some("Auth: model routes updating..."),
            );
            crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(activity));
        }

        // Hot-initializing providers is synchronous, while dynamic catalogs may
        // continue refreshing in the background. Push an immediate snapshot so
        // the model picker/header stop looking stale right after login, then
        // push another snapshot when the background refresh announces itself.
        let mut latest_snapshot = available_models_snapshot(&agent_arc).await;
        drop(agent_arc);
        let _ = client_event_tx_clone.send(available_models_snapshot_into_event(
            latest_snapshot.clone(),
        ));

        // Wait for the catalog work that providers actually launched. The old
        // implementation waited for two stacked 750 ms debounce windows even
        // when every provider had already finished. Tracking real work removes
        // that fixed tax while retaining the 10 s safety ceiling.
        let settle_started = Instant::now();
        let max_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut model_update_events = 0_u64;
        while refresh_providers
            .iter()
            .any(|provider| provider.auth_model_refresh_pending())
            && tokio::time::Instant::now() < max_deadline
            && agent_weak.strong_count() > 0
        {
            tokio::select! {
                event = bus_rx.recv() => {
                    if matches!(event, Ok(crate::bus::BusEvent::ModelsUpdated)) {
                        model_update_events = model_update_events.saturating_add(1);
                        let Some(agent_arc) = agent_weak.upgrade() else {
                            finish_auth_refresh(&session_id, auth_refresh_generation);
                            return;
                        };
                        latest_snapshot = available_models_snapshot(&agent_arc).await;
                        drop(agent_arc);
                        let _ = client_event_tx_clone.send(available_models_snapshot_into_event(latest_snapshot.clone()));
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
            }
        }
        let refresh_timed_out = refresh_providers
            .iter()
            .any(|provider| provider.auth_model_refresh_pending());
        let Some(agent_arc) = agent_weak.upgrade() else {
            finish_auth_refresh(&session_id, auth_refresh_generation);
            return;
        };
        latest_snapshot = available_models_snapshot(&agent_arc).await;
        let _ = client_event_tx_clone.send(available_models_snapshot_into_event(
            latest_snapshot.clone(),
        ));
        let settle_ms = settle_started.elapsed().as_millis();

        if !auth_refresh_is_current(&session_id, auth_refresh_generation) {
            drop(agent_arc);
            crate::logging::event_info(
                "SERVER_AUTH_MODEL_REFRESH_SUPERSEDED",
                vec![
                    ("session_id", session_id.clone()),
                    ("generation", auth_refresh_generation.to_string()),
                    (
                        "total_ms",
                        refresh_started.elapsed().as_millis().to_string(),
                    ),
                ],
            );
            finish_auth_refresh(&session_id, auth_refresh_generation);
            return;
        }

        let manual_model_selected_during_auth_refresh = {
            let agent_guard = agent_arc.lock().await;
            agent_guard.user_selected_provider_model_after(auth_selection_generation)
        };
        if manual_model_selected_during_auth_refresh {
            crate::logging::auth_event(
                "auth_changed_auto_model_skipped_after_manual_switch",
                activation.provider_id.as_deref().unwrap_or("auth"),
                &[("reason", "user_selected_provider_model_during_refresh")],
            );
            latest_snapshot = available_models_snapshot(&agent_arc).await;
            let _ = client_event_tx_clone.send(available_models_snapshot_into_event(
                latest_snapshot.clone(),
            ));
        } else {
            if prefer_strongest {
                if let Some(route) = crate::auth::lifecycle::globally_preferred_default_route(
                    &latest_snapshot.model_routes,
                ) {
                    apply_auth_route_to_agent(&route, &agent_arc, Some(auth_selection_generation))
                        .await;
                }
            } else if let Some(model_to_select) =
                crate::auth::lifecycle::provider_model_to_select_after_auth_with_configured_default(
                    &activation,
                    crate::config::config().provider.default_model.as_deref(),
                    latest_snapshot.provider_model.as_deref(),
                    &latest_snapshot.model_routes,
                )
            {
                apply_auth_runtime_model_to_agent(
                    &activation,
                    Some(&model_to_select),
                    &agent_arc,
                    Some(auth_selection_generation),
                )
                .await;
            }
            latest_snapshot = available_models_snapshot(&agent_arc).await;
            let _ = client_event_tx_clone.send(available_models_snapshot_into_event(
                latest_snapshot.clone(),
            ));
        }
        drop(agent_arc);

        let summary = crate::provider::summarize_model_catalog_refresh(
            before_snapshot.available_models,
            latest_snapshot.available_models.clone(),
            before_snapshot.model_routes,
            latest_snapshot.model_routes.clone(),
        );
        let catalog_invariants = crate::auth::lifecycle::validate_catalog_invariants(
            &activation,
            latest_snapshot.provider_model.as_deref(),
            &latest_snapshot.model_routes,
        );
        let catalog_warning = catalog_invariants.warning_message();
        let catalog_message = format_auth_catalog_refresh_complete(
            activation
                .provider_label
                .as_deref()
                .or(latest_snapshot.provider_name.as_deref()),
            latest_snapshot.provider_model.as_deref(),
            &summary,
            catalog_warning.is_some(),
        );
        if let Some(warning) = catalog_warning.as_deref() {
            crate::logging::warn(&format!("Auth catalog invariant warning: {warning}"));
        }
        crate::logging::event_info(
            "SERVER_AUTH_MODEL_REFRESH_COMPLETED",
            vec![
                (
                    "total_ms",
                    refresh_started.elapsed().as_millis().to_string(),
                ),
                ("settle_ms", settle_ms.to_string()),
                ("models_before", summary.model_count_before.to_string()),
                ("models_after", summary.model_count_after.to_string()),
                ("routes_before", summary.route_count_before.to_string()),
                ("routes_after", summary.route_count_after.to_string()),
                ("model_update_events", model_update_events.to_string()),
                ("timed_out", refresh_timed_out.to_string()),
            ],
        );
        if !suppress_logout_catalog_card {
            send_catalog_activity(&client_event_tx_clone, &catalog_message);
        }
        finish_auth_refresh(&session_id, auth_refresh_generation);
    });
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

/// A one-shot client (the SDK login flow, `rayu login` from another shell)
/// reports new credentials without subscribing to a session. Refresh every
/// live session's provider so subscribed clients, including Desktop chats and
/// drafts that never asked for a session-local switch, receive the new catalog
/// through `ModelsUpdated`. The post-login model switch stays session-local.
pub(super) async fn handle_unbound_notify_auth_changed(
    id: u64,
    provider_hint: Option<String>,
    auth: Option<AuthChanged>,
    client_product: rayucode_core::product::Product,
    provider_template: &Arc<dyn Provider>,
    sessions: &SessionAgents,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let product_scoped =
        is_product_scoped_rayu_auth_change(provider_hint.as_deref(), auth.as_ref());
    let shared_env_changed = catalog_activity::sync_rayu_env_if_relevant(product_scoped);
    let shared_api_key_change = shared_env_changed
        || auth
            .as_ref()
            .and_then(|a| a.credential_source.as_ref())
            .is_some_and(|src| {
                matches!(
                    src,
                    crate::protocol::AuthCredentialSource::ApiKeyFile
                        | crate::protocol::AuthCredentialSource::ProcessEnv
                )
            });
    let effective_product_scoped = product_scoped && !shared_api_key_change;
    let product_filter = effective_product_scoped.then_some(client_product);
    if effective_product_scoped
        && auth.is_none()
        && should_coalesce_duplicate_rayu_auth_notify(client_product, "__unbound__")
    {
        crate::logging::debug(&format!(
            "Coalesced duplicate unbound Rayu notify_auth_changed (product={})",
            client_product.as_str()
        ));
        let _ = client_event_tx.send(ServerEvent::Done { id });
        return;
    }
    if effective_product_scoped {
        crate::auth::AuthStatus::invalidate_cache_for(client_product);
    } else {
        crate::auth::AuthStatus::invalidate_cache();
    }
    let activation = crate::auth::lifecycle::activate_auth_change_for(
        &AuthActivationRequest::new(provider_hint, auth),
        product_filter,
    );
    super::account_usage::request_after_auth_change(id, client_event_tx.clone());
    if let Some(provider_id) = activation.provider_id.as_deref() {
        crate::provider::clear_provider_unavailable_for_account(provider_id);
    }
    let mut seen: Vec<Arc<dyn Provider>> = Vec::new();
    if product_filter.is_none_or(|p| provider_template.client_product() == p) {
        provider_template.on_auth_changed();
        seen.push(Arc::clone(provider_template));
    }
    let agents: Vec<Arc<Mutex<Agent>>> = sessions.read().await.values().cloned().collect();
    let mut idle = Vec::new();
    let mut busy = Vec::new();
    for agent in agents {
        let handle = agent.try_lock().map(|guard| guard.provider_handle());
        match handle {
            Ok(provider) => {
                if product_filter.is_none_or(|p| provider.client_product() == p) {
                    idle.push(provider);
                }
            }
            Err(_) => busy.push(Arc::downgrade(&agent)),
        }
    }
    for provider in idle {
        if !seen.iter().any(|existing| Arc::ptr_eq(existing, &provider)) {
            provider.on_auth_changed_preserve_current_provider();
            seen.push(provider);
        }
    }
    spawn_deferred_auth_refreshes(busy, product_filter);
    crate::bus::Bus::global().publish_models_updated();
    // Catalogs that refresh in the background announce themselves again with
    // their own ModelsUpdated once the network fetch completes.
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

#[cfg(test)]
#[path = "provider_control_tests.rs"]
mod provider_control_tests;

pub(super) async fn handle_switch_anthropic_account(
    id: u64,
    label: String,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if !crate::rayu::other_providers_enabled() {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: crate::rayu::other_providers_disabled_message().to_string(),
            retry_after_secs: None,
        });
        return;
    }
    match crate::auth::claude::set_active_account(&label) {
        Ok(()) => {
            crate::auth::AuthStatus::invalidate_cache();
            spawn_account_switch_refresh(
                id,
                "anthropic",
                label,
                Arc::clone(agent),
                client_event_tx.clone(),
            );
        }
        Err(e) => {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!("Failed to switch Anthropic account: {}", e),
                retry_after_secs: None,
            });
        }
    }
}

pub(super) async fn handle_switch_openai_account(
    id: u64,
    label: String,
    agent: &Arc<Mutex<Agent>>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if !crate::rayu::other_providers_enabled() {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: crate::rayu::other_providers_disabled_message().to_string(),
            retry_after_secs: None,
        });
        return;
    }
    match crate::auth::codex::set_active_account(&label) {
        Ok(()) => {
            crate::auth::AuthStatus::invalidate_cache();
            spawn_account_switch_refresh(
                id,
                "openai",
                label,
                Arc::clone(agent),
                client_event_tx.clone(),
            );
        }
        Err(e) => {
            let _ = client_event_tx.send(ServerEvent::Error {
                id,
                message: format!("Failed to switch OpenAI account: {}", e),
                retry_after_secs: None,
            });
        }
    }
}

pub(super) async fn handle_invalidate_openai_usage(
    id: u64,
    account_label: Option<String>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if !crate::rayu::other_providers_enabled() {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: crate::rayu::other_providers_disabled_message().to_string(),
            retry_after_secs: None,
        });
        return;
    }
    // Only local state changes here. A retry of this request is harmless and
    // cannot spend another reset. Acknowledge after invalidation so a following
    // prompt cannot be rejected by the pre-reset quota cooldown.
    crate::usage::invalidate_openai_usage_reset_state(account_label.as_deref()).await;
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

pub(super) async fn handle_invalidate_anthropic_usage(
    id: u64,
    account_label: Option<String>,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    if !crate::rayu::other_providers_enabled() {
        let _ = client_event_tx.send(ServerEvent::Error {
            id,
            message: crate::rayu::other_providers_disabled_message().to_string(),
            retry_after_secs: None,
        });
        return;
    }
    // Local cache and cooldown state only, so retries cannot spend a reset.
    crate::usage::invalidate_anthropic_usage_reset_state(account_label.as_deref());
    let _ = client_event_tx.send(ServerEvent::Done { id });
}

fn account_switch_selection(
    agent: &Agent,
    provider_kind: &str,
    account_label: &str,
) -> anyhow::Result<RouteSelection> {
    use rayucode_provider_core::{ActiveProvider, RuntimeKey};
    let (target, runtime_key, method, provider_label, provider_id) = match provider_kind {
        "anthropic" => (
            ActiveProvider::Claude,
            RuntimeKey::ClaudeOAuth,
            "claude-oauth",
            "Claude",
            "claude",
        ),
        "openai" => (
            ActiveProvider::OpenAI,
            RuntimeKey::OpenAIOAuth,
            "openai-oauth",
            "OpenAI",
            "openai",
        ),
        _ => anyhow::bail!("Unsupported account provider: {provider_kind}"),
    };
    let provider = agent.provider_handle();
    let model = if rayucode_provider_core::parse_provider_hint(provider.name()) == Some(target) {
        // A same-provider account switch must not silently select another model.
        provider.model()
    } else {
        let routes = provider.model_routes();
        let models: Vec<_> = routes
            .iter()
            .filter(|route| {
                route.available
                    && RouteSelection::from_model_route(route).runtime_key == runtime_key
            })
            .map(|route| route.model.as_str())
            .collect();
        crate::auth::lifecycle::preferred_model_for_provider(provider_id, &models)
            .or_else(|| models.first().map(|model| (*model).to_string()))
            .or_else(|| {
                crate::auth::lifecycle::default_model_for_provider(provider_id).map(str::to_owned)
            })
            .ok_or_else(|| anyhow::anyhow!("No OAuth model is available for {provider_label}"))?
    };
    Ok(RouteSelection {
        model,
        runtime_key,
        api_method: format!("{method}@{account_label}"),
        provider_label: provider_label.to_string(),
        detail: String::new(),
    })
}

fn apply_account_switch(
    id: u64,
    provider_kind: &str,
    account_label: &str,
    agent: &mut Agent,
    client_event_tx: &mpsc::UnboundedSender<ServerEvent>,
) {
    let current = agent.provider_model();
    let result = account_switch_selection(agent, provider_kind, account_label)
        .and_then(|selection| agent.set_route_selection(&selection))
        .map(|_| {
            agent.reset_provider_session();
            (
                agent.provider_model(),
                agent.provider_name(),
                agent.active_resolved_credential(),
                agent.provider_reasoning_effort(),
            )
        });
    // A global login preference is not this session's credential. The explicit
    // route binds a replacement runtime to the requested account and persists
    // that pin. Acknowledge it even when the model itself did not change.
    send_model_changed_result(id, result, current, agent, client_event_tx);
}

fn spawn_account_switch_refresh(
    id: u64,
    provider_kind: &'static str,
    account_label: String,
    agent: Arc<Mutex<Agent>>,
    client_event_tx: mpsc::UnboundedSender<ServerEvent>,
) {
    // Clear the selected login's failure before waiting for a busy agent. The
    // global active account can change while the asynchronous refresh waits.
    match provider_kind {
        "anthropic" => {
            crate::provider::clear_claude_provider_unavailability_for_account_label(Some(
                &account_label,
            ));
        }
        "openai" => {
            crate::provider::clear_openai_provider_unavailability_for_account_label(Some(
                &account_label,
            ));
            crate::provider::clear_all_model_unavailability_for_account();
        }
        _ => {}
    }
    let agent = Arc::downgrade(&agent);
    crate::runtime_activity::spawn(async move {
        let Some(agent_arc) = agent.upgrade() else {
            return;
        };
        let started = Instant::now();
        crate::logging::event_info(
            "SERVER_PROVIDER_CONTROL_ACCOUNT_SWITCH",
            vec![
                ("phase", "refresh_start".to_string()),
                ("provider", provider_kind.to_string()),
                ("request_id", id.to_string()),
            ],
        );
        if let Ok(mut agent_guard) = agent_arc.try_lock() {
            apply_account_switch(
                id,
                provider_kind,
                &account_label,
                &mut agent_guard,
                &client_event_tx,
            );
        } else {
            let queued_at = log_provider_control_deferred("account_switch_refresh", id);
            let mut agent_guard = agent_arc.lock().await;
            if Arc::strong_count(&agent_arc) == 1 && client_event_tx.is_closed() {
                return;
            }
            log_provider_control_lock_acquired("account_switch_refresh", id, queued_at);
            apply_account_switch(
                id,
                provider_kind,
                &account_label,
                &mut agent_guard,
                &client_event_tx,
            );
            log_provider_control_completed("account_switch_refresh", id, queued_at);
        }

        match provider_kind {
            "anthropic" => {
                tokio::spawn(async {
                    let _ = crate::usage::get().await;
                });
            }
            "openai" => {
                tokio::spawn(async {
                    let _ = crate::usage::get_openai_usage().await;
                });
            }
            _ => {}
        }

        crate::bus::Bus::global().publish_models_updated();
        let event = available_models_updated_event(&agent_arc).await;
        drop(agent_arc);
        // Account activation remains valid if its requesting client disconnected.
        if let Err(error) = client_event_tx.send(event) {
            crate::logging::debug(&format!(
                "Account switch catalog notification was not delivered: {error}"
            ));
        }
        if let Err(error) = client_event_tx.send(ServerEvent::Done { id }) {
            crate::logging::debug(&format!(
                "Account switch completion was not delivered: {error}"
            ));
        }
        crate::logging::event_info(
            "SERVER_PROVIDER_CONTROL_ACCOUNT_SWITCH",
            vec![
                ("phase", "refresh_done".to_string()),
                ("provider", provider_kind.to_string()),
                ("request_id", id.to_string()),
                ("elapsed_ms", started.elapsed().as_millis().to_string()),
            ],
        );
    });
}

#[cfg(test)]
#[path = "provider_control_busy_tests.rs"]
mod tests;
