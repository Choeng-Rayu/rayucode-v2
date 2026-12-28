use super::*;

#[test]
fn query_profile_filters_stop_words_and_requires_actionable_terms() {
    let empty = SessionSearchQueryProfile::new("the and of");
    assert!(!empty.is_actionable());

    let query = SessionSearchQueryProfile::new("AirPods reconnect bluetooth bluetooth");
    assert_eq!(query.terms, vec!["airpods", "reconnect", "bluetooth"]);
    assert_eq!(query.min_term_matches, 2);
    assert!(query.is_actionable());
}

#[test]
fn score_text_match_handles_token_overlap_without_exact_phrase() {
    let query = SessionSearchQueryProfile::new("airpods reconnect bluetooth");
    let score = score_session_search_text_match(
        "Try reconnecting your AirPods after the Bluetooth audio drops.",
        &query,
    )
    .expect("token overlap should match");

    assert!(!score.exact_match);
    assert!(score.matched_terms.contains(&"airpods".to_string()));
    assert!(score.snippet.to_lowercase().contains("airpods"));
}

#[test]
fn a_long_file_matches_like_the_same_text_in_memory() {
    // The words lie on both sides of the border between two pieces.
    for (words, query) in [
        ("Project NEEDLE", "project needle"),
        ("needle ... Project", "project needle"),
        ("សាកល្បង Größe", "សាកល្បង größe"),
        ("nothing", "project needle"),
    ] {
        let query = SessionSearchQueryProfile::new(query);
        for before in (256 * 1024 - 40..256 * 1024 + 80).step_by(7) {
            let text = format!("{}{words} end", ".".repeat(before));
            assert_eq!(
                session_search_reader_matches_query(text.as_bytes(), &query).unwrap(),
                session_search_raw_matches_query(text.as_bytes(), &query),
                "{words} after {before} bytes"
            );
        }
    }
}

#[test]
fn raw_and_path_matching_are_case_insensitive() {
    let query = SessionSearchQueryProfile::new("Project Needle");
    assert!(session_search_raw_matches_query(
        b"logs mention project needle here",
        &query
    ));
    assert!(session_search_path_matches_query(
        "/TMP/PROJECT/NEEDLE.json",
        &query
    ));
}

#[test]
fn contains_case_insensitive_bytes_matches_naive_reference() {
    fn naive(haystack: &[u8], needle_lower: &[u8]) -> bool {
        if needle_lower.is_empty() {
            return true;
        }
        haystack
            .windows(needle_lower.len())
            .any(|window| window.eq_ignore_ascii_case(needle_lower))
    }

    let haystacks: &[&[u8]] = &[
        b"",
        b"a",
        b"A",
        b"needle",
        b"NEEDLE",
        b"NeEdLe",
        b"xxneedle",
        b"needlexx",
        b"xxNEEDLExx",
        b"nee",
        b"neenee needle",
        b"nnnnnnnnnn",
        b"9needle9",
        b"\xff\xfeNEEDLE\xff",
        b"the ne edle is split",
        b"ends with nee",
        b"NEEDLNEEDLE",
    ];
    let needles: &[&[u8]] = &[b"", b"n", b"needle", b"9", b"\xff", b"ee", b"edle"];

    for haystack in haystacks {
        for needle in needles {
            assert_eq!(
                contains_case_insensitive_bytes(haystack, needle),
                naive(haystack, needle),
                "mismatch for haystack={haystack:?} needle={needle:?}"
            );
        }
    }
}

#[test]
fn working_dir_match_is_case_insensitive_and_prefix_based() {
    assert!(session_search_working_dir_matches(
        "/tmp/Project/Subdir",
        "/TMP/project"
    ));
    assert!(session_search_working_dir_matches(
        "/workspace/rayucode",
        "rayucode"
    ));
    assert!(!session_search_working_dir_matches(
        "/workspace/rayucode",
        "/workspace/other"
    ));
}

#[test]
fn snippet_respects_utf8_boundaries() {
    let query = SessionSearchQueryProfile::new("needle");
    let text = "αβγ before needle after δεζ";
    let snippet = extract_session_search_snippet(text, text.find("needle"), &query, 12);
    assert!(snippet.contains("needle"));
}

#[test]
fn formatting_helpers_are_stable() {
    assert_eq!(session_search_truncate_title_text("  abcdef  ", 4), "abc…");
    assert!(session_search_field_filter_matches(
        Some("Claude Sonnet"),
        Some("sonnet")
    ));
    assert!(!session_search_field_filter_matches(None, Some("sonnet")));
    assert_eq!(
        session_search_format_matched_terms(&["alpha".to_string(), "beta".to_string()]),
        "matched terms `alpha`, `beta`"
    );

    let fenced = session_search_markdown_code_block("contains ``` fence");
    assert!(fenced.starts_with("````text\n"));
    assert!(fenced.ends_with("\n````"));
}
