//! What fills the context of a chat. Every client shows these same numbers:
//! `/context` in the terminal and the context circle in Desktop and VS Code.
//!
//! The size of the whole context is what the provider counted for the last
//! request, or what the last compaction left over. How it splits up can only be
//! estimated from the length of the texts, so the parts are fitted to that size.

use crate::compaction::{CHARS_PER_TOKEN, RECENT_TURNS_TO_KEEP, sent_char_count, shortened_before};
use crate::message::{ContentBlock, Role, ToolDefinition};
use crate::session::{Session, StoredDisplayRole};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

#[path = "context_usage_prompt.rs"]
mod prompt;
#[path = "context_usage_report.rs"]
mod report;
pub use report::short_tokens;

/// More than this many entries of one part are added up in a last one.
const MAX_ITEMS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartId {
    Summary,
    Messages,
    Files,
    Memories,
    BuiltInTools,
    McpTools,
    Skills,
    SystemPrompt,
    InstructionFiles,
}

impl PartId {
    /// In the order in which they are shown.
    pub const ALL: [Self; 9] = [
        Self::Summary,
        Self::Messages,
        Self::Files,
        Self::Memories,
        Self::BuiltInTools,
        Self::McpTools,
        Self::Skills,
        Self::SystemPrompt,
        Self::InstructionFiles,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Summary => "Summary of earlier chat",
            Self::Messages => "Messages",
            Self::Files => "Files read",
            Self::Memories => "Memories",
            Self::BuiltInTools => "Built-in tools",
            Self::McpTools => "MCP tools",
            Self::Skills => "Skills",
            Self::SystemPrompt => "System prompt",
            Self::InstructionFiles => "Instruction files",
        }
    }

    /// Part of the conversation. The rest is the same in every request.
    const fn is_chat(self) -> bool {
        matches!(
            self,
            Self::Summary | Self::Messages | Self::Files | Self::Memories
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub name: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPart {
    pub id: PartId,
    pub label: String,
    pub tokens: u64,
    /// What this part consists of, biggest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ContextItem>,
}

/// When a chat on this model is compacted by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoCompact {
    pub at: u64,
    /// What `auto` means for this model.
    pub automatic: u64,
    /// The user has chosen `at`.
    #[serde(default)]
    pub chosen: bool,
    /// From this size on, the provider charges a higher price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_step: Option<u64>,
    /// Other sizes worth offering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<u64>,
    /// The user allows this chat no more than that.
    #[serde(skip)]
    pub cap: Option<usize>,
    /// What the provider's model list says about `price_step`.
    #[serde(skip)]
    pub listed_price_step: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub model: String,
    /// Tokens that the model can take.
    pub window: u64,
    pub used: u64,
    /// The provider has counted `used`. Otherwise it is an estimate.
    pub measured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<AutoCompact>,
    /// Only parts that take any space.
    pub parts: Vec<ContextPart>,
    /// Tokens that `/compact` would free, without counting the new summary.
    #[serde(default)]
    pub compactable: u64,
    /// The most useful thing the user can do now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
}

impl ContextUsage {
    pub fn tokens(&self, id: PartId) -> u64 {
        self.parts
            .iter()
            .find(|part| part.id == id)
            .map_or(0, |part| part.tokens)
    }

    pub fn free(&self) -> u64 {
        self.window.saturating_sub(self.used)
    }

    pub fn percent(&self, tokens: u64) -> f64 {
        if self.window == 0 {
            return 0.0;
        }
        tokens as f64 / self.window as f64 * 100.0
    }
}

/// What the AI knows of the messages that were compacted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EarlierChat {
    /// Nothing was compacted, so it still has every message.
    #[default]
    Complete,
    Summary {
        text: String,
        messages: usize,
    },
    /// The provider has written the summary in a form that only it can read.
    ProviderOnly {
        messages: usize,
    },
}

