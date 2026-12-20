//! Engine-side skill auto-activation: pick the one installed skill a user
//! message is clearly asking for, without an explicit `/name`.
//!
//! The matcher is a pure function over skill metadata (name, description,
//! frontmatter `triggers`). It never reads skill bodies, so a long SKILL.md
//! cannot drown out a precise description, and it never does I/O.
//!
//! Scoring is BM25 over a small per-skill document. Name tokens and trigger
//! words are weighted above description words. A skill is selected only when
//! its score clears an absolute floor AND beats the runner-up by a margin, so
//! ambiguous messages activate nothing rather than the wrong skill.

use super::Skill;
use std::collections::{HashMap, HashSet};

/// Words that carry no intent in skill descriptions or requests. Generic
/// "skill description" vocabulary (`use`, `when`, `before`) is included
/// because nearly every description starts with "Use when ...".
const STOPWORDS: &[&str] = &[
    "a",
    "about",
    "after",
    "again",
    "all",
    "also",
    "an",
    "and",
    "any",
    "anything",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "done",
    "for",
    "from",
    "get",
    "give",
    "got",
    "had",
    "has",
    "have",
    "help",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "just",
    "let",
    "lets",
    "like",
    "make",
    "me",
    "might",
    "more",
    "most",
    "must",
    "my",
    "need",
    "needs",
    "new",
    "no",
    "not",
    "now",
    "of",
    "on",
    "one",
    "only",
    "or",
    "other",
    "our",
    "out",
    "over",
    "please",
    "should",
    "so",
    "some",
    "something",
    "such",
    "than",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "to",
    "too",
    "up",
    "us",
    "use",
    "used",
    "uses",
    "using",
    "very",
    "want",
    "was",
    "way",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "why",
    "will",
    "with",
    "without",
    "would",
    "you",
    "your",
];

/// Field weights: how many times a token counts toward a skill document.
const NAME_WEIGHT: u32 = 3;
const TRIGGER_WEIGHT: u32 = 3;
const DESCRIPTION_WEIGHT: u32 = 1;
/// Flat bonus when a multi-word trigger phrase appears verbatim in the message.
const TRIGGER_PHRASE_BONUS: f32 = 4.0;

/// BM25 parameters (standard values).
const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.75;

/// Minimum meaningful tokens a message needs before it is matched at all.
const MIN_QUERY_TOKENS: usize = 2;

/// IDF is computed as if at least this many skills were installed, so the
/// absolute `min_score` floor behaves the same for a user with 2 skills as for
/// one with 30. Without it, BM25 IDF collapses toward ln(2) on tiny corpora and
/// nothing ever clears the floor.
const MIN_IDF_CORPUS: f32 = 20.0;

/// Selection thresholds. Defaults are tuned on the bundled test corpus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoActivateThresholds {
    /// Absolute score the winner must reach.
    pub min_score: f32,
    /// The winner must score at least `margin` times the runner-up.
    pub margin: f32,
}

impl Default for AutoActivateThresholds {
    fn default() -> Self {
        Self {
            min_score: 3.0,
            margin: 1.5,
        }
    }
}

/// The selected skill plus the evidence behind the choice (for logging).
#[derive(Debug, Clone, PartialEq)]
pub struct SkillMatch {
    pub name: String,
    pub score: f32,
    pub runner_up: Option<(String, f32)>,
}

/// Lowercase, split on non-alphanumerics, drop stopwords and short tokens,
/// and apply a light suffix stem so "failing"/"failure"/"fails" meet.
fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .filter(|word| word.len() >= 3 && !STOPWORDS.contains(&word.as_str()))
        .map(|word| stem(&word))
        .collect()
}

fn stem(word: &str) -> String {
    for suffix in [
        "ations", "ation", "ing", "ures", "ure", "ies", "ed", "es", "s",
    ] {
        if let Some(root) = word.strip_suffix(suffix)
            && root.len() >= 3
        {
            return root.to_string();
        }
    }
    word.to_string()
}

