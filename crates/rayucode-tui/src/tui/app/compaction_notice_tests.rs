use crate::protocol::ServerEvent;
use crate::tui::app::App;
use crate::tui::app::tests::create_test_app;
use crate::tui::backend::RemoteConnection;
use crate::tui::{TuiState, periodic_redraw_required, redraw_interval};
use std::time::Duration;

struct Client {
    app: App,
    remote: RemoteConnection,
    _runtime: tokio::runtime::Runtime,
}

impl Client {
    fn new() -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let remote = {
            let _guard = runtime.enter();
            RemoteConnection::dummy()
        };
        let mut app = create_test_app();
        app.is_remote = true;
        app.status_notice = None;
        Self {
            app,
            remote,
            _runtime: runtime,
        }
    }

    fn hears(&mut self, event: ServerEvent) {
        self.app.handle_server_event(event, &mut self.remote);
    }

    fn compaction_starts(&mut self, outcome_follows: bool) {
        self.hears(ServerEvent::CompactResult {
            id: 1,
            message: "Compacting context".into(),
            success: true,
            outcome_follows,
        });
    }

    fn last_message(&self) -> &str {
        &self.app.display_messages().last().unwrap().content
    }

    fn shows_progress(&self) -> bool {
        self.app
            .status_notice()
            .is_some_and(|notice| notice.starts_with("Compacting context ["))
    }

    /// Pretend the compaction started that long ago and nobody touched the
    /// keyboard since.
    fn wait(&mut self, time: Duration) {
        let past = std::time::Instant::now().checked_sub(time).unwrap();
        if let Some(since) = self.app.remote_compaction.running_since.as_mut() {
            *since = past;
        }
        self.app.last_stream_activity = Some(past);
        self.app.last_user_interaction = Some(past);
    }
}

fn applied(trigger: &str) -> ServerEvent {
    ServerEvent::Compaction {
        trigger: trigger.into(),
        pre_tokens: Some(150_000),
        post_tokens: Some(20_000),
        tokens_saved: None,
        duration_ms: None,
        messages_dropped: None,
        messages_compacted: Some(80),
        summary_chars: None,
        active_messages: None,
    }
}

#[test]
fn progress_stays_and_keeps_moving_until_the_summary_is_used() {
    let mut client = Client::new();
    client.compaction_starts(true);
    client.wait(Duration::from_secs(67));
    assert_eq!(
        client.app.status_notice(),
        Some(App::format_compaction_progress_notice(
            client
                .app
                .remote_compaction
                .running_since
                .unwrap()
                .elapsed()
        ))
    );
    assert!(client.app.status_notice().unwrap().ends_with("67s"));
    // An idle screen usually stops redrawing after 30 seconds.
    assert!(periodic_redraw_required(&client.app));
    assert!(redraw_interval(&client.app) <= Duration::from_secs(1));

    client.hears(applied("manual"));
    assert_eq!(
        client.app.status_notice(),
        Some("Context compacted".to_string())
    );
    assert!(client.last_message().contains("150k → ~20k tokens"));
    client.wait(Duration::from_secs(60));
    client.app.status_notice = None;
    assert_eq!(client.app.status_notice(), None);
    assert!(!periodic_redraw_required(&client.app));
}

#[test]
fn a_failure_says_why_and_that_nothing_changed() {
    let mut client = Client::new();
    client.compaction_starts(true);
    client.hears(ServerEvent::CompactionFailed {
        trigger: "manual".into(),
        message: "402 no credits left".into(),
    });
    assert!(!client.shows_progress());
    assert_eq!(
        client.app.status_notice(),
        Some("Compaction failed".to_string())
    );
    assert_eq!(
        client.last_message(),
        "⚠ Compaction failed (manual): 402 no credits left.\nNothing was changed: the AI still has the whole conversation. Use /compact to try again."
    );

    client.hears(ServerEvent::CompactionFailed {
        trigger: "reactive".into(),
        message: "offline".into(),
    });
    assert!(client.last_message().contains("tries again on its own"));
}

#[test]
fn a_refusal_is_not_called_a_failure() {
    let mut client = Client::new();
    client.hears(ServerEvent::CompactResult {
        id: 1,
        message: "Not enough messages".into(),
        success: false,
        outcome_follows: false,
    });
    assert_eq!(
        client.app.status_notice(),
        Some("Cannot compact".to_string())
    );
    assert!(client.app.remote_compaction.running_since.is_none());

    // Asking twice does not hide the compaction that is already running.
    client.compaction_starts(true);
    client.hears(ServerEvent::CompactResult {
        id: 2,
        message: "Compaction already in progress".into(),
        success: false,
        outcome_follows: false,
    });
    client.app.status_notice = None;
    assert!(client.shows_progress());
}

/// An older server never reports a failure. A progress line that waits for its
/// answer would stay forever.
#[test]
fn an_older_server_gets_no_lasting_progress() {
    let mut client = Client::new();
    client.compaction_starts(false);
    assert_eq!(
        client.app.status_notice(),
        Some("Compacting context".to_string())
    );
    client.app.status_notice = None;
    assert!(!client.shows_progress());
}

#[test]
fn progress_belongs_to_the_chat_and_its_connection() {
    let mut client = Client::new();
    client.app.remote_session_id = Some("session_old".into());
    client.compaction_starts(true);
    assert!(client.shows_progress());
    client.hears(ServerEvent::SessionId {
        session_id: "session_new".into(),
    });
    assert!(!client.shows_progress());

    client.compaction_starts(true);
    client.app.forget_remote_activity();
    assert!(!client.shows_progress());
}

/// The meter kept showing the size from before the compaction until the next
/// answer of the AI.
#[test]
fn the_context_meter_shrinks_with_the_compaction() {
    let mut client = Client::new();
    client.app.streaming.streaming_input_tokens = 160_000;
    client.hears(applied("manual"));
    // 150,000 -> 20,000 leaves the 10,000 tokens of prompt and tools untouched.
    assert_eq!(client.app.current_stream_context_tokens(), Some(30_000));

    // The next usage report is exact again.
    client
        .app
        .apply_stream_usage_input_report(Some(31_234), None, None);
    assert_eq!(client.app.current_stream_context_tokens(), Some(31_234));

    // The number belongs to this chat only.
    client.hears(applied("reactive"));
    client.app.remote_compaction.forget_chat();
    assert_eq!(client.app.current_stream_context_tokens(), None);
}

/// A reopened chat has no usage report yet, only an estimate of what is shown.
#[test]
fn the_context_meter_of_a_reopened_chat_never_drops_below_the_summary() {
    let mut client = Client::new();
    client
        .app
        .push_display_message(crate::tui::DisplayMessage::system("short"));
    client.hears(applied("manual"));
    assert_eq!(client.app.current_stream_context_tokens(), Some(20_000));
}
