use super::*;
use serde_json::json;

fn entry(code: &str) -> rayucode_base::rayu::RayuModelEntry {
    rayucode_base::rayu::RayuModelEntry {
        code: code.to_string(),
        label: None,
        description: None,
        context_window: None,
        max_input_tokens: None,
        max_output_tokens: None,
        price_step_tokens: None,
        supports_reasoning: None,
        supports_image: None,
        supports_tools: None,
        credit_multiplier: None,
        discount_percent: None,
        access_mode: None,
        access_status: None,
        requires_policy: None,
        policy_version: None,
        policy_title: None,
        request_url: None,
    }
}

#[test]
fn sanitizes_untrusted_model_ids() {
    assert_eq!(
        sanitize_model_id(" deepseek-v3 "),
        Some("deepseek-v3".into())
    );
    assert_eq!(
        sanitize_model_id("vendor/model:tag@pin+ext"),
        Some("vendor/model:tag@pin+ext".into())
    );
    assert_eq!(sanitize_model_id(""), None);
    assert_eq!(sanitize_model_id("   "), None);
    assert_eq!(sanitize_model_id("evil\u{0}id"), None);
    assert_eq!(sanitize_model_id("evil\nid"), None);
    assert_eq!(sanitize_model_id("bad id with spaces"), None);
    assert_eq!(sanitize_model_id(&"x".repeat(513)), None);
}

#[test]
fn entitlements_separate_usable_from_visible() {
    let mut allowed = entry("rayu-usable");
    allowed.label = Some("Usable Model".into());
    allowed.context_window = Some(200_000);
    allowed.max_input_tokens = Some(180_000);
    allowed.max_output_tokens = Some(64_000);
    allowed.price_step_tokens = Some(100_000);
    allowed.supports_image = Some(true);
    let mut preview = entry("rayu-preview");
    preview.label = Some("rayu-preview".into()); // label == id is dropped
    preview.context_window = Some(0); // bogus window is dropped
    preview.price_step_tokens = Some(0);
    let entitlements = rayucode_base::rayu::RayuEntitlements {
        allowed_models: vec![allowed.clone()],
        hosted_models: Some(vec![allowed, preview]),
        default_subagent_model: Some("rayu-usable".into()),
        subagent_tiers: Some(
            json!({"fast": "rayu-preview", "balanced": "rayu-usable", "capable": "not-in-catalog"}),
        ),
    };
    let models = catalog_from_entitlements(&entitlements);
    assert_eq!(models.len(), 2);
    assert!(models[0].usable);
    assert_eq!(models[0].label.as_deref(), Some("Usable Model"));
    assert_eq!(models[0].context_window, Some(200_000));
    assert_eq!(models[0].max_input_tokens, Some(180_000));
    assert_eq!(models[0].max_output_tokens, Some(64_000));
    assert_eq!(models[0].price_step_tokens, Some(100_000));
    assert_eq!(models[0].supports_image, Some(true));
    assert!(!models[1].usable);
    assert_eq!(models[1].label, None);
    assert_eq!(models[1].context_window, None);
    assert_eq!(models[1].price_step_tokens, None);
    assert_eq!(
        hosted_default_model(&models).as_deref(),
        Some("rayu-usable")
    );

    let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let tiers = parse_subagent_tiers(entitlements.subagent_tiers.as_ref(), &ids);
    assert_eq!(tiers.get("fast").map(String::as_str), Some("rayu-preview"));
    assert_eq!(
        tiers.get("balanced").map(String::as_str),
        Some("rayu-usable")
    );
    assert!(!tiers.contains_key("capable"));
}

#[test]
fn entitlements_without_hosted_models_fall_back_to_allowed() {
    let entitlements = rayucode_base::rayu::RayuEntitlements {
        allowed_models: vec![entry("rayu-only-allowed")],
        hosted_models: None,
        default_subagent_model: None,
        subagent_tiers: None,
    };
    let models = catalog_from_entitlements(&entitlements);
    assert_eq!(models.len(), 1);
    assert!(models[0].usable);
    assert_eq!(
        hosted_default_model(&models).as_deref(),
        Some("rayu-only-allowed")
    );
}

#[test]
fn hosted_default_prefers_usable_then_first_visible() {
    let row = |id: &str, usable: bool| RayuCatalogModel {
        id: id.to_string(),
        label: None,
        description: None,
        context_window: None,
        max_input_tokens: None,
        max_output_tokens: None,
        price_step_tokens: None,
        credit_multiplier: None,
        discount_percent: None,
        supports_reasoning: None,
        supports_image: None,
        supports_tools: None,
        access_mode: None,
        access_status: None,
        requires_policy: None,
        policy_version: None,
        policy_title: None,
        request_url: None,
        usable,
    };
    let preview = row("rayu-preview", false);
    let usable = row("rayu-usable", true);
    // Visible order puts the preview first; the default must still be usable.
    let models = vec![preview.clone(), usable];
    assert_eq!(
        hosted_default_model(&models).as_deref(),
        Some("rayu-usable")
    );
    let visible_only = vec![preview];
    assert_eq!(
        hosted_default_model(&visible_only).as_deref(),
        Some("rayu-preview")
    );
}

