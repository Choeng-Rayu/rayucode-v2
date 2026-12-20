//! Deferred built-in tool loading and on-demand `tool_search` proxy.
//!
//! When `[tools] deferred_builtins = true` (or `RAYU_DEFERRED_BUILTINS=1`),
//! core coding tools stay immediately available in every request while
//! specialized built-ins (browser, gmail, calendar, notebook_edit, swarm,
//! session_search, todo, etc.) are hidden from the eager schema prefix and
//! exposed on demand through `tool_search`:
//! - On providers supporting native `defer_loading` (`ToolDefinition::defer_loading`),
//!   specialized tools are marked `defer_loading = true` and `tool_search`
//!   attaches `tool_references` so the provider loads matching schemas cleanly.
//! - On all other providers (OpenAI-compatible / DeepSeek / MiniMax / Rayu Gateway),
//!   specialized built-in schemas are omitted from the static prefix to preserve
//!   KV prompt-cache stability and `tool_search` supports `search`, `inspect`,
//!   and `call` (dispatching through `Registry::execute` with full permission,
//!   policy, hook, and output-guard enforcement).

#[cfg(test)]
#[path = "deferred_builtins_tests.rs"]
mod tests;

use super::{Tool, ToolContext, ToolOutput, WeakRegistry};
use crate::message::ToolDefinition;
use anyhow::{Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) const TOOL_SEARCH_NAME: &str = "tool_search";

/// Essential coding and session tools that always remain eager when deferred
/// built-ins are enabled so normal bug fixes, edits, searches, tests, and
/// memory operations incur zero discovery round-trips.
const CORE_EAGER_BUILTINS: &[&str] = &[
    "read",
    "edit",
    "apply_patch",
    "write",
    "agentgrep",
    "bash",
    "batch",
    "memory",
    TOOL_SEARCH_NAME,
];

/// Maximum full schemas returned in a single `search` response so broad queries
/// do not flood context.
const MAX_DETAILED_SEARCH_RESULTS: usize = 6;
/// Maximum description characters in search summaries.
const SUMMARY_DESCRIPTION_CHARS: usize = 160;
/// Maximum tool references attached on native-deferred providers per query.
const MAX_TOOL_REFERENCES: usize = 16;

/// Returns `true` when `name` belongs to the always-eager core coding surface.
pub(crate) fn is_core_eager_builtin(name: &str) -> bool {
    CORE_EAGER_BUILTINS.contains(&name)
}

pub(crate) fn explicit_enabled_tools(raw_enabled: &[String]) -> Option<HashSet<String>> {
    let mut set = HashSet::new();
    for name in raw_enabled {
        let trimmed = name.trim().trim_matches('"');
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
            return None;
        }
        set.insert(rayucode_tool_types::resolve_tool_name(trimmed).to_string());
    }
    (!set.is_empty()).then_some(set)
}

fn should_stay_eager(
    name: &str,
    explicit_enabled: Option<&HashSet<String>>,
    sdk: Option<&crate::protocol::SessionToolConfig>,
) -> bool {
    if is_core_eager_builtin(name) {
        return true;
    }
    // `exit_plan_mode` is already filtered out by permission_gate when not in
    // plan mode; keep it eager whenever plan mode exposes it.
    if name == "exit_plan_mode" || name == "user_response" {
        return true;
    }
    // MCP tools are governed by `apply_mcp_tool_exposure` (separate contract).
    if name == "mcp" || name.starts_with("mcp__") {
        return true;
    }
    // SDK custom tools registered by the host client stay eager.
    if sdk.is_some_and(|config| config.custom.iter().any(|tool| tool.name == name)) {
        return true;
    }
    // If the user explicitly passed a narrow `[tools] enabled = [...]` allow-list
    // (NOT a broad profile like `coding`), honor every explicitly listed tool eagerly.
    if let Some(allowed) = explicit_enabled
        && !allowed.contains("*")
        && !allowed.contains("all")
        && allowed.contains(name)
    {
        return true;
    }
    false
}