/// Whether a query token and a document token denote the same word. Exact
/// stems match; otherwise a shared prefix of 4+ chars covers stems the
/// suffix list missed ("debug" vs "debugging" -> "debugg").
fn token_matches(query: &str, doc: &str) -> bool {
    if query == doc {
        return true;
    }
    let (short, long) = if query.len() <= doc.len() {
        (query, doc)
    } else {
        (doc, query)
    };
    short.len() >= 4 && long.starts_with(short)
}

struct SkillDoc<'a> {
    name: &'a str,
    /// Token -> weighted term frequency.
    terms: HashMap<String, u32>,
    /// Weighted document length.
    len: u32,
    /// Multi-word trigger phrases, lowercased.
    phrases: Vec<&'a str>,
}

impl<'a> SkillDoc<'a> {
    fn build(skill: &'a Skill) -> Self {
        let mut terms: HashMap<String, u32> = HashMap::new();
        let mut len = 0;
        let mut add = |text: &str, weight: u32| {
            for token in tokens(text) {
                *terms.entry(token).or_default() += weight;
                len += weight;
            }
        };
        add(&skill.name.replace(['-', '_'], " "), NAME_WEIGHT);
        add(&skill.description, DESCRIPTION_WEIGHT);
        for trigger in &skill.activation.triggers {
            add(trigger, TRIGGER_WEIGHT);
        }
        let phrases = skill
            .activation
            .triggers
            .iter()
            .map(String::as_str)
            .filter(|trigger| trigger.split_whitespace().count() > 1)
            .collect();
        Self {
            name: &skill.name,
            terms,
            len,
            phrases,
        }
    }

    /// Weighted frequency of the best-matching document token for `query`.
    fn frequency(&self, query: &str) -> u32 {
        if let Some(tf) = self.terms.get(query) {
            return *tf;
        }
        self.terms
            .iter()
            .filter(|(doc_token, _)| token_matches(query, doc_token))
            .map(|(_, tf)| *tf)
            .max()
            .unwrap_or(0)
    }
}

/// Score every auto-activatable skill against `message`, highest first.
/// Skills scoring zero are omitted. Exposed for diagnostics and tests.
pub fn rank_skills<'a>(
    message: &str,
    skills: impl IntoIterator<Item = &'a Skill>,
) -> Vec<(String, f32)> {
    let mut query: Vec<String> = tokens(message);
    let mut seen = HashSet::new();
    query.retain(|token| seen.insert(token.clone()));
    if query.len() < MIN_QUERY_TOKENS {
        return Vec::new();
    }

    let docs: Vec<SkillDoc<'_>> = skills
        .into_iter()
        .filter(|skill| skill.activation.allows_auto_activation())
        .map(SkillDoc::build)
        .collect();
    if docs.is_empty() {
        return Vec::new();
    }

    let doc_count = docs.len() as f32;
    let avg_len = docs.iter().map(|doc| doc.len as f32).sum::<f32>() / doc_count;
    let idf_corpus = doc_count.max(MIN_IDF_CORPUS);
    let idf: Vec<f32> = query
        .iter()
        .map(|term| {
            let df = docs.iter().filter(|doc| doc.frequency(term) > 0).count() as f32;
            ((idf_corpus - df + 0.5) / (df + 0.5) + 1.0).ln()
        })
        .collect();

    let lowered_message = message.to_ascii_lowercase();
    let mut scored: Vec<(String, f32)> = docs
        .iter()
        .map(|doc| {
            let norm = BM25_K1 * (1.0 - BM25_B + BM25_B * doc.len as f32 / avg_len.max(1.0));
            let mut score: f32 = query
                .iter()
                .zip(&idf)
                .map(|(term, idf)| {
                    let tf = doc.frequency(term) as f32;
                    if tf == 0.0 {
                        0.0
                    } else {
                        idf * tf * (BM25_K1 + 1.0) / (tf + norm)
                    }
                })
                .sum();
            if doc
                .phrases
                .iter()
                .any(|phrase| lowered_message.contains(phrase))
            {
                score += TRIGGER_PHRASE_BONUS;
            }
            (doc.name.to_string(), score)
        })
        .filter(|(_, score)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
}

/// Whether `message` is a candidate for auto-activation at all: slash
/// commands, empty input, and pure code/log pastes are left alone.
pub fn message_is_matchable(message: &str) -> bool {
    let trimmed = message.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return false;
    }
    // A message that is only a fenced block is a paste, not a request.
    if trimmed.starts_with("```") && trimmed.ends_with("```") && trimmed.matches("```").count() == 2
    {
        return false;
    }
    true
}

