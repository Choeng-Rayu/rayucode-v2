use super::Registry;

#[derive(Debug)]
pub(crate) struct UnknownTool {
    name: String,
    message: String,
}

impl std::fmt::Display for UnknownTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UnknownTool {}

impl Registry {
    pub(crate) fn unknown_tool(session_id: &str, name: &str, available: &[&str]) -> anyhow::Error {
        let mut message = format!("Unknown tool: {name}.");
        let suggestions = Self::closest_tool_names(name, available);
        if !suggestions.is_empty() {
            message.push_str(&format!(" Did you mean: {}?", suggestions.join(", ")));
        }
        if available.contains(&"mcp") && super::mcp_search_available(session_id) {
            message.push_str(
                " Use MCP search (`mcp` with action `search`) to discover connected tools.",
            );
        } else if suggestions.is_empty() && !available.is_empty() {
            message.push_str(" Check the tools provided for this request.");
        }
        UnknownTool {
            name: name.to_owned(),
            message,
        }
        .into()
    }

    /// Rerender a registry lookup error for the exact provider request.
    pub(crate) fn provider_tool_error(
        session_id: &str,
        error: &anyhow::Error,
        definitions: &[crate::message::ToolDefinition],
    ) -> String {
        if let Some(unknown) = error.downcast_ref::<UnknownTool>() {
            let names: Vec<_> = definitions.iter().map(|tool| tool.name.as_str()).collect();
            Self::unknown_tool(session_id, &unknown.name, &names).to_string()
        } else {
            error.to_string()
        }
    }

    /// Suggest up to 3 available tool names that look similar to `name`.
    /// Uses cheap, dependency-free heuristics: case-insensitive equality,
    /// prefix/substring containment, then bounded edit distance. Helps the
    /// model recover from hallucinated tool names (#104).
    pub(super) fn closest_tool_names(name: &str, available: &[&str]) -> Vec<String> {
        let needle = name.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(usize, &str)> = available
            .iter()
            .filter(|candidate| **candidate != name)
            .filter_map(|candidate| {
                let hay = candidate.to_ascii_lowercase();
                let score = if hay == needle {
                    0
                } else if hay.starts_with(&needle) || needle.starts_with(&hay) {
                    1
                } else if hay.contains(&needle) || needle.contains(&hay) {
                    2
                } else {
                    let dist = levenshtein(&needle, &hay);
                    // Only suggest near-misses, scaled to the longer name.
                    let threshold = (hay.len().max(needle.len()) / 3).max(2);
                    if dist <= threshold {
                        3 + dist
                    } else {
                        return None;
                    }
                };
                Some((score, *candidate))
            })
            .collect();
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(3)
            .map(|(_, name)| name.to_string())
            .collect()
    }
}

/// Classic Levenshtein edit distance over Unicode scalar values.
/// Used only for tool-name "did you mean" suggestions, so the simple
/// O(n*m) two-row implementation is more than sufficient.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr: Vec<usize> = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}
