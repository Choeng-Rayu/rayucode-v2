use super::*;
use crate::config::Config;

const OPUS: &str = "claude-opus-5-5";
const HAIKU: &str = "claude-haiku-4-5";

struct Home(
    Option<std::ffi::OsString>,
    #[expect(dead_code)] tempfile::TempDir,
);

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let before = std::env::var_os("RAYU_HOME");
        crate::env::set_var("RAYU_HOME", dir.path());
        Config::invalidate_cache();
        Self(before, dir)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        match &self.0 {
            Some(home) => crate::env::set_var("RAYU_HOME", home),
            None => crate::env::remove_var("RAYU_HOME"),
        }
        Config::invalidate_cache();
    }
}

/// Without a limit of the user, the whole window can be used.
fn size_of(cfg: &CompactionConfig, model: Option<&str>, window: usize) -> usize {
    let step = model.and_then(|model| price_step(model, window, None));
    auto_compact_at(cfg, model, step, window)
}

#[test]
fn every_window_gets_its_own_automatic_size() {
    let cfg = CompactionConfig::default();
    for (window, size) in [
        (1_000_000, 400_000),
        (500_000, 400_000),
        (400_000, 320_000),
        (200_000, 160_000),
        (128_000, 102_400),
    ] {
        assert_eq!(size_of(&cfg, Some(OPUS), window), size, "{window}");
        assert_eq!(size_of(&cfg, None, window), size, "{window}");
    }
}

#[test]
fn the_automatic_size_stays_below_a_price_step() {
    let mut cfg = CompactionConfig::default();
    let sizes = |cfg: &CompactionConfig| {
        [
            ("gpt-6.3-astra", 1_050_000),
            ("gpt-5.4", 1_050_000),
            ("openai/GPT-6-luna@route", 1_050_000),
            ("gemini-3.1-pro-preview", 1_048_576),
            ("grok-4.6", 500_000),
            // The names that Rayu's own catalog uses.
            ("claude-haiku-5.5", 1_000_000),
            ("us.anthropic.claude-haiku-5-5", 1_000_000),
            ("us.openai.gpt-6.2-sol", 1_000_000),
        ]
        .map(|(model, window)| size_of(cfg, Some(model), window))
    };
    assert_eq!(
        sizes(&cfg),
        [
            245_000, 245_000, 245_000, 180_000, 180_000, 90_000, 90_000, 245_000
        ]
    );
    // No price step, or a window that ends before it.
    for (model, window, size) in [
        ("claude-opus-5.5", 1_000_000, 400_000),
        ("us.anthropic.claude-sonnet-4-6", 1_000_000, 400_000),
        ("claude-fable-5-2", 1_000_000, 400_000),
        ("glm-5.4", 1_000_000, 400_000),
        ("kimi-k3.1-pro", 1_000_000, 400_000),
        ("qwen4-max", 983_000, 400_000),
        ("minimax-m3", 1_000_000, 400_000),
        ("gemini-4-carbon", 1_048_576, 400_000),
        ("gemini-3.8-flash", 1_048_576, 400_000),
        ("deepseek-v4-pro", 1_048_576, 400_000),
        ("gpt-5.4-mini", 400_000, 320_000),
        ("gpt-5.2", 400_000, 320_000),
        ("gpt-oss-120b", 128_000, 102_400),
        ("gpt-", 1_000_000, 400_000),
        ("gpt-6.3-astra", 272_000, 217_600),
    ] {
        assert_eq!(size_of(&cfg, Some(model), window), size, "{model}");
    }
    // The price depends on the model, also if the user allows less of its window.
    let step = price_step("gpt-6.3-astra", 1_000_000, None);
    let allowed = |budget| auto_compact_at(&cfg, Some("gpt-6.3-astra"), step, budget);
    assert_eq!([500_000, 300_000].map(allowed), [245_000, 240_000]);
    // A limit that the user set for all models, or for this one, wins.
    cfg.reactive_threshold_tokens = 350_000;
    assert_eq!(sizes(&cfg)[0], 350_000);
    cfg = CompactionConfig::default();
    cfg.models.insert("gpt-6.3-astra".into(), 600_000);
    assert_eq!(sizes(&cfg)[..2], [600_000, 245_000]);
}

