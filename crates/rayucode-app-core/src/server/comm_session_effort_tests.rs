#[test]
fn swarm_spawn_effort_prefers_explicit_then_config_pin_then_inherit() {
    let resolve_swarm_spawn_effort = |explicit, configured| {
        super::super::spawn_policy::resolve_subagent_effort_for_model(
            explicit, None, None, configured, None, None, None,
            rayucode_core::product::Product::Cli,
        )
    };

    // Explicit spawn argument wins over the config pin (#1165).
    assert_eq!(
        resolve_swarm_spawn_effort(Some("low"), Some("medium")),
        Some("low".to_string())
    );
    // A missing or blank spawn argument falls back to `agents.swarm_effort`.
    assert_eq!(
        resolve_swarm_spawn_effort(None, Some("medium")),
        Some("medium".to_string())
    );
    assert_eq!(
        resolve_swarm_spawn_effort(Some("  "), Some(" medium ")),
        Some("medium".to_string())
    );
    // With neither, workers default to low effort.
    assert_eq!(
        resolve_swarm_spawn_effort(None, None),
        Some("low".to_string())
    );
    assert_eq!(
        resolve_swarm_spawn_effort(Some(""), Some("")),
        Some("low".to_string())
    );
}

#[test]
fn subagent_spawn_effort_precedence_and_unsupported_model_default() {
    use super::super::spawn_policy::resolve_subagent_effort_for_model as resolve;
    use rayucode_core::product::Product;

    // DeepSeek ladder lacks xhigh and its route default is medium, not low.
    // An unsupported highest-priority pin (old session value) must fall back to
    // the model default, never a lower global pin and never hardcoded low.
    assert_eq!(
        resolve(None, Some("xhigh"), None, Some("low"), Some("deepseek"), None, Some("deepseek-reasoner"), Product::Desktop),
        Some("medium".to_string())
    );
    // Desktop/VS Code with no pins use the model default (medium on deepseek).
    assert_eq!(
        resolve(None, None, None, None, Some("deepseek"), None, Some("deepseek-reasoner"), Product::Desktop),
        Some("medium".to_string())
    );
    assert_eq!(
        resolve(None, None, None, None, Some("deepseek"), None, Some("deepseek-reasoner"), Product::Vscode),
        Some("medium".to_string())
    );
    // CLI unset keeps legacy low default; known non-effort models on Desktop/VSC
    // return None (never pin low or an unsupported level), while CLI stays legacy.
    assert_eq!(
        resolve(None, None, None, None, Some("deepseek"), None, Some("deepseek-reasoner"), Product::Cli),
        Some("low".to_string())
    );
    assert_eq!(
        resolve(None, None, None, None, Some("anthropic"), None, Some("claude-haiku-4-5"), Product::Desktop),
        None
    );
    assert_eq!(
        resolve(Some("high"), None, None, None, Some("anthropic"), None, Some("claude-haiku-4-5"), Product::Vscode),
        None
    );
    assert_eq!(
        resolve(None, None, None, None, Some("anthropic"), None, Some("claude-haiku-4-5"), Product::Cli),
        Some("low".to_string())
    );
    // Fallback to API method when provider_key is absent (or auto) works.
    assert_eq!(
        resolve(Some("medium"), None, None, None, None, Some("openai-api"), Some("gpt-5-pro"), Product::Desktop).as_deref(),
        Some("high")
    );

    // Full precedence: explicit > chat > persona > global when supported.
    let ds = Some("deepseek");
    let model = Some("deepseek-reasoner");
    assert_eq!(resolve(Some("max"), Some("high"), Some("medium"), Some("low"), ds, None, model, Product::Desktop).as_deref(), Some("max"));
    assert_eq!(resolve(None, Some("high"), Some("medium"), Some("low"), ds, None, model, Product::Desktop).as_deref(), Some("high"));
    assert_eq!(resolve(None, None, Some("medium"), Some("low"), ds, None, model, Product::Desktop).as_deref(), Some("medium"));
    assert_eq!(resolve(None, None, None, Some("low"), ds, None, model, Product::Desktop).as_deref(), Some("low"));

    // gpt-5-pro only supports high: explicit medium falls back to model default high.
    assert_eq!(
        resolve(Some("medium"), None, None, None, Some("openai-api"), None, Some("gpt-5-pro"), Product::Desktop).as_deref(),
        Some("high")
    );
}

#[test]
fn per_call_auto_spawn_mode_defers_to_configured_mode() {
    use super::super::resolve_swarm_spawn_mode;
    use crate::config::SwarmSpawnMode::{Auto, Headless, Inline, Visible};

    // A model passing `auto` must not override an inline config with a
    // visible-terminal attempt (workers opened outside VS Code).
    assert_eq!(resolve_swarm_spawn_mode(Some(Auto), Inline), Inline);
    assert_eq!(resolve_swarm_spawn_mode(Some(Auto), Headless), Headless);
    assert_eq!(resolve_swarm_spawn_mode(None, Inline), Inline);
    // A configured `auto` keeps its visible-then-headless behavior.
    assert_eq!(resolve_swarm_spawn_mode(Some(Auto), Auto), Auto);
    assert_eq!(resolve_swarm_spawn_mode(None, Auto), Auto);
    // Explicit concrete modes still win over config.
    assert_eq!(resolve_swarm_spawn_mode(Some(Visible), Inline), Visible);
    assert_eq!(resolve_swarm_spawn_mode(Some(Headless), Visible), Headless);
    assert_eq!(resolve_swarm_spawn_mode(Some(Inline), Visible), Inline);
}
