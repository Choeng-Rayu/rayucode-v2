use super::*;

pub(super) fn validate_agent_spawn_working_dir(
    requested: &str,
    coordinator_dir: Option<&str>,
) -> anyhow::Result<String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        anyhow::bail!("working_dir must not be empty");
    }
    if trimmed.contains(['\0', '\r', '\n']) {
        anyhow::bail!("working_dir contains invalid control characters");
    }
    let canonical_target = std::fs::canonicalize(trimmed).map_err(|error| {
        anyhow::anyhow!(
            "working_dir '{}' does not exist or cannot be resolved: {error}",
            trimmed
        )
    })?;
    if !canonical_target.is_dir() {
        anyhow::bail!("working_dir '{}' is not a directory", trimmed);
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    if let Some(coord) = coordinator_dir.map(str::trim).filter(|dir| !dir.is_empty())
        && let Ok(coord_canon) = std::fs::canonicalize(coord)
    {
        if let Some(git_common) = crate::server::git_common_dir_for(&coord_canon)
            && let Some(repo_parent) = git_common.parent()
            && let Ok(repo_canon) = std::fs::canonicalize(repo_parent)
        {
            allowed_roots.push(repo_canon);
        }
        allowed_roots.push(coord_canon);
    }
    if let Ok(rayu_dir) = crate::storage::rayu_dir() {
        let worktrees_root = rayu_dir.join("worktrees");
        if let Ok(worktrees_canon) = std::fs::canonicalize(&worktrees_root) {
            allowed_roots.push(worktrees_canon);
        } else if let Ok(rayu_canon) = std::fs::canonicalize(&rayu_dir) {
            allowed_roots.push(rayu_canon.join("worktrees"));
        }
    }

    if allowed_roots.is_empty()
        || !allowed_roots
            .iter()
            .any(|root| canonical_target.starts_with(root))
    {
        anyhow::bail!(
            "Refusing to spawn worker outside the coordinator workspace or ~/.rayu/worktrees: '{}'",
            canonical_target.display()
        );
    }

    Ok(canonical_target.display().to_string())
}

pub(super) fn cleanup_prepared_visible_spawn_session(session_id: &str) {
    crate::session_env::remove_session_env(session_id);
    crate::tool::permission_modes::forget(session_id);
    clear_headed_startup_message(session_id);
    if let Ok(path) = crate::session::session_path(session_id)
        && let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::warn(&format!(
            "Failed to clean prepared session file {}: {error}",
            path.display()
        ));
    }
    if let Ok(path) = crate::session::session_journal_path(session_id)
        && let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::warn(&format!(
            "Failed to clean prepared session file {}: {error}",
            path.display()
        ));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_visible_spawn_session<F>(
    working_dir: Option<&str>,
    model_override: Option<&str>,
    provider_key_override: Option<&str>,
    route_api_method_override: Option<&str>,
    effort_override: Option<&str>,
    selfdev_requested: bool,
    startup_message: Option<&str>,
    launch_visible: F,
) -> anyhow::Result<(String, bool)>
where
    F: FnOnce(&str, &std::path::Path, bool, Option<&str>) -> anyhow::Result<bool>,
{
    let provider_key = provider_key_for_spawn_model(model_override, provider_key_override);
    let (new_session_id, cwd) = create_visible_spawn_session(
        working_dir,
        model_override,
        provider_key.as_deref(),
        route_api_method_override,
        effort_override,
        selfdev_requested,
    )?;

    if let Some(message) = startup_message {
        persist_headed_startup_message(&new_session_id, message);
    }

    match launch_visible(
        &new_session_id,
        &cwd,
        selfdev_requested,
        provider_key.as_deref(),
    ) {
        Ok(launched) => {
            if !launched {
                cleanup_prepared_visible_spawn_session(&new_session_id);
            }
            Ok((new_session_id, launched))
        }
        Err(error) => {
            cleanup_prepared_visible_spawn_session(&new_session_id);
            Err(error)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "visible spawn registration updates swarm state, event history, and UI delivery metadata together"
)]
pub(super) async fn register_visible_spawned_member(
    session_id: &str,
    swarm_id: &str,
    working_dir: Option<&str>,
    has_startup_message: bool,
    report_back_to_session_id: Option<&str>,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    swarms_by_id: &Arc<RwLock<HashMap<String, HashSet<String>>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let now = Instant::now();
    let friendly_name = crate::id::extract_session_name(session_id)
        .map(|name| name.to_string())
        .unwrap_or_else(|| session_id.to_string());
    let (status, detail) = if has_startup_message {
        ("running".to_string(), Some("startup queued".to_string()))
    } else {
        ("spawned".to_string(), Some("launching client".to_string()))
    };

    {
        let mut members = swarm_members.write().await;
        members.insert(
            session_id.to_string(),
            SwarmMember {
                session_id: session_id.to_string(),
                event_tx,
                event_txs: HashMap::new(),
                working_dir: working_dir.map(PathBuf::from),
                swarm_id: Some(swarm_id.to_string()),
                swarm_enabled: true,
                status,
                detail,
                task_label: None,
                friendly_name: Some(friendly_name),
                report_back_to_session_id: report_back_to_session_id.map(str::to_string),
                latest_completion_report: None,
                role: "agent".to_string(),
                joined_at: now,
                last_status_change: now,
                is_headless: false,
                output_tail: None,
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: crate::protocol::SwarmMemberRuntime::default(),
            },
        );
    }

    {
        let mut swarms = swarms_by_id.write().await;
        swarms
            .entry(swarm_id.to_string())
            .or_insert_with(HashSet::new)
            .insert(session_id.to_string());
    }

    record_swarm_event_for_session(
        session_id,
        SwarmEventType::MemberChange {
            action: "joined".to_string(),
        },
        swarm_members,
        event_history,
        event_counter,
        swarm_event_tx,
    )
    .await;
    broadcast_swarm_status(swarm_id, swarm_members, swarms_by_id).await;
}