/// The table is only for a gateway that does not send the number yet.
#[test]
fn the_model_list_decides_from_when_on_a_model_costs_more() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let automatic = |model, window, listed| {
        let mut manager = CompactionManager::new();
        manager.set_listed_model(model, window, listed);
        let auto = manager.auto_compact();
        assert_eq!(auto.at, auto.automatic);
        (auto.at, auto.price_step)
    };
    // A model that nobody knew when this version was made.
    let new = |listed| automatic("nova-9", 1_000_000, listed);
    assert_eq!(new(None), (400_000, None));
    assert_eq!(new(Some(272_000)), (245_000, Some(272_000)));
    assert_eq!(new(Some(128_000)), (115_000, Some(128_000)));
    // It costs more only above 400k, or never.
    assert_eq!(new(Some(512_000)), (400_000, Some(512_000)));
    assert_eq!(new(Some(2_000_000)), (400_000, None));
    // The instructions and tools alone would nearly fill it.
    assert_eq!(new(Some(32_000)), (400_000, None));
    // It also corrects what is in the table.
    let gpt = |listed| automatic("gpt-6.3-astra", 1_000_000, listed);
    assert_eq!(gpt(None), (245_000, Some(272_000)));
    assert_eq!(gpt(Some(200_000)), (180_000, Some(200_000)));
    assert_eq!(gpt(Some(1_000_000)), (400_000, None));
    assert_eq!(automatic("nova-9", 272_000, Some(272_000)), (217_600, None));
}

#[test]
fn a_chosen_size_only_counts_for_its_model() {
    let mut cfg = CompactionConfig::default();
    cfg.models.insert(OPUS.into(), 700_000);
    let at = |model, window| size_of(&cfg, Some(model), window);
    assert_eq!(at(OPUS, 1_000_000), 700_000);
    assert_eq!(at("Claude-Opus-5-5@another-route", 1_000_000), 700_000);
    assert_eq!(at("claude-opus-5.5", 1_000_000), 400_000);
    assert_eq!(at(HAIKU, 200_000), 160_000);
    // There is always some room left to write the summary, and from 90% on tools
    // would hold back their results.
    assert_eq!(at(OPUS, 200_000), 170_000);
}

#[test]
fn sizes_can_be_written_the_way_people_write_them() {
    let tokens = |text| parse_auto_compact(text, 1_000_000);
    for (text, size) in [
        ("300k", 300_000),
        ("300K ", 300_000),
        ("300", 300_000),
        ("0.5m", 500_000),
        ("1M", 1_000_000),
        ("250000", 250_000),
        ("250,000", 250_000),
        ("250_000", 250_000),
        ("50%", 500_000),
    ] {
        assert_eq!(tokens(text), Ok(AutoCompactChoice::Tokens(size)), "{text}");
    }
    for text in ["auto", "Automatic", "default", "reset"] {
        assert_eq!(tokens(text), Ok(AutoCompactChoice::Automatic), "{text}");
    }
    for text in ["", "k", "big", "-300k", "0", "nan", "infk"] {
        assert!(
            tokens(text).is_err_and(|e| e.contains("is not a size")),
            "{text}"
        );
    }
    assert!(tokens("20k").is_err_and(|e| e.contains("20,000 tokens is too small")));
    assert!(parse_auto_compact("10%", 200_000).is_err());
}

#[tokio::test]
async fn compact_works_at_any_size_if_it_gains_something() {
    let _lock = crate::storage::lock_test_env();
    let chat = |old_tokens: usize| -> Vec<Message> {
        let old = (0..10).map(|_| Message::user(&"word".repeat(old_tokens / 10)));
        old.chain((0..10).map(|_| Message::user("new"))).collect()
    };
    let compact = |messages: Vec<Message>| {
        let mut manager = CompactionManager::new();
        manager.seed_restored_messages_with(&messages);
        manager.set_model(OPUS, 1_000_000);
        manager.force_compact_with(
            &messages,
            Arc::new(crate::compaction::tests::MockSummaryProvider),
        )
    };
    // 2% of a big window can be a lot of text.
    assert_eq!(compact(chat(20_000)), Ok(()));
    let refused = compact(chat(1_000)).unwrap_err();
    assert!(
        refused.contains("nothing to gain yet") && refused.contains("only 1,000 tokens"),
        "{refused}"
    );
}