#[test]
fn parses_real_gateway_models_schema() {
    let body = r#"{
        "object": "list",
        "data": [
            {"id": "rayu-future-model-9", "object": "model", "owned_by": "rayu",
             "label": "Future Model 9", "description": "Released after this binary",
             "contextWindow": 400000, "maxInputTokens": 272000, "maxOutputTokens": 128000, "priceStepTokens": 200000, "supportsReasoning": true,
             "supportsImage": false, "supportsTools": true},
            {"id": "rayu-flash-mini", "object": "model", "owned_by": "rayu",
             "contextWindow": 131072, "priceStepTokens": null},
            {"id": "rayu-future-model-9", "object": "model", "owned_by": "rayu"},
            {"id": "bad\u0000id"},
            {"object": "model"}
        ],
        "defaultSubagentModel": "rayu-flash-mini",
        "subagentTiers": {"fast": "rayu-flash-mini", "balanced": "rayu-future-model-9", "capable": "rayu-future-model-9"}
    }"#;
    let parsed = parse_gateway_models(body).unwrap();
    let models = parsed.models;
    assert_eq!(
        parse_default_subagent_model(parsed.default_subagent_model.as_deref(), &models).as_deref(),
        Some("rayu-flash-mini")
    );
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "rayu-future-model-9");
    assert_eq!(models[0].label.as_deref(), Some("Future Model 9"));
    assert_eq!(models[0].context_window, Some(400_000));
    assert_eq!(models[0].max_input_tokens, Some(272_000));
    assert_eq!(models[0].max_output_tokens, Some(128_000));
    assert_eq!(models[0].price_step_tokens, Some(200_000));
    assert_eq!(models[1].price_step_tokens, None);
    assert_eq!(models[0].supports_reasoning, Some(true));
    assert_eq!(models[0].supports_image, Some(false));
    assert_eq!(models[0].supports_tools, Some(true));
    assert!(models.iter().all(|model| model.usable));
    // API-key default skips the cheap tier; small-fast picks it.
    assert_eq!(
        api_key_default_model(&models).as_deref(),
        Some("rayu-future-model-9")
    );
    assert_eq!(
        small_fast_model_for(CatalogRoute::ApiKey, &models).as_deref(),
        Some("rayu-flash-mini")
    );
    let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let tiers = parse_subagent_tiers(parsed.subagent_tiers.as_ref(), &ids);
    assert_eq!(tiers.len(), 3);
}