impl EarlierChat {
    pub fn of(session: &Session) -> Self {
        let Some(state) = &session.compaction else {
            return Self::Complete;
        };
        let messages = crate::compaction::summarized_messages(state);
        match state.openai_encrypted_content {
            Some(_) => Self::ProviderOnly { messages },
            None => Self::Summary {
                text: state.summary_text.clone(),
                messages,
            },
        }
    }
}

/// Estimated sizes, before they are fitted to what the provider counted.
#[derive(Debug, Clone, Default)]
pub struct Estimate {
    earlier_chat: EarlierChat,
    /// Characters of every part, by what they are.
    parts: HashMap<PartId, HashMap<String, usize>>,
    /// The first request of the chat: its tokens, counted by the provider, and
    /// the characters of its messages. The rest of it were the fixed parts.
    first_request: Option<(u64, usize)>,
    /// Characters that a compaction would take out of the requests.
    to_free: usize,
    working_dir: Option<String>,
}

impl Estimate {
    /// `chars` of text that belong to a part, and what they are.
    pub fn add(&mut self, part: PartId, name: impl Into<String>, chars: usize) {
        if chars > 0 {
            let items = self.parts.entry(part).or_default();
            *items.entry(name.into()).or_default() += chars;
        }
    }

    pub fn add_tools(&mut self, tools: &[ToolDefinition]) {
        // The AI gets a deferred tool only once it asks for it.
        for tool in tools.iter().filter(|tool| !tool.defer_loading) {
            let mcp = tool.name.strip_prefix("mcp__");
            match mcp.and_then(|name| name.split_once("__")) {
                Some((server, _)) => self.add(PartId::McpTools, server, tool.prompt_chars()),
                None => self.add(PartId::BuiltInTools, &tool.name, tool.prompt_chars()),
            }
        }
    }

    /// The conversation as the AI gets it: a summary in place of the messages
    /// that were compacted, then the rest.
    pub fn add_chat(&mut self, session: &Session) {
        self.earlier_chat = EarlierChat::of(session);
        self.working_dir = session.working_dir.clone();
        let compaction = session.compaction.as_ref();
        let summary = compaction.map_or(0, crate::compaction::summary_tokens);
        self.add(PartId::Summary, "Summary", summary * CHARS_PER_TOKEN);
        let summarized = compaction.map_or(0, crate::compaction::summarized_messages);
        let shortened = compaction
            .and_then(|state| state.shortened_before)
            .unwrap_or(0);

        let recent = session.messages.len().saturating_sub(RECENT_TURNS_TO_KEEP);
        let shortened_next =
            shortened_before(session.messages.iter().map(|m| m.content.as_slice()));
        let mut results = HashMap::new();
        let mut earlier_chars = 0;
        for (index, message) in session.messages.iter().enumerate() {
            if self.first_request.is_none()
                && let Some(tokens) = message.token_usage.as_ref().and_then(|u| u.prompt_tokens)
            {
                self.first_request = Some((tokens, earlier_chars));
            }
            for block in &message.content {
                if let ContentBlock::ToolUse {
                    id, name, input, ..
                } = block
                {
                    results.insert(id.as_str(), self.result_of(name, input));
                }
                let block_alone = std::slice::from_ref(block);
                let chars = sent_char_count(index, block_alone, shortened);
                earlier_chars += chars;
                if index >= summarized {
                    self.to_free += match index < recent {
                        true => chars,
                        false => chars.saturating_sub(sent_char_count(
                            index,
                            block_alone,
                            shortened_next,
                        )),
                    };
                }
                if index >= summarized {
                    let (part, name) = match block {
                        ContentBlock::ToolResult { tool_use_id, .. } => results
                            .get(tool_use_id.as_str())
                            .cloned()
                            .unwrap_or((PartId::Messages, "Other results".into())),
                        ContentBlock::Image { .. } => (PartId::Files, "Pictures".into()),
                        _ => written_by(&message.role, message.display_role, block),
                    };
                    self.add(part, name, chars);
                }
            }
        }
    }