/// Project built-in tool definitions according to `deferred_builtins` mode.
///
/// - When `deferred_enabled` is `false`, `tool_search` is removed so there is
///   zero schema overhead in the default/fallback path.
/// - When `deferred_enabled` is `true`, non-core built-ins are either marked
///   `defer_loading = true` (when `native_deferred` is `true`) or withheld
///   from the eager request list and exposed via `tool_search`.
pub(crate) fn apply_deferred_builtin_exposure(
    tools: &mut Vec<ToolDefinition>,
    deferred_enabled: bool,
    native_deferred: bool,
    allowed_tools: Option<&HashSet<String>>,
    sdk: Option<&crate::protocol::SessionToolConfig>,
) {
    if !deferred_enabled {
        tools.retain(|tool| tool.name != TOOL_SEARCH_NAME);
        return;
    }

    let has_tool_search = tools.iter().any(|tool| tool.name == TOOL_SEARCH_NAME);
    if !has_tool_search {
        return;
    }

    // Never defer every non-proxy tool (some providers reject requests where
    // no normal tool has `defer_loading == false`).
    let eager_non_search = tools
        .iter()
        .filter(|tool| {
            tool.name != TOOL_SEARCH_NAME && should_stay_eager(&tool.name, allowed_tools, sdk)
        })
        .count();
    if eager_non_search == 0 {
        tools.retain(|tool| tool.name != TOOL_SEARCH_NAME);
        return;
    }

    if native_deferred {
        for tool in tools.iter_mut() {
            if !should_stay_eager(&tool.name, allowed_tools, sdk) {
                tool.defer_loading = true;
            }
        }
        return;
    }

    tools.retain(|tool| should_stay_eager(&tool.name, allowed_tools, sdk));
}

#[derive(Debug, Deserialize)]
struct ToolSearchInput {
    action: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Serialize)]
struct ToolSummaryEntry {
    name: String,
    description: String,
}

#[derive(Debug, Serialize)]
struct ToolDetailedEntry {
    name: String,
    description: String,
    input_schema: Value,
}

pub struct ToolSearchTool {
    registry: WeakRegistry,
}

impl ToolSearchTool {
    pub fn new(registry: WeakRegistry) -> Self {
        Self { registry }
    }
}

fn clip_summary(text: &str, max_chars: usize) -> String {
    let first_line = text.lines().next().unwrap_or(text).trim();
    if first_line.chars().count() <= max_chars {
        return first_line.to_string();
    }
    let mut clipped: String = first_line.chars().take(max_chars).collect();
    clipped.push('…');
    clipped
}

fn matches_query(terms: &[String], name: &str, description: &str) -> Option<u8> {
    if terms.is_empty() {
        return Some(2);
    }
    let lower_name = name.to_ascii_lowercase();
    if terms.iter().all(|term| lower_name.contains(term.as_str())) {
        return Some(2);
    }
    let combined = format!("{lower_name} {}", description.to_ascii_lowercase());
    if terms.iter().all(|term| combined.contains(term.as_str())) {
        return Some(1);
    }
    None
}

async fn visible_deferred_definitions(
    registry: &super::Registry,
    session_id: &str,
) -> Vec<ToolDefinition> {
    let policy = super::session_tool_policy(session_id);
    let allowed = policy.as_ref().and_then(|p| p.allowed_tools.as_ref());
    let disabled = policy.as_ref().map(|p| &p.disabled_tools);
    let selfdev_surface = match policy.as_ref().and_then(|p| p.selfdev_surface) {
        Some(surface) => surface,
        None => super::SessionSelfDevSurface::from_flags(false, false),
    };
    let sdk = super::sdk::config(session_id);
    let mut defs = registry
        .session_inventory(session_id, allowed, disabled, selfdev_surface, sdk.as_ref())
        .await;
    super::permission_gate::filter_tool_definitions(session_id, &mut defs);
    let explicit = explicit_enabled_tools(&crate::config::config().tools.enabled);
    defs.retain(|def| !should_stay_eager(&def.name, explicit.as_ref(), sdk.as_ref()));
    defs
}

#[async_trait]
impl Tool for ToolSearchTool {
    fn name(&self) -> &str {
        TOOL_SEARCH_NAME
    }

