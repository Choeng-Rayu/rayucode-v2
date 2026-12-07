use super::*;

pub(in crate::server) async fn handle_get_compacted_history(
    id: u64,
    session_id: &str,
    agent: &Arc<Mutex<Agent>>,
    writer: &Arc<Mutex<WriteHalf>>,
    visible_messages: usize,
    recent_history: bool,
) -> Result<()> {
    let mut timing = Timing::new(
        if recent_history {
            "recent_history_page"
        } else {
            "compacted_history_page"
        },
        Some(id),
        session_id,
    );
    let started = Instant::now();
    let (messages, images, compacted_info, source) = match agent.try_lock() {
        Ok(agent_guard) => {
            let (messages, images, info) = if recent_history {
                let (messages, images) = agent_guard.get_history_and_rendered_images();
                let (messages, images, info) =
                    recent_history_window(messages, images, visible_messages);
                (messages, images, Some(info))
            } else {
                agent_guard.get_history_and_rendered_images_with_compacted_history(visible_messages)
            };
            (messages, images, info, "live")
        }
        Err(_) => {
            timing.stage("persisted_load");
            let loaded = crate::session::Session::load_for_remote_startup(session_id)
                .or_else(|_| crate::session::Session::load_startup_stub(session_id));
            if loaded.is_err() {
                timing.result(&loaded);
            }
            let session = loaded?;
            timing.stage("render");
            let (rendered_messages, images, info) = if recent_history {
                let (messages, images) = crate::session::render_messages_and_images(&session);
                (messages, images, None)
            } else {
                crate::session::render_messages_and_images_with_compacted_history(
                    &session,
                    visible_messages,
                )
            };
            let messages = rendered_messages
                .into_iter()
                .map(rendered_to_history_message)
                .collect();
            let (messages, images, info) = if recent_history {
                let (messages, images, info) =
                    recent_history_window(messages, images, visible_messages);
                (messages, images, Some(info))
            } else {
                (messages, images, info)
            };
            (messages, images, info, "persisted")
        }
    };

    let compacted_info = compacted_info.unwrap_or(crate::session::RenderedCompactedHistoryInfo {
        total_messages: 0,
        visible_messages: 0,
        remaining_messages: 0,
        hidden_user_prompts: 0,
    });
    crate::logging::info(&format!(
        "[TIMING] get_compacted_history: session={}, source={}, requested={}, visible={}, remaining={}, messages={}, total={}ms",
        session_id,
        source,
        visible_messages,
        compacted_info.visible_messages,
        compacted_info.remaining_messages,
        messages.len(),
        started.elapsed().as_millis(),
    ));

    timing.stage("encode");
    let event = ServerEvent::CompactedHistory {
        id,
        session_id: session_id.to_string(),
        messages,
        images,
        compacted_total: compacted_info.total_messages,
        compacted_visible: compacted_info.visible_messages,
        compacted_remaining: compacted_info.remaining_messages,
        compacted_hidden_prompts: compacted_info.hidden_user_prompts,
    };
    let json = encode_event(&event);
    timing.stage("writer_lock");
    let mut writer = writer.lock().await;
    timing.stage("write");
    let result = writer.write_all(json.as_bytes()).await;
    timing.result(&result);
    result.map_err(Into::into)
}

