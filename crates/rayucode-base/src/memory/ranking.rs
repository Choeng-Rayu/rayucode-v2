use super::*;

/// Generic query stopwords excluded from adaptive local memory matching so
/// routine prompts like "fix the bug in this file" never trigger noisy recalls.
const LOCAL_RECALL_STOPWORDS: &[&str] = &[
    "a", "about", "add", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been",
    "before", "bug", "but", "by", "can", "change", "check", "code", "could", "do", "does", "done",
    "edit", "error", "file", "files", "find", "fix", "for", "from", "get", "give", "has", "have",
    "help", "how", "i", "if", "in", "into", "is", "issue", "it", "its", "just", "keep", "let",
    "line", "lines", "make", "me", "more", "my", "need", "new", "no", "not", "now", "of", "on",
    "one", "only", "or", "our", "out", "please", "read", "remove", "run", "see", "should", "so",
    "some", "test", "tests", "than", "that", "the", "their", "them", "then", "there", "these",
    "they", "this", "those", "to", "update", "use", "using", "verify", "want", "was", "we", "what",
    "when", "where", "which", "who", "why", "will", "with", "without", "work", "would", "you",
    "your",
];

/// Smoothed corpus floor so small project stores (3-15 entries) and large
/// stores (500+ entries) yield consistent BM25 IDF magnitudes.
const ADAPTIVE_IDF_CORPUS_FLOOR: f32 = 20.0;
/// Minimum BM25 score when an exact identifier/path token matches.
const IDENTIFIER_MIN_SCORE: f32 = 2.2;
/// Base minimum BM25 score for ordinary multi-term queries.
const MULTI_TERM_BASE_SCORE: f32 = 2.0;
/// Additional BM25 score required per extra meaningful query term (capped).
const MULTI_TERM_SCORE_STEP: f32 = 0.35;
/// Minimum fraction of meaningful query terms (capped at 6) that must match
/// for ordinary multi-term queries.
const MULTI_TERM_MIN_COVERAGE: f32 = 0.35;
/// Secondary entries must score at least this fraction of the top hit to avoid
/// trailing noise.
const RELATIVE_TOP_SCORE_RATIO: f32 = 0.55;

/// Keep the most lexically relevant memories for Jev judgement. Small stores
/// pass through unchanged. Memories with no term overlap are dropped only when
/// the store is larger than the candidate budget.
pub(super) fn prefilter_for_jev(entries: Vec<MemoryEntry>, query: &str) -> Vec<MemoryEntry> {
    if entries.len() <= MAX_JEV_RECALL_CANDIDATES {
        return entries;
    }
    let ranked = bm25_rank(&entries, query, MAX_JEV_RECALL_CANDIDATES);
    let mut entries: Vec<Option<MemoryEntry>> = entries.into_iter().map(Some).collect();
    ranked
        .into_iter()
        .filter_map(|(idx, _)| entries[idx].take())
        .collect()
}