    /// Where the result of a tool belongs, and how it is called.
    fn result_of(&self, tool: &str, input: &serde_json::Value) -> (PartId, String) {
        match tool {
            "read" | "read_file" => {
                let path = ["file_path", "path", "file"]
                    .iter()
                    .find_map(|key| input[key].as_str())
                    .unwrap_or(tool);
                let inside = self
                    .working_dir
                    .as_deref()
                    .and_then(|dir| path.strip_prefix(dir))
                    .map(|path| path.trim_start_matches(['/', '\\']));
                (PartId::Files, inside.unwrap_or(path).to_string())
            }
            "glob" | "grep" | "agentgrep" | "ls" | "list_files" => {
                (PartId::Files, format!("{tool} searches"))
            }
            _ => (PartId::Messages, format!("{tool} results")),
        }
    }

    fn tokens(&self, chat: bool) -> f64 {
        let chars: usize = self
            .parts
            .iter()
            .filter(|(part, _)| part.is_chat() == chat)
            .flat_map(|(_, items)| items.values())
            .sum();
        chars as f64 / CHARS_PER_TOKEN as f64
    }

    /// How much bigger or smaller the chat and the fixed parts really are, if
    /// both together are `total` tokens.
    fn scales(&self, total: Option<u64>) -> (f64, f64) {
        let (chat, fixed) = (self.tokens(true), self.tokens(false));
        let Some(total) = total
            .map(|total| total as f64)
            .filter(|_| chat + fixed > 0.0)
        else {
            return (1.0, 1.0);
        };
        // Instructions and tools are English and JSON, so their estimate is
        // close. The first request shows how close. A chat can be in any
        // language, and its estimate far off, so it gets what is left.
        let fixed_scale = self
            .first_request
            .map(|(tokens, chars)| (tokens as f64, chars as f64 / CHARS_PER_TOKEN as f64))
            .filter(|(_, messages)| *messages < fixed)
            .map_or(1.0, |(tokens, messages)| (tokens - messages) / fixed)
            .clamp(0.7, 1.6);
        let left = total - fixed * fixed_scale;
        if chat > 0.0 && left > chat * 0.3 {
            (left / chat, fixed_scale)
        } else {
            (total / (chat + fixed), total / (chat + fixed))
        }
    }

    /// The parts. Together they are exactly `total` tokens.
    fn fit(&self, total: Option<u64>) -> Vec<ContextPart> {
        let (chat_scale, fixed_scale) = self.scales(total);
        let mut exact = 0.0_f64;
        let mut parts = Vec::new();
        for id in PartId::ALL {
            let Some(items) = self.parts.get(&id) else {
                continue;
            };
            let scale = if id.is_chat() {
                chat_scale
            } else {
                fixed_scale
            };
            let size = |chars: usize| chars as f64 / CHARS_PER_TOKEN as f64 * scale;
            // Rounding the running total keeps the sum of the parts right.
            let before = exact.round();
            exact += size(items.values().sum());
            let tokens = (exact.round() - before) as u64;
            if tokens > 0 {
                parts.push(ContextPart {
                    id,
                    label: id.label().to_string(),
                    tokens,
                    items: biggest_first(items, size),
                });
            }
        }
        parts
    }

    /// What `/context` shows. `total` is the known size of the whole context.
    pub fn usage(
        &self,
        model: String,
        window: u64,
        total: Option<ContextSize>,
        auto_compact: Option<AutoCompact>,
    ) -> ContextUsage {
        let total_tokens = total.map(|size| size.tokens);
        let parts = self.fit(total_tokens);
        let (chat_scale, _) = self.scales(total_tokens);
        let mut usage = ContextUsage {
            model,
            window,
            used: parts.iter().map(|part| part.tokens).sum(),
            measured: total.is_some_and(|size| size.measured),
            auto_compact,
            parts,
            compactable: (self.to_free as f64 / CHARS_PER_TOKEN as f64 * chat_scale) as u64,
            tip: None,
        };
        usage.tip = report::tip(&usage);
        usage
    }
}