    fn description(&self) -> &str {
        "Discover, inspect schemas, and call deferred built-in tools (todo, browser, web, search, swarm, etc.)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["search", "inspect", "call"],
                    "description": "search: find deferred tools by keyword (empty query lists all); inspect: return full parameter schemas for exact tool names; call: invoke a deferred tool by name with arguments."
                },
                "query": {
                    "type": "string",
                    "description": "Keyword filter for action='search'."
                },
                "names": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Exact tool names for action='inspect'."
                },
                "name": {
                    "type": "string",
                    "description": "Exact deferred tool name for action='call'."
                },
                "arguments": {
                    "type": "object",
                    "description": "JSON argument object forwarded to the tool for action='call'."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let params: ToolSearchInput = serde_json::from_value(input)?;
        let Some(registry) = self.registry.upgrade() else {
            bail!("Tool registry is no longer available");
        };

        match params.action.as_str() {
            "search" => {
                let terms: Vec<String> = params
                    .query
                    .as_deref()
                    .unwrap_or("")
                    .split_whitespace()
                    .map(str::to_ascii_lowercase)
                    .collect();
                let defs = visible_deferred_definitions(&registry, &ctx.session_id).await;
                let mut ranked: Vec<(u8, ToolDefinition)> = defs
                    .into_iter()
                    .filter_map(|def| {
                        matches_query(&terms, &def.name, &def.description).map(|rank| (rank, def))
                    })
                    .collect();
                ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));

                if ranked.is_empty() {
                    return Ok(ToolOutput::new(
                        "No deferred built-in tools matched your query.",
                    ));
                }

                let refs: Vec<String> = ranked
                    .iter()
                    .take(MAX_TOOL_REFERENCES)
                    .map(|(_, def)| def.name.clone())
                    .collect();

                // Broad empty-query listing returns compact summaries; targeted
                // queries return full schemas for top matches so the model can
                // call immediately on the very next turn.
                let body = if terms.is_empty() || ranked.len() > MAX_DETAILED_SEARCH_RESULTS {
                    let summaries: Vec<ToolSummaryEntry> = ranked
                        .iter()
                        .map(|(_, def)| ToolSummaryEntry {
                            name: def.name.clone(),
                            description: clip_summary(&def.description, SUMMARY_DESCRIPTION_CHARS),
                        })
                        .collect();
                    serde_json::to_string_pretty(&summaries)?
                } else {
                    let detailed: Vec<ToolDetailedEntry> = ranked
                        .iter()
                        .map(|(_, def)| ToolDetailedEntry {
                            name: def.name.clone(),
                            description: def.description.clone(),
                            input_schema: def.input_schema.clone(),
                        })
                        .collect();
                    serde_json::to_string_pretty(&detailed)?
                };
                Ok(ToolOutput::new(body)
                    .with_title("tool_search")
                    .with_metadata(json!({ "tool_references": refs })))
            }
            "inspect" => {
                if params.names.is_empty() {
                    bail!("action='inspect' requires a non-empty 'names' array");
                }
                let defs = visible_deferred_definitions(&registry, &ctx.session_id).await;
                let mut found = Vec::new();
                let mut missing = Vec::new();
                let mut refs = Vec::new();
                for requested in &params.names {
                    let resolved =
                        super::Registry::resolve_tool_name_for_session(&ctx.session_id, requested);
                    if let Some(def) = defs
                        .iter()
                        .find(|d| d.name == resolved || d.name == *requested)
                    {
                        refs.push(def.name.clone());
                        found.push(ToolDetailedEntry {
                            name: def.name.clone(),
                            description: def.description.clone(),
                            input_schema: def.input_schema.clone(),
                        });
                    } else {
                        missing.push(requested.clone());
                    }
                }
                let payload = json!({
                    "tools": found,
                    "not_found": missing,
                });
                let mut out = ToolOutput::new(serde_json::to_string_pretty(&payload)?)
                    .with_title("tool_search inspect");
                if !refs.is_empty() {
                    out = out.with_metadata(json!({ "tool_references": refs }));
                }
                Ok(out)
            }
            "call" => {
                let raw_name = params
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("action='call' requires a non-empty 'name'"))?;
                let resolved =
                    super::Registry::resolve_tool_name_for_session(&ctx.session_id, raw_name);
                if resolved == TOOL_SEARCH_NAME {
                    bail!("tool_search cannot recursively call itself");
                }
                let args = params.arguments.unwrap_or_else(|| json!({}));
                let sub_ctx =
                    ctx.for_subcall(format!("{}:tool_search:{resolved}", ctx.tool_call_id));
                registry.execute(resolved, args, sub_ctx).await
            }
            other => bail!(
                "Invalid tool_search action '{}': expected 'search', 'inspect', or 'call'",
                other
            ),
        }
    }
}