/// Detect short localized micro-edit requests (for example typo fixes, renames,
/// or explicit `file:line` one-liners) that do not ask for a heavier workflow
/// skill (debugging, architecture, review, refactoring). Explicit `/skill`
/// invocations bypass `select_skill` completely.
fn is_localized_micro_edit(message: &str) -> bool {
    let words: Vec<&str> = message.split_whitespace().collect();
    if words.is_empty() || words.len() > 36 {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    const BROAD_INTENT: &[&str] = &[
        "debug",
        "investigate",
        "crash",
        "intermittent",
        "flaky",
        "design",
        "architect",
        "architecture",
        "refactor",
        "rewrite",
        "migrate",
        "migration",
        "review",
        "audit",
        "plan",
        "brainstorm",
        "benchmark",
        "accessibility",
        "a11y",
        "security",
        "tdd",
        "test-driven",
        "skill",
        "module",
        "subsystem",
    ];
    if BROAD_INTENT.iter().any(|kw| lower.contains(kw)) {
        return false;
    }
    let has_micro_cue = [
        "typo",
        "spelling",
        "rename ",
        "remove unused",
        "unused import",
        "off-by-one",
        "one-line",
        "around line",
        "at line ",
    ]
    .iter()
    .any(|cue| lower.contains(cue));
    let has_file_line = words.iter().any(|w| {
        let cleaned = w.trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | ',' | '.' | '(' | ')'));
        if let Some((path_part, line_part)) = cleaned.rsplit_once(':') {
            !path_part.is_empty()
                && path_part.contains('.')
                && !line_part.is_empty()
                && line_part.bytes().all(|b| b.is_ascii_digit())
        } else {
            false
        }
    });
    has_micro_cue || has_file_line
}

/// Pick the single skill `message` clearly asks for, or `None` when nothing
/// clears the threshold or two skills are too close to call.
pub fn select_skill<'a>(
    message: &str,
    skills: impl IntoIterator<Item = &'a Skill>,
    thresholds: AutoActivateThresholds,
) -> Option<SkillMatch> {
    if !message_is_matchable(message) {
        return None;
    }
    let skill_vec: Vec<&'a Skill> = skills.into_iter().collect();
    let ranked = rank_skills(message, skill_vec.iter().copied());
    let (name, score) = ranked.first()?.clone();

    if is_localized_micro_edit(message) {
        let lowered = message.to_ascii_lowercase();
        let has_verbatim_phrase = skill_vec
            .iter()
            .find(|s| s.name == name)
            .is_some_and(|s| {
                s.activation.triggers.iter().any(|trigger| {
                    trigger.split_whitespace().count() > 1 && lowered.contains(trigger.as_str())
                })
            });
        if !has_verbatim_phrase {
            return None;
        }
    }

    if score < thresholds.min_score {
        return None;
    }
    let runner_up = ranked.get(1).cloned();
    if let Some((_, second)) = &runner_up
        && score < second * thresholds.margin
    {
        return None;
    }
    Some(SkillMatch {
        name,
        score,
        runner_up,
    })
}

#[cfg(test)]
#[path = "auto_activate_tests.rs"]
mod tests;