#[test]
fn only_sizes_that_fit_are_offered() {
    assert_eq!(sizes_to_offer(128_000), [100_000]);
    assert_eq!(sizes_to_offer(200_000), [100_000]);
    assert_eq!(sizes_to_offer(1_000_000).last(), Some(&800_000));
    assert!(sizes_to_offer(32_000).is_empty());
}

#[test]
fn a_new_size_works_in_open_chats_and_follows_the_model() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut manager = CompactionManager::new();
    manager.set_mode(crate::config::CompactionMode::Reactive);
    manager.set_model(OPUS, 1_000_000);
    assert_eq!(manager.auto_compact_at(), 400_000);

    let messages: Vec<_> = (0..20).map(|_| Message::user("x")).collect();
    messages.iter().for_each(|_| manager.notify_message_added());
    manager.update_observed_input_tokens(250_000);
    assert!(!manager.should_compact_with(&messages));

    Config::set_model_auto_compact(OPUS, Some(250_000)).unwrap();
    manager.refresh_limits();
    assert_eq!(manager.auto_compact_at(), 250_000);
    assert!(manager.should_compact_with(&messages));

    // Another model has its own limit, and the chat keeps its size.
    manager.set_model("claude-sonnet-5-6", 1_000_000);
    assert_eq!(manager.auto_compact_at(), 400_000);
    assert!(!manager.should_compact_with(&messages));
    manager.set_model(HAIKU, 200_000);
    assert_eq!(manager.auto_compact_at(), 160_000);
    assert!(manager.should_compact_with(&messages));
    manager.set_model(OPUS, 1_000_000);
    assert_eq!(manager.auto_compact_at(), 250_000);

    // The modes that look ahead never start later than the chosen size.
    manager.set_mode(crate::config::CompactionMode::Proactive);
    assert!(manager.should_compact_with(&messages));
    manager.set_mode(crate::config::CompactionMode::Reactive);

    Config::set_model_auto_compact(OPUS, None).unwrap();
    manager.refresh_limits();
    assert_eq!(manager.auto_compact_at(), 400_000);
    assert!(Config::load().compaction.models.is_empty());
}

#[test]
fn a_size_for_one_model_keeps_the_other_settings() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let mut cfg = Config::default();
    cfg.compaction.max_context_tokens = 900_000;
    cfg.save().unwrap();
    Config::set_model_auto_compact(OPUS, Some(600_000)).unwrap();
    Config::set_model_auto_compact("GPT-6.3-Astra", Some(300_000)).unwrap();
    let saved = Config::load().compaction;
    assert_eq!(saved.max_context_tokens, 900_000);
    assert_eq!(saved.models.get(OPUS), Some(&600_000));
    assert_eq!(saved.models.get("gpt-6.3-astra"), Some(&300_000));
    assert!(Config::set_model_auto_compact("  ", Some(1)).is_err());
}

/// Instructions and tools alone can reach a small limit. Then a summary with
/// every request would cost a lot and free nothing.
#[tokio::test]
async fn nothing_is_summarized_when_that_would_free_hardly_anything() {
    let _lock = crate::storage::lock_test_env();
    let _home = Home::new();
    let start = |older: usize| {
        let mut messages = vec![Message::user(&"x".repeat(older)); 4];
        messages.extend(vec![Message::user("short"); 10]);
        let mut manager = CompactionManager::new();
        manager.set_mode(crate::config::CompactionMode::Reactive);
        manager.set_model(OPUS, 1_000_000);
        messages
            .iter()
            .for_each(|m| manager.notify_message_added_with(m));
        manager.update_observed_input_tokens(450_000);
        manager.maybe_start_compaction_with(
            &messages,
            Arc::new(crate::compaction::tests::MockSummaryProvider),
        );
        manager.is_compacting()
    };
    assert!(!start(100));
    assert!(start(10_000));
}
