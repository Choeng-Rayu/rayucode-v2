//! The list of chats. It is only looked at while a phone is there.

use crate::guest::about;
use crate::json::Frame;
use crate::link::Link;
use crate::rights::Role;
use crate::server::Server;
use crate::state::Engine;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

const LIST_SIZE: u32 = 120;
/// The connection stays for a phone that comes back in a moment.
const STAY: Duration = Duration::from_secs(60);
/// How often to look whether the AI has begun or ended somewhere.
const LOOK: Duration = Duration::from_millis(250);
/// The least time between two lists.
const SOON: Duration = Duration::from_millis(100);
/// The first wait after the engine did not answer. Then longer, up to the last.
const RETRY: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(10));

/// One connection to the engine for the list. It comes back by itself.
pub async fn run(server: Arc<Server>) {
    let mut wait = RETRY.0;
    loop {
        while !server.state().anybody_online() {
            server.somebody.notified().await;
        }
        let (link, mut listener, capabilities) = match server.connect(Role::View, None).await {
            Ok(connected) => connected,
            Err(error) => {
                tell(&server, Engine::Down(error.to_string()));
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY.1);
                continue;
            }
        };
        wait = RETRY.0;
        tell(&server, Engine::Ready(capabilities));
        let is_over = async { while listener.next().await.is_some() {} };
        let is_down = tokio::select! {
            () = is_over => true,
            () = keep_listing(&server, &link) => false,
        };
        if is_down {
            tell(&server, Engine::Down("The engine was restarted.".into()));
            tokio::time::sleep(wait).await;
        } else {
            tell(&server, Engine::Starting);
        }
    }
}

fn tell(server: &Server, engine: Engine) {
    let mut state = server.state();
    state.engine = engine;
    state.tell_engine(server);
}

/// Every few seconds, and at once when the AI begins or ends somewhere. Until
/// no phone has been there for a while.
async fn keep_listing(server: &Arc<Server>, link: &Link) {
    let folder = server.host.rayu_home.join("streaming_pids");
    let mut was_online = Instant::now();
    let mut listed: Option<Instant> = None;
    let mut is_wanted = false;
    let mut before = None;
    loop {
        let (is_online, watches) = {
            let state = server.state();
            (state.anybody_online(), state.anybody_watches())
        };
        if is_online {
            was_online = Instant::now();
        } else if was_online.elapsed() > STAY {
            return;
        }
        if watches {
            let now = changed(&folder).await;
            // Not more often when a phone asks for it all the time.
            let pause = if is_wanted {
                SOON
            } else {
                server.host.times.list
            };
            let is_due = listed.is_none_or(|at| at.elapsed() >= pause);
            if is_due || now != before {
                (before, is_wanted) = (now, false);
                list(server, link).await;
                listed = Some(Instant::now());
            }
        }
        let pause = match (watches, is_wanted) {
            (true, true) => SOON,
            (true, false) => LOOK,
            (false, _) => STAY / 10,
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = server.list_now.notified() => is_wanted = true,
        }
    }
}

/// The engine leaves a file in this folder for each chat in which the AI is
/// working.
async fn changed(folder: &Path) -> Option<SystemTime> {
    let folder = folder.to_path_buf();
    let looking = tokio::task::spawn_blocking(move || folder.metadata()?.modified());
    match looking.await {
        Ok(Ok(time)) => Some(time),
        _ => None,
    }
}

async fn list(server: &Arc<Server>, link: &Link) {
    let request = Frame::from_iter([
        ("req".into(), json!("list_sessions")),
        ("limit".into(), json!(LIST_SIZE)),
    ]);
    let Some(Value::Array(chats)) = link.ask(request).await.remove("sessions") else {
        return;
    };
    let host = Arc::clone(server);
    let looking = tokio::task::spawn_blocking(move || {
        let working = (host.host.working)();
        let chats = chats.into_iter().filter_map(|chat| match chat {
            Value::Object(chat) => Some(about(chat, &working)),
            _ => None,
        });
        (chats.collect::<Vec<Frame>>(), (host.host.product)())
    });
    if let Ok((chats, product)) = looking.await {
        server.state().tell_chats(chats, product == "cli");
    }
}