/// Rank memories by BM25 over their normalized search text.
///
/// Returns `(entry_index, score)` pairs sorted by score desc, truncated to
/// `limit`. Memories with zero query-term overlap are dropped.
pub(super) fn bm25_rank(
    entries: &[MemoryEntry],
    query_text: &str,
    limit: usize,
) -> Vec<(usize, f32)> {
    const K1: f32 = 1.2;
    const B: f32 = 0.75;

    let q_terms: Vec<String> = normalize_search_text(query_text)
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    if q_terms.is_empty() {
        return Vec::new();
    }
    let q_set: std::collections::HashSet<&String> = q_terms.iter().collect();

    // Tokenize each doc once; compute df and doc lengths.
    let docs: Vec<Vec<String>> = entries
        .iter()
        .map(|e| {
            e.searchable_text()
                .split_whitespace()
                .map(|s| s.to_string())
                .collect()
        })
        .collect();

    let n = docs.len().max(1) as f32;
    let avgdl = docs.iter().map(|d| d.len()).sum::<usize>() as f32 / n;
    let mut df: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
    for doc in &docs {
        let unique: std::collections::HashSet<&str> = doc.iter().map(|s| s.as_str()).collect();
        for t in unique {
            *df.entry(t).or_insert(0.0) += 1.0;
        }
    }

    let mut scored: Vec<(usize, f32)> = Vec::new();
    for (idx, doc) in docs.iter().enumerate() {
        if doc.is_empty() {
            continue;
        }
        let dl = doc.len() as f32;
        let mut tf: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
        for t in doc {
            *tf.entry(t.as_str()).or_insert(0.0) += 1.0;
        }
        let mut score = 0.0f32;
        for term in &q_set {
            let Some(&f) = tf.get(term.as_str()) else {
                continue;
            };
            let n_q = *df.get(term.as_str()).unwrap_or(&0.0);
            if n_q == 0.0 {
                continue;
            }
            let idf = (((n - n_q + 0.5) / (n_q + 0.5)) + 1.0).ln();
            let denom = f + K1 * (1.0 - B + B * dl / avgdl);
            score += idf * (f * (K1 + 1.0)) / denom;
        }
        if score > 0.0 {
            scored.push((idx, score));
        }
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(limit);
    scored
}

fn is_identifier_like(raw_token: &str) -> bool {
    let trimmed = raw_token
        .trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '/' | '.' | ':' | '-'));
    if trimmed.len() < 4 {
        return false;
    }
    trimmed.contains('_')
        || trimmed.contains("::")
        || trimmed.contains('/')
        || trimmed.contains(".rs")
        || trimmed.contains(".ts")
        || trimmed.contains(".toml")
        || trimmed.contains(".json")
        || trimmed.contains(".py")
        || trimmed.contains(".go")
        || (trimmed.chars().any(|c| c.is_ascii_lowercase())
            && trimmed.chars().skip(1).any(|c| c.is_ascii_uppercase()))
}