/// The size of a whole context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextSize {
    pub tokens: u64,
    /// Counted by the provider. Otherwise it is what a compaction left over.
    pub measured: bool,
}

fn written_by(
    role: &Role,
    display_role: Option<StoredDisplayRole>,
    block: &ContentBlock,
) -> (PartId, String) {
    if let ContentBlock::Text { text, .. } = block {
        let memory = ["<memory>", "<auto-memory", "# Relevant Memory"];
        if memory.iter().any(|mark| text.contains(mark)) {
            return (PartId::Memories, "Memories".into());
        }
        if display_role == Some(StoredDisplayRole::System) || text.starts_with("<system-reminder>")
        {
            let about_project = text.contains("# Session Context");
            let name = if about_project {
                "Project info"
            } else {
                "Notes from Rayu"
            };
            return (PartId::Messages, name.into());
        }
    }
    let name = match role {
        Role::User => "Your messages",
        Role::Assistant => "AI answers",
    };
    (PartId::Messages, name.into())
}

fn biggest_first(items: &HashMap<String, usize>, size: impl Fn(usize) -> f64) -> Vec<ContextItem> {
    let mut items: Vec<_> = items
        .iter()
        .map(|(name, chars)| ContextItem {
            name: name.clone(),
            tokens: size(*chars).round() as u64,
        })
        .collect();
    items.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
    if items.len() > MAX_ITEMS {
        let rest = items.split_off(MAX_ITEMS - 1);
        items.push(ContextItem {
            name: format!("{} more", rest.len()),
            tokens: rest.iter().map(|item| item.tokens).sum(),
        });
    }
    items
}

impl AutoCompact {
    /// The live settings for a chat on `model`. The rest stays as it is.
    pub fn refresh(&mut self, model: &str, window: usize) {
        let mut manager = crate::compaction::CompactionManager::new();
        manager.set_context_cap_override(self.cap);
        manager.set_listed_model(model, window, self.listed_price_step);
        *self = manager.auto_compact();
    }
}

/// While the AI works on a turn, nobody else can look into its chat. These are
/// the numbers of its last request, so that `/context` works then as well.
static RUNNING: LazyLock<Mutex<VecDeque<(String, Estimate, ContextUsage)>>> =
    LazyLock::new(Mutex::default);
const MAX_RUNNING: usize = 64;

fn running() -> MutexGuard<'static, VecDeque<(String, Estimate, ContextUsage)>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A request is about to be sent.
pub fn note_request(session_id: &str, estimate: Estimate, usage: ContextUsage) {
    let mut running = running();
    running.retain(|(id, ..)| id != session_id);
    running.push_back((session_id.to_string(), estimate, usage));
    if running.len() > MAX_RUNNING {
        running.pop_front();
    }
}

/// The provider has counted the last request.
pub fn note_measured(session_id: &str, tokens: u64) {
    let mut running = running();
    if let Some((_, estimate, usage)) = running.iter_mut().find(|(id, ..)| id == session_id) {
        let size = ContextSize {
            tokens,
            measured: true,
        };
        *usage = estimate.usage(
            std::mem::take(&mut usage.model),
            usage.window,
            Some(size),
            usage.auto_compact.take(),
        );
    }
}

/// The numbers of the last request of a chat whose turn is running.
pub fn of_running_turn(session_id: &str) -> Option<ContextUsage> {
    running()
        .iter()
        .find(|(id, ..)| id == session_id)
        .map(|(_, _, usage)| usage.clone())
}

/// What the AI knows of the compacted messages in a chat whose turn is running.
pub fn earlier_chat_of_running_turn(session_id: &str) -> Option<EarlierChat> {
    running()
        .iter()
        .find(|(id, ..)| id == session_id)
        .map(|(_, estimate, _)| estimate.earlier_chat.clone())
}

#[cfg(test)]
#[path = "context_usage_tests.rs"]
mod tests;
