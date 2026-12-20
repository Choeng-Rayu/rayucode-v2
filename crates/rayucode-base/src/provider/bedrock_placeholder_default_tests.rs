use super::*;

fn route(model: &str, available: bool) -> ModelRoute {
    ModelRoute {
        model: model.to_string(),
        provider: "AWS Bedrock".to_string(),
        api_method: "bedrock".to_string(),
        available,
        presentation: None,
        detail: String::new(),
        usage: None,
        cheapness: None,
        access: None,
    }
}

#[test]
fn bedrock_placeholder_promotes_to_newest_usable_claude() {
    let routes = vec![
        route(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, true),
        route("anthropic.claude-sonnet-4-20250514-v1:0", true),
        route("us.anthropic.claude-opus-6-v1", true),
        route("amazon.nova-pro-v1:0", true),
    ];
    assert_eq!(
        bedrock_promoted_default(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, &routes)
            .as_deref(),
        Some("us.anthropic.claude-opus-6-v1")
    );
}

#[test]
fn bedrock_placeholder_skips_unusable_routes() {
    // A newer Opus that needs a missing inference profile is unavailable
    // and must not become the default.
    let routes = vec![
        route("anthropic.claude-opus-5-20260101-v1:0", false),
        route("anthropic.claude-sonnet-4-20250514-v1:0", true),
    ];
    assert_eq!(
        bedrock_promoted_default(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, &routes)
            .as_deref(),
        Some("anthropic.claude-sonnet-4-20250514-v1:0")
    );
}

/// AWS Bedrock is disconnected in the Rayu-only build: `new_bedrock_provider`
/// keeps the stub placeholder, exposes no catalog, and reports no credentials.
#[test]
fn new_bedrock_provider_is_disconnected_stub() {
    let fresh = new_bedrock_provider();
    assert_eq!(
        fresh.model(),
        bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL
    );
    assert!(!fresh.has_catalog());
    assert!(!bedrock::BedrockProvider::has_credentials());
}

#[test]
fn bedrock_explicit_model_is_never_replaced() {
    let routes = vec![route("us.anthropic.claude-opus-6-v1", true)];
    assert_eq!(
        bedrock_promoted_default("anthropic.claude-sonnet-4-20250514-v1:0", &routes),
        None
    );
}
