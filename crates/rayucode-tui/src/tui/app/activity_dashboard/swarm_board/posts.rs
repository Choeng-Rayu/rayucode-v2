//! What agents wrote to each other, as the server sent it, and as rows.

use super::crew::Crew;
use super::words::{ago, first_line, reason};
use crate::protocol::{SwarmPost, SwarmPosts};
use crate::tui::khmer_text::pack;
use rayucode_tui_render::swarm_board::{AgentState, PostLine};
use std::collections::HashSet;

/// Posts are kept at most this many here too, whatever a server sends.
const MOST: usize = 1000;

/// All posts of one swarm, in the order of their numbers.
#[derive(Debug, Clone, Default)]
pub(super) struct Posts {
    swarm_id: String,
    items: Vec<SwarmPost>,
    /// Messages that the user sent from here and that are not on the board yet:
    /// to whom, and the text.
    sent: Vec<(String, String)>,
    /// Numbers of those that have arrived.
    own: HashSet<u64>,
}

impl Posts {
    pub fn items(&self) -> &[SwarmPost] {
        &self.items
    }

    pub fn get(&self, number: u64) -> Option<&SwarmPost> {
        self.items.iter().find(|post| post.number == number)
    }

    pub fn merge(&mut self, news: SwarmPosts) {
        if news.complete || news.swarm_id != self.swarm_id {
            self.items.clear();
        }
        if news.swarm_id != self.swarm_id {
            self.own.clear();
            self.swarm_id = news.swarm_id;
        }
        for post in news.items {
            let mine = self.sent.iter().position(|(to, text)| {
                *text == post.text && post.to.iter().any(|agent| agent.session_id == *to)
            });
            if let Some(place) = mine {
                self.sent.swap_remove(place);
                self.own.insert(post.number);
            }
            match self.items.binary_search_by_key(&post.number, |p| p.number) {
                Ok(place) => self.items[place] = post,
                Err(place) => self.items.insert(place, post),
            }
        }
        let extra = self.items.len().saturating_sub(MOST);
        self.items.drain(..extra);
    }

    /// The user wrote this. The server only knows the chat that it came from.
    pub fn sent_by_user(&mut self, to: &str, text: &str) {
        self.sent.push((to.to_string(), text.trim().to_string()));
    }

    fn sender(&self, post: &SwarmPost, crew: &Crew) -> String {
        if self.own.contains(&post.number) {
            return "You".to_string();
        }
        crew.name_of(&post.from)
    }

    fn receivers(post: &SwarmPost, crew: &Crew) -> String {
        if let Some(channel) = &post.channel {
            return format!("#{}", channel.trim_start_matches('#'));
        }
        let everyone = crew.members.len().saturating_sub(1);
        if post.kind == "broadcast" && (post.to.len() > 2 || post.to.len() >= everyone) {
            return "everyone".to_string();
        }
        let names: Vec<String> = post.to.iter().map(|agent| crew.name_of(agent)).collect();
        match names.as_slice() {
            [] => "everyone".to_string(),
            [first, second, rest @ ..] if !rest.is_empty() => {
                format!("{first}, {second} +{}", rest.len())
            }
            names => names.join(", "),
        }
    }

    /// "Login page → Main agent"
    pub fn route(&self, post: &SwarmPost, crew: &Crew) -> String {
        format!(
            "{} → {}",
            self.sender(post, crew),
            Self::receivers(post, crew)
        )
    }

    pub fn line(&self, post: &SwarmPost, crew: &Crew) -> PostLine {
        let from_main =
            self.own.contains(&post.number) || crew.place(&post.from.session_id) == Some(0);
        PostLine {
            number: post.number,
            time: clock(post.at_ms, "%H:%M"),
            from: pack(&self.sender(post, crew)),
            from_main,
            to: pack(&Self::receivers(post, crew)),
            state: state(post),
            text: pack(&match state(post) {
                Some(AgentState::Failed) => reason(&first_line(&post.text)),
                _ => first_line(&post.text),
            }),
        }
    }

    /// Whether `filter`, in small letters, is in the names or in the text.
    pub fn matches(&self, post: &SwarmPost, crew: &Crew, filter: &str) -> bool {
        let has = |text: &str| text.to_lowercase().contains(filter);
        let animal = |name: &Option<String>| name.as_deref().is_some_and(has);
        has(&post.text)
            || has(&self.route(post, crew))
            || animal(&post.from.name)
            || post.to.iter().any(|agent| animal(&agent.name))
            || format!("#{}", post.number) == filter
    }
}

fn state(post: &SwarmPost) -> Option<AgentState> {
    match post.status.as_deref()? {
        "failed" | "crashed" => Some(AgentState::Failed),
        "stopped" => Some(AgentState::Stopped),
        _ => Some(AgentState::Done),
    }
}

/// Local time.
fn clock(at_ms: u64, format: &str) -> String {
    let utc = chrono::DateTime::from_timestamp_millis(at_ms as i64);
    utc.map_or(String::new(), |utc| {
        utc.with_timezone(&chrono::Local).format(format).to_string()
    })
}

/// "19:47:12 · 2 min ago"
pub(super) fn when(at_ms: u64, now_ms: u64) -> String {
    format!("{} · {}", clock(at_ms, "%H:%M:%S"), ago(at_ms, now_ms))
}

/// The whole text of a post.
pub(super) fn reading_text(post: &SwarmPost) -> String {
    if post.cut {
        format!(
            "{}\n\n*The text goes on in the chat of its writer.*",
            post.text
        )
    } else {
        post.text.clone()
    }
}