/// Extract normalized meaningful query terms plus compound identifier groups.
///
/// Because `normalize_search_text` splits `_`, `/`, `.`, `:`, and `-` into
/// spaces, an identifier like `format_header` becomes `["format", "header"]`.
/// Keeping each compound identifier as a required group ensures generic single
/// words like `"format"` alone cannot falsely satisfy the identifier fast-path.
fn extract_adaptive_query_terms(query_text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut identifier_groups: Vec<Vec<String>> = Vec::new();
    for raw in query_text.split_whitespace() {
        if is_identifier_like(raw) {
            let parts: Vec<String> = normalize_search_text(raw)
                .split_whitespace()
                .filter(|norm| norm.len() >= 3 && !LOCAL_RECALL_STOPWORDS.contains(norm))
                .map(str::to_string)
                .collect();
            let valid_group = match parts.as_slice() {
                [] => false,
                [single] => single.len() >= 7,
                _ => true,
            };
            if valid_group && !identifier_groups.contains(&parts) {
                identifier_groups.push(parts);
            }
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut terms = Vec::new();
    for tok in normalize_search_text(query_text).split_whitespace() {
        if tok.len() < 3 || LOCAL_RECALL_STOPWORDS.contains(&tok) {
            continue;
        }
        if seen.insert(tok.to_string()) {
            terms.push(tok.to_string());
        }
    }
    (terms, identifier_groups)
}

fn category_weight(cat: &MemoryCategory) -> f32 {
    match cat {
        MemoryCategory::Correction => 1.25,
        MemoryCategory::Preference => 1.15,
        MemoryCategory::Fact | MemoryCategory::Entity | MemoryCategory::Custom(_) => 1.0,
    }
}

/// Adaptive project-only local BM25 ranking for zero-network turn-1 recall.
///
/// Returns `(entry_index, weighted_score)` pairs that clear adaptive corpus-
/// and query-dependent thresholds, returning an empty Vec (`0` tokens
/// injected) when no memory is genuinely relevant or when `deadline` expires.
pub(super) fn rank_project_local_adaptive(
    entries: &[&MemoryEntry],
    query_text: &str,
    max_entries: usize,
    deadline: Option<std::time::Instant>,
) -> Vec<(usize, f32)> {
    const K1: f32 = 1.2;
    const B: f32 = 0.75;
    let expired = || deadline.is_some_and(|d| std::time::Instant::now() >= d);

    if entries.is_empty() || max_entries == 0 || expired() {
        return Vec::new();
    }

    let (q_terms, identifier_groups) = extract_adaptive_query_terms(query_text);
    if q_terms.is_empty() {
        return Vec::new();
    }

    // Tokenize each entry's normalized search text once (checking deadline
    // periodically so multi-thousand-entry graphs never blow warm/cold caps).
    let mut docs: Vec<Vec<String>> = Vec::with_capacity(entries.len());
    for (idx, e) in entries.iter().enumerate() {
        if idx & 31 == 0 && expired() {
            return Vec::new();
        }
        docs.push(
            e.searchable_text()
                .split_whitespace()
                .filter(|t| t.len() >= 2)
                .map(str::to_string)
                .collect(),
        );
    }

    let n_actual = docs.len().max(1) as f32;
    let n_eff = n_actual.max(ADAPTIVE_IDF_CORPUS_FLOOR);
    let avgdl = (docs.iter().map(|d| d.len()).sum::<usize>() as f32 / n_actual).max(1.0);

    // Only compute document frequencies for query terms (much faster on large
    // 1+ MB stores than indexing every token across all memories).
    let q_ref: std::collections::HashSet<&str> = q_terms.iter().map(String::as_str).collect();
    let mut df: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
    for (idx, doc) in docs.iter().enumerate() {
        if idx & 31 == 0 && expired() {
            return Vec::new();
        }
        let mut seen_in_doc: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for tok in doc {
            let s = tok.as_str();
            if q_ref.contains(s) && seen_in_doc.insert(s) {
                *df.entry(s).or_insert(0.0) += 1.0;
            }
        }
    }

    let effective_q_len = q_terms.len().min(6);
    let multi_term_floor =
        MULTI_TERM_BASE_SCORE + MULTI_TERM_SCORE_STEP * (effective_q_len.saturating_sub(1) as f32);

    let mut scored: Vec<(usize, f32)> = Vec::new();
    for (idx, doc) in docs.iter().enumerate() {
        if idx & 31 == 0 && expired() {
            return Vec::new();
        }
        if doc.is_empty() {
            continue;
        }
        let dl = doc.len() as f32;
        let mut tf: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
        for tok in doc {
            let s = tok.as_str();
            if q_ref.contains(s) {
                *tf.entry(s).or_insert(0.0) += 1.0;
            }
        }
        if tf.is_empty() {
            continue;
        }

        let mut raw_score = 0.0f32;
        let mut matched_terms = 0usize;
        for term in &q_terms {
            let Some(&f) = tf.get(term.as_str()) else {
                continue;
            };
            let n_q = *df.get(term.as_str()).unwrap_or(&0.0);
            if n_q == 0.0 {
                continue;
            }
            matched_terms += 1;
            let idf = (((n_eff - n_q + 0.5) / (n_q + 0.5)) + 1.0).ln();
            let denom = f + K1 * (1.0 - B + B * dl / avgdl);
            raw_score += idf * (f * (K1 + 1.0)) / denom;
        }

        // Only treat an identifier as matched when EVERY constituent part of
        // that identifier appears in the candidate memory.
        let matched_identifier = identifier_groups
            .iter()
            .any(|group| group.iter().all(|part| tf.contains_key(part.as_str())));

        let weighted = raw_score * category_weight(&entries[idx].category);
        let coverage = matched_terms as f32 / (effective_q_len.max(1) as f32);

        let passes_adaptive_gate = if matched_identifier && weighted >= IDENTIFIER_MIN_SCORE {
            true
        } else {
            matched_terms >= 2
                && coverage >= MULTI_TERM_MIN_COVERAGE
                && weighted >= multi_term_floor
        };

        if passes_adaptive_gate {
            scored.push((idx, weighted));
        }
    }

    if scored.is_empty() {
        return Vec::new();
    }

    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| entries[b.0].updated_at.cmp(&entries[a.0].updated_at))
    });

    let top_score = scored[0].1;
    let relative_floor = top_score * RELATIVE_TOP_SCORE_RATIO;
    scored.retain(|(_, score)| *score >= relative_floor);
    scored.truncate(max_entries);
    scored
}