#[test]
fn malformed_gateway_bodies_are_errors_not_empty_catalogs() {
    assert!(parse_gateway_models("not json").is_err());
    assert!(parse_gateway_models(r#"{"object":"list"}"#).is_err());
    assert!(parse_gateway_models(r#"{"data":{"id":"x"}}"#).is_err());
    assert!(parse_gateway_models("[]").is_err());
    assert!(
        parse_gateway_models(r#"{"object":"list","data":[],"defaultSubagentModel":123}"#).is_err()
    );
    // A valid but empty list is a legitimate (if unusual) response.
    let parsed = parse_gateway_models(r#"{"object":"list","data":[]}"#).unwrap();
    assert!(parsed.models.is_empty());
    assert_eq!(parsed.default_subagent_model, None);
}

#[test]
fn default_subagent_model_requires_usable_tool_capable_catalog_member() {
    let mut usable = RayuCatalogModel {
        id: "rayu-future-worker-99".into(),
        label: None,
        description: None,
        context_window: None,
        max_input_tokens: None,
        max_output_tokens: None,
        price_step_tokens: None,
        credit_multiplier: None,
        discount_percent: None,
        supports_reasoning: None,
        supports_image: None,
        supports_tools: Some(true),
        access_mode: None,
        access_status: None,
        requires_policy: None,
        policy_version: None,
        policy_title: None,
        request_url: None,
        usable: true,
    };
    let mut no_tools = usable.clone();
    no_tools.id = "rayu-no-tools".into();
    no_tools.supports_tools = Some(false);
    let mut locked = usable.clone();
    locked.id = "rayu-locked".into();
    locked.usable = false;
    usable.supports_tools = None; // omitted supportsTools still allowed
    let models = vec![usable, no_tools, locked];

    assert_eq!(
        parse_default_subagent_model(Some("rayu-future-worker-99"), &models).as_deref(),
        Some("rayu-future-worker-99")
    );
    assert_eq!(
        parse_default_subagent_model(Some("rayu-no-tools"), &models),
        None
    );
    assert_eq!(
        parse_default_subagent_model(Some("rayu-locked"), &models),
        None
    );
    assert_eq!(
        parse_default_subagent_model(Some("unknown-model"), &models),
        None
    );
    assert_eq!(
        parse_default_subagent_model(Some("bad\u{0}id"), &models),
        None
    );
}

#[test]
fn api_key_defaults_follow_the_cheap_tier_pattern() {
    let models: Vec<RayuCatalogModel> = ["glm-4.5-air", "kimi-k2", "deepseek-v3"]
        .iter()
        .map(|id| RayuCatalogModel {
            id: (*id).to_string(),
            label: None,
            description: None,
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            price_step_tokens: None,
            credit_multiplier: None,
            discount_percent: None,
            supports_reasoning: None,
            supports_image: None,
            supports_tools: None,
            access_mode: None,
            access_status: None,
            requires_policy: None,
            policy_version: None,
            policy_title: None,
            request_url: None,
            usable: true,
        })
        .collect();
    assert_eq!(api_key_default_model(&models).as_deref(), Some("kimi-k2"));
    assert_eq!(
        small_fast_model_for(CatalogRoute::ApiKey, &models).as_deref(),
        Some("glm-4.5-air")
    );
    let all_cheap: Vec<RayuCatalogModel> = models
        .iter()
        .filter(|m| is_small_fast(&m.id))
        .cloned()
        .collect();
    assert_eq!(
        api_key_default_model(&all_cheap).as_deref(),
        Some("glm-4.5-air")
    );
    assert_eq!(
        small_fast_model_for(CatalogRoute::ApiKey, &all_cheap).as_deref(),
        Some("glm-4.5-air")
    );
    assert_eq!(api_key_default_model(&[]), None);
}

#[test]
fn no_hardcoded_fallback_models_are_fabricated() {
    assert!(fallback_models().is_empty());
}

#[test]
fn gateway_models_mark_access_restricted_models_unusable() {
    let body = r#"{
        "object": "list",
        "data": [
            {"id": "rayu-restricted", "accessStatus": "request_required", "requestUrl": "https://rayu.ai/dashboard/models/request/rayu-restricted"},
            {"id": "rayu-policy-gated", "accessStatus": "policy_acceptance_required"},
            {"id": "rayu-open", "accessStatus": "approved"}
        ]
    }"#;
    let parsed = parse_gateway_models(body).unwrap();
    let models = parsed.models;
    assert_eq!(models.len(), 3);
    assert!(!models[0].usable);
    assert!(!models[1].usable);
    assert!(models[2].usable);
}

#[test]
fn discount_percent_validation_and_zero_multiplier_preservation() {
    assert_eq!(optional_discount_percent(None), None);
    assert_eq!(optional_discount_percent(Some(0.0)), None);
    assert_eq!(optional_discount_percent(Some(-10.0)), None);
    assert_eq!(optional_discount_percent(Some(101.0)), None);
    assert_eq!(optional_discount_percent(Some(20.5)), None);
    assert_eq!(optional_discount_percent(Some(f64::NAN)), None);
    assert_eq!(optional_discount_percent(Some(f64::INFINITY)), None);
    assert_eq!(optional_discount_percent(Some(1.0)), Some(1));
    assert_eq!(optional_discount_percent(Some(20.0)), Some(20));
    assert_eq!(optional_discount_percent(Some(100.0)), Some(100));

    let body = r#"{
        "object": "list",
        "data": [
            {"id": "promo-model", "creditMultiplier": 0.8, "discountPercent": 20},
            {"id": "free-model", "creditMultiplier": 0, "discountPercent": 100},
            {"id": "zero-discount", "creditMultiplier": 1.0, "discountPercent": 0},
            {"id": "invalid-discount", "creditMultiplier": 1.0, "discountPercent": 20.5},
            {"id": "missing-discount", "creditMultiplier": 1.0}
        ]
    }"#;
    let parsed = parse_gateway_models(body).unwrap();
    assert_eq!(parsed.models[0].discount_percent, Some(20));
    assert_eq!(parsed.models[0].credit_multiplier, Some(0.8));
    assert_eq!(parsed.models[1].discount_percent, Some(100));
    assert_eq!(parsed.models[1].credit_multiplier, Some(0.0));
    assert_eq!(parsed.models[2].discount_percent, None);
    assert_eq!(parsed.models[3].discount_percent, None);
    assert_eq!(parsed.models[4].discount_percent, None);

    let mut ent = entry("ent-free");
    ent.credit_multiplier = Some(0.0);
    ent.discount_percent = Some(100.0);
    let mut ent_zero = entry("ent-zero");
    ent_zero.credit_multiplier = Some(1.0);
    ent_zero.discount_percent = Some(0.0);
    let entitlements = rayucode_base::rayu::RayuEntitlements {
        allowed_models: vec![ent.clone(), ent_zero.clone()],
        hosted_models: Some(vec![ent, ent_zero]),
        default_subagent_model: None,
        subagent_tiers: None,
    };
    let catalog = catalog_from_entitlements(&entitlements);
    assert_eq!(catalog[0].credit_multiplier, Some(0.0));
    assert_eq!(catalog[0].discount_percent, Some(100));
    assert_eq!(catalog[1].discount_percent, None);

    // Backwards-compatibility: disk JSON without discount_percent still deserializes.
    let legacy_json = r#"{"id":"old-cached","credit_multiplier":1.5,"usable":true}"#;
    let decoded: RayuCatalogModel = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(decoded.discount_percent, None);
    assert_eq!(decoded.credit_multiplier, Some(1.5));
}
