use super::*;

pub(super) fn merge_session_infos_with_external(
    native_sessions: Vec<SessionInfo>,
    external_sessions: &[rayucode_base::import::discovery::ExternalSessionSummary],
    sources: Option<&[String]>,
    limit: Option<usize>,
) -> Vec<SessionInfo> {
    use rayucode_base::import::discovery::{
        NativeSessionRecord, merge_with_native_sessions, source_matches_filter,
    };

    let native_records: Vec<NativeSessionRecord> = native_sessions
        .iter()
        .map(|session| NativeSessionRecord {
            session_id: session.session_id.clone(),
            working_dir: session.working_dir.clone(),
            title: session.title.clone(),
            saved: session.saved,
            updated_at_ms: session.updated_at_ms,
            transcript_bytes: session.transcript_bytes,
        })
        .collect();

    let merged_records = merge_with_native_sessions(&native_records, external_sessions);
    let mut out = Vec::with_capacity(merged_records.len());

    for record in merged_records {
        if !source_matches_filter(&record.source, sources) {
            continue;
        }
        let info = if let Some(idx) = record.native_index {
            let mut base = native_sessions[idx].clone();
            base.source = Some(record.source);
            base.external_session_id = record.external_session_id;
            base.external_path = record.external_path;
            base.external_project_name = record.external_project_name;
            base.imported = record.imported;
            base.sync_stale = record.sync_stale;
            if base.working_dir.is_none() {
                base.working_dir = record.working_dir;
            }
            if base.title.is_none() {
                base.title = record.title;
            }
            base
        } else {
            SessionInfo {
                user_connected: false,
                active_products: Vec::new(),
                edit_stats: None,
                session_id: record.session_id,
                parent_session_id: None,
                agent_label: None,
                swarm_status: None,
                working_dir: record.working_dir,
                title: record.title,
                status: "idle".to_string(),
                transcript_bytes: record.transcript_bytes,
                saved: false,
                save_label: None,
                updated_at_ms: record.updated_at_ms,
                last_active_at_ms: record.updated_at_ms,
                archived: false,
                archived_at_ms: None,
                source: Some(record.source),
                external_session_id: record.external_session_id,
                external_path: record.external_path,
                external_project_name: record.external_project_name,
                imported: false,
                sync_stale: false,
            }
        };
        out.push(info);
    }

    out.sort_by(|a, b| {
        b.saved
            .cmp(&a.saved)
            .then_with(|| {
                b.updated_at_ms
                    .unwrap_or(0)
                    .cmp(&a.updated_at_ms.unwrap_or(0))
            })
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    if let Some(limit) = limit {
        // Apply per-source-group budgets so heavy native Rayu histories never
        // crowd out Codex, Claude Code, Antigravity, Cursor, OpenCode, or Pi
        // sessions from the unified listing. When a caller explicitly filters
        // out native `rayu`, each requested external source gets the full `limit`.
        let include_native_rayu =
            sources.is_none_or(|filter| source_matches_filter("rayu", Some(filter)));
        let external_bucket_limit = if include_native_rayu {
            limit.min(100)
        } else {
            limit
        };
        let mut kept_by_bucket: BTreeMap<&'static str, usize> = BTreeMap::new();
        out.retain(|session| {
            if session.saved || session.user_connected {
                return true;
            }
            let bucket = match session.source.as_deref().unwrap_or("rayu") {
                "claude_code" | "claude_desktop" => "claude",
                "codex" | "codex_desktop" => "codex",
                "cursor" => "cursor",
                "opencode" => "opencode",
                "pi" => "pi",
                "antigravity" => "antigravity",
                _ => "rayu",
            };
            let cap = if bucket == "rayu" {
                limit
            } else {
                external_bucket_limit
            };
            let count = kept_by_bucket.entry(bucket).or_insert(0);
            if *count < cap {
                *count += 1;
                true
            } else {
                false
            }
        });
    }

    out
}

pub(super) fn external_summary_to_session_info(
    summary: &rayucode_base::import::discovery::ExternalSessionSummary,
) -> SessionInfo {
    let imported_exists =
        BridgeState::session_record_path(&summary.imported_session_id).is_some_and(|p| p.is_file());
    let local_updated_ms = if imported_exists {
        BridgeState::session_modified_ms(&summary.imported_session_id).map(|ms| ms as i64)
    } else {
        None
    };
    let sync_stale = local_updated_ms.is_some_and(|local_ms| summary.updated_at_ms > local_ms);
    let session_id = if imported_exists {
        summary.imported_session_id.clone()
    } else {
        format!("{}:{}", summary.source, summary.external_session_id)
    };
    SessionInfo {
        user_connected: false,
        active_products: Vec::new(),
        edit_stats: None,
        session_id,
        parent_session_id: None,
        agent_label: None,
        swarm_status: None,
        working_dir: summary.working_dir.clone(),
        title: Some(summary.title.clone()),
        status: "idle".to_string(),
        transcript_bytes: summary.transcript_bytes,
        saved: false,
        save_label: None,
        updated_at_ms: local_updated_ms.or(Some(summary.updated_at_ms)),
        last_active_at_ms: local_updated_ms.or(Some(summary.updated_at_ms)),
        archived: false,
        archived_at_ms: None,
        source: Some(summary.source.clone()),
        external_session_id: Some(summary.external_session_id.clone()),
        external_path: Some(summary.external_path.clone()),
        external_project_name: summary.external_project_name.clone(),
        imported: imported_exists,
        sync_stale,
    }
}

/// Handle `ApiRequest::ListExternalProjects` locally (safe to run via `spawn_blocking`).
pub fn list_external_projects_reply(api_id: u64, request: &Value) -> ServerFrame {
    let source = request
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Opt-in sources (Antigravity) are only listed when the client names them.
    let requested = source.map(|s| vec![s.to_string()]);
    let sources = rayucode_base::import::discovery::api_default_source_filter(requested.as_deref());

    let projects = rayucode_base::import::discovery::list_external_projects_for_sources(
        rayucode_base::import::discovery::DEFAULT_EXTERNAL_SCAN_LIMIT,
        Some(&sources),
    )
    .into_iter()
    .map(|project| {
        let project_key = project
            .working_dir
            .as_deref()
            .unwrap_or(project.project_name.as_str());
        ExternalProjectInfo {
            id: format!("{}:{project_key}", project.source),
            source: project.source,
            name: project.project_name,
            working_dir: project.working_dir,
            session_count: project.session_count,
            updated_at_ms: project.latest_updated_at_ms,
            sessions: project
                .sessions
                .iter()
                .map(external_summary_to_session_info)
                .collect(),
        }
    })
    .collect();

    ServerFrame::reply(api_id, ApiEvent::ExternalProjects { projects })
}