/// Slice rendered messages into a clean turn-aligned page `[start..end)` and filter/rebase
/// anchored images so they stay aligned with the sliced transcript.
pub(in crate::server) fn slice_history_page(
    messages: Vec<HistoryMessage>,
    images: Vec<crate::session::RenderedImage>,
    limit: usize,
    before_index: Option<usize>,
) -> (
    Vec<HistoryMessage>,
    Vec<crate::session::RenderedImage>,
    bool,
    Option<usize>,
    usize,
) {
    let total = messages.len();
    let end = before_index.unwrap_or(total).min(total);
    let effective_limit = limit.max(1);
    let raw_start = end.saturating_sub(effective_limit);

    let is_prompt = |message: &HistoryMessage| {
        message.role == "user" && !crate::session::is_attached_image_label_text(&message.content)
    };
    let is_turn_start = |message: &HistoryMessage| is_prompt(message) && !message.is_engine_internal;

    // Prefer aligning page start to a visible user turn boundary so a page never
    // splits an assistant response from its prompt (or lands on an internal
    // system reminder), bounded to at most 2x `limit`.
    let start = if raw_start > 0 && raw_start < end && !is_turn_start(&messages[raw_start]) {
        let min_snap = raw_start.saturating_sub(effective_limit);
        (min_snap..raw_start)
            .rev()
            .find(|&idx| is_turn_start(&messages[idx]))
            .unwrap_or(raw_start)
    } else {
        raw_start
    };

    let excluded_prompts = messages[..start].iter().filter(|m| is_prompt(m)).count();
    let sliced: Vec<HistoryMessage> = messages
        .into_iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    let visible_prompts = sliced.iter().filter(|m| is_prompt(m)).count();
    let tool_ids: std::collections::HashSet<&str> = sliced
        .iter()
        .filter_map(|m| m.tool_data.as_ref().map(|t| t.id.as_str()))
        .collect();

    let filtered_images = images
        .into_iter()
        .filter_map(|mut image| {
            match &mut image.anchor {
                Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal }) => {
                    *ordinal = ordinal.checked_sub(excluded_prompts)?;
                    if *ordinal >= visible_prompts {
                        return None;
                    }
                }
                Some(crate::session::RenderedImageAnchor::ToolCall { id }) => {
                    if !tool_ids.contains(id.as_str()) {
                        return None;
                    }
                }
                None if image.history_message_index.is_none() => return None,
                None => {}
            }
            if let Some(index) = image.history_message_index {
                if index < start || index >= end {
                    return None;
                }
                image.history_message_index = Some(index - start);
            }
            Some(image)
        })
        .collect();

    let has_more = start > 0;
    let next_before_index = has_more.then_some(start);
    (sliced, filtered_images, has_more, next_before_index, total)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::server) async fn handle_get_history_page(
    id: u64,
    session_id: &str,
    client_is_processing: bool,
    agent: &Arc<Mutex<Agent>>,
    sessions: &SessionAgents,
    client_connections: &Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
    writer: &Arc<Mutex<WriteHalf>>,
    limit: usize,
    before_index: Option<usize>,
    supports_pdf_panels: bool,
) -> Result<()> {
    let started = Instant::now();
    let is_initial_tail = before_index.is_none();
    let (all_messages, all_images, source) = match agent.try_lock() {
        Ok(agent_guard) => {
            let (messages, images) = agent_guard.get_history_and_rendered_images();
            (messages, images, "live")
        }
        Err(_) => {
            let loaded = crate::server::run_blocking_io(|| {
                crate::session::Session::load_for_remote_startup(session_id)
                    .or_else(|_| crate::session::Session::load_startup_stub(session_id))
            });
            match loaded {
                Ok(session) => {
                    let (rendered_messages, images) =
                        crate::session::render_messages_and_images(&session);
                    let messages = rendered_messages
                        .into_iter()
                        .map(rendered_to_history_message)
                        .collect();
                    (messages, images, "persisted")
                }
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::NotFound)
                        && sessions.read().await.contains_key(session_id) =>
                {
                    // Fresh in-memory sessions have no transcript on disk until
                    // their first persisted message; return an empty page rather
                    // than disconnecting the client while a turn holds `agent`.
                    (Vec::new(), Vec::new(), "live_empty")
                }
                Err(error) => return Err(error),
            }
        }
    };

    let (messages, images, has_more, next_before_index, total_messages) =
        slice_history_page(all_messages, all_images, limit, before_index);

    // Only fetch side-panel / applets / file-changes / activity on the initial tail load;
    // older-page requests only need the transcript slice so they stay sub-5 ms.
    let (activity, side_panel, applets, file_changes) = if is_initial_tail {
        let activity = super::session_activity_snapshot(
            client_connections,
            session_id,
            client_is_processing,
        )
        .await;
        let side_panel = crate::server::client_writer::side_panel_for_client(
            crate::side_panel::snapshot_for_session(session_id).unwrap_or_default(),
            supports_pdf_panels,
        );
        let (applets, file_changes) = crate::server::run_blocking_io(|| {
            let applets = crate::applets::snapshot_for_session(session_id).unwrap_or_default();
            let file_changes = {
                let snapshot = crate::file_changes::snapshot_for_session(session_id);
                (!snapshot.is_empty()).then_some(snapshot)
            };
            (applets, file_changes)
        });
        (activity, side_panel, applets, file_changes)
    } else {
        (None, Default::default(), Default::default(), None)
    };

    crate::logging::info(&format!(
        "[TIMING] get_history_page: session={}, source={}, limit={}, before={:?}, returned={}/{}, has_more={}, total={}ms",
        session_id,
        source,
        limit,
        before_index,
        messages.len(),
        total_messages,
        has_more,
        started.elapsed().as_millis(),
    ));

    let event = ServerEvent::HistoryPage {
        id,
        session_id: session_id.to_string(),
        messages,
        images,
        has_more,
        next_before_index,
        total_messages,
        activity,
        side_panel,
        applets,
        file_changes,
    };
    let json = encode_event(&event);
    let mut writer = writer.lock().await;
    writer.write_all(json.as_bytes()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, content: &str) -> HistoryMessage {
        HistoryMessage {
            role: role.to_string(),
            content: content.to_string(),
            tool_calls: None,
            tool_data: None,
            tool_duration_ms: None,
            response_stats: None,
            is_engine_internal: false,
        }
    }

    #[test]
    fn slice_history_page_aligns_to_user_turn_and_pages_to_zero() {
        let messages = vec![
            msg("user", "turn 0"),
            msg("assistant", "reply 0a"),
            msg("assistant", "reply 0b"),
            msg("user", "turn 1"),
            msg("assistant", "reply 1a"),
            msg("user", "turn 2"),
            msg("assistant", "reply 2a"),
        ];
        let images = vec![
            crate::session::RenderedImage {
                label: Some("[Image 1]".into()),
                media_type: "image/png".into(),
                data: "AAA".into(),
                source: crate::session::RenderedImageSource::UserInput,
                anchor: Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal: 0 }),
                history_message_index: Some(0),
            },
            crate::session::RenderedImage {
                label: Some("[Image 2]".into()),
                media_type: "image/png".into(),
                data: "BBB".into(),
                source: crate::session::RenderedImageSource::UserInput,
                anchor: Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal: 2 }),
                history_message_index: Some(5),
            },
        ];

        // Tail page with limit=3 lands on index 4 (assistant), snaps back to index 3 (user "turn 1").
        let (page1, imgs1, has_more1, next1, total1) =
            slice_history_page(messages.clone(), images.clone(), 3, None);
        assert_eq!(total1, 7);
        assert!(has_more1);
        assert_eq!(next1, Some(3));
        assert_eq!(page1.len(), 4);
        assert_eq!(page1[0].content, "turn 1");
        assert_eq!(page1[3].content, "reply 2a");
        assert_eq!(imgs1.len(), 1);
        assert_eq!(imgs1[0].label.as_deref(), Some("[Image 2]"));
        assert_eq!(
            imgs1[0].anchor,
            Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal: 1 })
        );
        assert_eq!(imgs1[0].history_message_index, Some(2));

        // Second page before_index=3 fetches indices 0..3 cleanly with has_more=false.
        let (page2, imgs2, has_more2, next2, total2) =
            slice_history_page(messages, images, 3, next1);
        assert_eq!(total2, 7);
        assert!(!has_more2);
        assert_eq!(next2, None);
        assert_eq!(page2.len(), 3);
        assert_eq!(page2[0].content, "turn 0");
        assert_eq!(imgs2.len(), 1);
        assert_eq!(imgs2[0].label.as_deref(), Some("[Image 1]"));
        assert_eq!(
            imgs2[0].anchor,
            Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal: 0 })
        );
        assert_eq!(imgs2[0].history_message_index, Some(0));
    }

    #[test]
    fn slice_history_page_skips_engine_internal_user_reminders_when_snapping() {
        let mut reminder = msg("user", "<system-reminder>hidden context</system-reminder>");
        reminder.is_engine_internal = true;
        let messages = vec![
            msg("user", "real prompt 0"),
            msg("assistant", "reply 0"),
            msg("user", "real prompt 1"),
            reminder,
            msg("assistant", "reply 1"),
        ];

        // Tail limit=2 lands on index 3 (internal reminder), so snap must back up to index 2 ("real prompt 1").
        let (page, _, has_more, next, total) = slice_history_page(messages, Vec::new(), 2, None);
        assert_eq!(total, 5);
        assert!(has_more);
        assert_eq!(next, Some(2));
        assert_eq!(page.len(), 3);
        assert_eq!(page[0].content, "real prompt 1");
    }
}
