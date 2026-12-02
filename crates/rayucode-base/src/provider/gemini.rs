//! Disconnected Gemini compatibility shim.
//!
//! Both `rayucode-provider-gemini` and `rayucode-provider-gemini-runtime` have
//! been moved to `crates/un-use-provider/` and disconnected from the Rayu-only
//! build.

pub const DEFAULT_MODEL: &str = "gemini-pro-latest";

pub fn is_gemini_model_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.starts_with("gemini-")
        && trimmed
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_'))
}
