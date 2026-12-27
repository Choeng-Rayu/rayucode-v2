//! What agents write to each other, and plans that wait for an answer.
//!
//! The swarm board shows both. They travel inside
//! [`crate::ProjectActivitySnapshot`], in fields that older versions ignore, and
//! only to a client that has the dashboard open.

use rayucode_plan::PlanItem;
use serde::{Deserialize, Serialize};

/// Posts that are kept for one swarm. The oldest make room for new ones.
pub const MAX_SWARM_POSTS: usize = 300;
/// Longest text of one post, in bytes. The rest is cut off.
pub const MAX_SWARM_POST_BYTES: usize = 8 * 1024;
/// Longest text of all posts in one event, in bytes. What does not fit follows
/// with the next event.
pub const MAX_SWARM_POSTS_EVENT_BYTES: usize = 128 * 1024;

/// An agent as it was called when the post was written. Agents leave the swarm,
/// their posts stay.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmPostAgent {
    pub session_id: String,
    /// Short name such as "fox".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the agent was started for, such as "Login page".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// One message on the board. The same text sent to several agents is one post.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SwarmPost {
    /// Place on the board of this swarm, counted from 1. Never used twice.
    pub number: u64,
    pub at_ms: u64,
    /// `task`, `message`, `channel`, `broadcast`, `report` or `plan`. Show an
    /// unknown kind like a message.
    pub kind: String,
    pub from: SwarmPostAgent,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<SwarmPostAgent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// How the sender ended, for a `report`: `ready`, `completed`, `failed`, ...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Markdown.
    pub text: String,
    /// The text was longer than [`MAX_SWARM_POST_BYTES`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// Posts that are new for a client, or have changed because the same text went
/// to one more agent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SwarmPosts {
    pub swarm_id: String,
    /// These are all posts there are: forget earlier ones. Otherwise a post
    /// replaces the one with its number, or is a new one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub complete: bool,
    pub items: Vec<SwarmPost>,
}

/// A plan that an agent proposed and nobody has accepted or rejected yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SwarmPlanProposal {
    pub proposer: SwarmPostAgent,
    pub at_ms: u64,
    pub items: Vec<PlanItem>,
}
