//! Access to a chat that no turn is running in.
use anyhow::Result;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

/// Right after a client was told that its chat is open, the engine reads the
/// model list for it, which takes a few milliseconds.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Refuses only when a turn is running. A client that sends its tools right
/// after opening a chat must not be told that the chat is busy.
pub(super) async fn lock_idle<T>(chat: &Mutex<T>, has_turn: bool) -> Result<MutexGuard<'_, T>> {
    if !has_turn && let Ok(chat) = tokio::time::timeout(SETTLE_TIMEOUT, chat.lock()).await {
        return Ok(chat);
    }
    anyhow::bail!("Session is busy")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    #[tokio::test]
    async fn a_chat_that_was_just_opened_is_not_busy() {
        let chat = Arc::new(Mutex::new(()));
        let opening = chat.clone().lock_owned().await;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(opening);
        });
        assert!(lock_idle(&chat, false).await.is_ok());
    }

    #[tokio::test]
    async fn a_running_turn_is_reported_at_once() {
        let chat = Mutex::new(());
        let _turn = chat.lock().await;
        let asked = Instant::now();
        assert!(lock_idle(&chat, true).await.is_err());
        assert!(asked.elapsed() < SETTLE_TIMEOUT);
    }

    #[tokio::test]
    async fn waiting_ends_when_the_chat_does_not_become_free() {
        let chat = Mutex::new(());
        let _held = chat.lock().await;
        let error = lock_idle(&chat, false).await.err().expect("still held");
        assert_eq!(error.to_string(), "Session is busy");
    }
}
