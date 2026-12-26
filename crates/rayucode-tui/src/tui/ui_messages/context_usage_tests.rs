use super::*;
use crate::context_usage::{AutoCompact, ContextItem};

fn part(id: PartId, tokens: u64, items: &[(&str, u64)]) -> ContextPart {
    ContextPart {
        id,
        label: id.label().into(),
        tokens,
        items: items
            .iter()
            .map(|(name, tokens)| ContextItem {
                name: name.to_string(),
                tokens: *tokens,
            })
            .collect(),
    }
}

fn sample() -> ContextUsage {
    ContextUsage {
        model: "claude-opus-5.5".into(),
        window: 1_000_000,
        used: 187_400,
        measured: true,
        auto_compact: Some(AutoCompact {
            at: 400_000,
            automatic: 400_000,
            ..Default::default()
        }),
        parts: vec![
            part(
                PartId::Messages,
                96_300,
                &[
                    ("bash results", 71_200),
                    ("AI answers", 19_600),
                    ("Your messages", 5_500),
                ],
            ),
            part(
                PartId::Files,
                41_200,
                &[("src/app.rs", 30_000), ("README.md", 11_200)],
            ),
            part(
                PartId::BuiltInTools,
                15_800,
                &[("bash", 9_000), ("read", 6_800)],
            ),
            part(PartId::McpTools, 12_400, &[("github", 12_400)]),
            part(PartId::Skills, 9_100, &[("pdf", 9_100)]),
            part(
                PartId::SystemPrompt,
                8_000,
                &[("Rayu's instructions", 8_000)],
            ),
            part(PartId::InstructionFiles, 4_600, &[("RAYU.md", 4_600)]),
        ],
        compactable: 112_000,
        tip: Some(
            "/compact would free about 112k. It turns older messages into a short summary.".into(),
        ),
    }
}

fn card(usage: ContextUsage, all: bool, width: u16) -> Vec<Line<'static>> {
    let content = serde_json::to_string(&ContextCard { usage, all }).unwrap();
    let lines = render_context_message(
        &DisplayMessage::context(content),
        width,
        crate::config::DiffDisplayMode::Off,
    );
    for line in &lines {
        assert!(line.width() <= usize::from(width), "{width}: {line}");
    }
    lines
}

fn text(lines: &[Line<'_>]) -> String {
    let lines: Vec<_> = lines.iter().map(|line| line.to_string()).collect();
    lines.join("\n")
}

fn count(lines: &[Line<'_>], mark: &str) -> usize {
    text(lines).matches(mark).count()
}

#[test]
fn a_wide_card_has_a_map_next_to_the_list() {
    let lines = card(sample(), false, 110);
    let all = text(&lines);
    assert!(
        all.starts_with("Context · Claude Opus 5.5\n187k of 1M tokens · 19% used"),
        "{all}"
    );
    let first = lines[3].to_string();
    assert!(
        first.starts_with("■ ■ ■") && first.contains("■ Messages"),
        "{first}"
    );
    assert!(first.ends_with("96.3k   9.6%"), "{first}");
    // 200 cells of 5,000 tokens: 37 are used. Each entry of the list has one
    // more mark, and the diamond takes the place of a free cell.
    assert_eq!(count(&lines, USED), 37 + 7);
    assert_eq!(count(&lines, FREE), 200 - 37 - 1 + 1);
    assert_eq!(count(&lines, AUTO_COMPACT), 2);
    // At 40%: the first cell of the fifth row.
    assert!(lines[7].to_string().starts_with("◆ □"), "{}", lines[7]);
    let all = all.split_whitespace().collect::<Vec<_>>().join(" ");
    for expected in [
        "□ Free space 813k 81.3%",
        "◆ Auto-compact at 400k 40.0%",
        "Messages bash results 71.2k · AI answers 19.6k · Your messages 5.5k",
        "MCP tools github 12.4k",
        "Tip /compact would free about 112k. It turns older messages into a short summary.",
        "/context all · /compact",
    ] {
        assert!(all.contains(expected), "{expected:?} in\n{all}");
    }
    // The built-in tools are the same for everybody. Only `all` lists them.
    assert!(!all.contains("bash 9k"));
}

#[test]
fn every_part_keeps_its_own_colour() {
    let lines = card(sample(), false, 110);
    let marks = |line: &Line<'_>| -> Vec<_> {
        let marks = line.spans.iter().filter(|span| span.content == USED);
        marks.map(|span| span.style.fg).collect()
    };
    let messages = Some(color_of(PartId::Messages));
    let first = marks(&lines[3]);
    assert_eq!(first[..19], vec![messages; 19]);
    assert_eq!(
        first.last(),
        Some(&messages),
        "the list uses the same colour"
    );
    let mut colours: Vec<_> = PartId::ALL.map(|id| format!("{:?}", color_of(id))).into();
    colours.sort();
    colours.dedup();
    assert_eq!(colours.len(), PartId::ALL.len());
}

#[test]
fn it_fits_into_any_window() {
    for width in 10..=140 {
        for all in [false, true] {
            card(sample(), all, width);
        }
    }
    let narrow = text(&card(sample(), false, 50));
    assert!(
        narrow.contains("■ Messages                    96.3k   9.6%"),
        "{narrow}"
    );
}

#[test]
fn all_lists_everything_in_the_context() {
    let all = text(&card(sample(), true, 110));
    for expected in ["Built-in tools\n", "       9k  bash", "    30k  src/app.rs"] {
        assert!(all.contains(expected), "{expected:?} in\n{all}");
    }
    assert!(!all.contains("/context all"));
}

#[test]
fn full_and_empty_contexts_are_drawn_too() {
    let mut full = sample();
    full.window = 100_000;
    let lines = card(full, false, 110);
    assert!(text(&lines).contains("187% used"));
    // Nothing is free any more, and compacting should have started long ago.
    assert_eq!(count(&lines, FREE), 1);
    card(ContextUsage::default(), false, 110);
    let broken = DisplayMessage::context("{");
    let lines = render_context_message(&broken, 80, crate::config::DiffDisplayMode::Off);
    assert!(lines[0].to_string().contains("could not be shown"));
}

#[test]
fn long_names_lose_their_middle() {
    assert_eq!(fit_text("src/very/long/path/app.rs", 15), "src/ver…/app.rs");
    assert_eq!(fit_text("short", 15), "short");
    let khmer = fit_text("ឯកសារដែលវែងណាស់ក្នុងគម្រោង.md", 12);
    assert!(khmer.width() <= 12 && khmer.ends_with(".md"), "{khmer}");
}
