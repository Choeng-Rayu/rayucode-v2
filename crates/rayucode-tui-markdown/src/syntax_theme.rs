//! Built-in VS Code Dark+ syntax theme for `syntect`.
//!
//! Constructed directly from `syntect::highlighting` types so no XML plist
//! parser dependency is needed, while preserving full TextMate scope
//! specificity and font styles (italic comments, bold headings).
//!
//! All colors are canonical dark-mode RGB values. In light, daltonized, and
//! ANSI themes, `rayucode-tui-style::adapt_buffer_for_display` automatically
//! flips luminance and guarantees text contrast on the final frame buffer.

use std::str::FromStr;
use std::sync::LazyLock;
use syntect::highlighting::{
    Color as SynColor, FontStyle, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
};

pub(crate) static VSCODE_DARK_PLUS: LazyLock<Theme> = LazyLock::new(build_vscode_dark_plus_theme);

fn rgb(r: u8, g: u8, b: u8) -> SynColor {
    SynColor { r, g, b, a: 255 }
}

fn rule(scope: &str, fg: (u8, u8, u8), font_style: Option<FontStyle>) -> Option<ThemeItem> {
    let Ok(parsed) = ScopeSelectors::from_str(scope) else {
        return None;
    };
    Some(ThemeItem {
        scope: parsed,
        style: StyleModifier {
            foreground: Some(rgb(fg.0, fg.1, fg.2)),
            background: None,
            font_style,
        },
    })
}

fn build_vscode_dark_plus_theme() -> Theme {
    Theme {
        name: Some("VS Code Dark+".to_string()),
        author: Some("Rayu".to_string()),
        settings: ThemeSettings {
            foreground: Some(rgb(212, 212, 212)),
            background: Some(rgb(30, 30, 30)),
            ..ThemeSettings::default()
        },
        scopes: [
            // Comments (#6A9955 italic)
            rule(
                "comment, punctuation.definition.comment",
                (106, 153, 85),
                Some(FontStyle::ITALIC),
            ),
            // Strings (#CE9178)
            rule(
                "string, string.quoted, string.template, meta.embedded.assembly",
                (206, 145, 120),
                None,
            ),
            // Regular expressions (#D16969)
            rule("string.regexp", (209, 105, 105), None),
            // String escape sequences (#D7BA7D)
            rule("constant.character.escape", (215, 186, 125), None),
            // Numbers & numeric units (#B5CEA8)
            rule(
                "constant.numeric, keyword.other.unit",
                (181, 206, 168),
                None,
            ),
            // Language constants: true/false/null/None (#569CD6)
            rule(
                "constant.language, constant.character",
                (86, 156, 214),
                None,
            ),
            // Named constants & enum variants (#4FC1FF)
            rule(
                "variable.other.constant, variable.other.enummember, constant.other",
                (79, 193, 255),
                None,
            ),
            // Control flow keywords (#C586C0)
            rule(
                "keyword.control, keyword.operator.new, keyword.operator.expression, keyword.operator.cast, keyword.operator.sizeof, keyword.operator.alignof, keyword.operator.typeid, keyword.operator.logical.python, punctuation.definition.template-expression",
                (197, 134, 192),
                None,
            ),
            // Declaration & storage keywords (#569CD6)
            rule(
                "keyword, storage, storage.type, storage.modifier",
                (86, 156, 214),
                None,
            ),
            // Operators & punctuation stay crisp neutral (#D4D4D4)
            rule(
                "keyword.operator, punctuation.accessor",
                (212, 212, 212),
                None,
            ),
            // Functions, methods, and macros (#DCDCAA)
            rule(
                "entity.name.function, support.function, variable.function, meta.function-call entity.name.function, entity.name.function.macro, support.macro",
                (220, 220, 170),
                None,
            ),
            // Types, structs, traits, enums, classes, interfaces, namespaces (#4EC9B0)
            rule(
                "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.interface, entity.name.namespace, entity.other.inherited-class, support.type, support.class, storage.type.primitive, storage.type.built-in, meta.type.name",
                (78, 201, 176),
                None,
            ),
            // Lifetimes, preprocessor directives, annotations (#569CD6)
            rule(
                "storage.modifier.lifetime, entity.name.lifetime, meta.preprocessor, entity.name.function.preprocessor",
                (86, 156, 214),
                None,
            ),
            // Variables, parameters, object/JSON/YAML keys, attributes (#9CDCFE)
            rule(
                "variable, variable.parameter, variable.other, meta.object-literal.key, support.type.property-name, entity.other.attribute-name, entity.name.tag.yaml, meta.mapping.key string.quoted, support.type.property-name.json",
                (156, 220, 254),
                None,
            ),
            // Language variables: self, this, super (#569CD6)
            rule("variable.language", (86, 156, 214), None),
            // HTML/XML tags (#569CD6) & tag brackets (#808080)
            rule("entity.name.tag", (86, 156, 214), None),
            rule("punctuation.definition.tag", (128, 128, 128), None),
            // CSS selectors (#D7BA7D) and values (#CE9178)
            rule(
                "entity.other.attribute-name.class.css, entity.other.attribute-name.id.css, entity.name.tag.css",
                (215, 186, 125),
                None,
            ),
            rule(
                "support.constant.property-value, support.constant.font-name, support.constant.color",
                (206, 145, 120),
                None,
            ),
            // Markdown scopes
            rule(
                "markup.heading, entity.name.section",
                (86, 156, 214),
                Some(FontStyle::BOLD),
            ),
            rule("markup.bold", (86, 156, 214), Some(FontStyle::BOLD)),
            rule("markup.italic", (212, 212, 212), Some(FontStyle::ITALIC)),
            rule("markup.raw, markup.inline.raw", (206, 145, 120), None),
            // Diff scopes
            rule("markup.inserted", (181, 206, 168), None),
            rule("markup.deleted", (206, 145, 120), None),
            rule("markup.changed", (86, 156, 214), None),
            // Invalid tokens (#F44747)
            rule("invalid", (244, 71, 71), None),
        ]
        .into_iter()
        .flatten()
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use crate::{highlight_code_lines, highlight_line};
    use ratatui::style::{Color, Modifier};
    use std::collections::HashSet;

    #[test]
    fn vscode_dark_plus_theme_produces_distinct_semantic_colors_and_italic_comments() {
        let code = r#"// greeting comment
pub fn greet(name: &str) -> usize {
    if name.is_empty() {
        return 0;
    }
    let msg = "hello";
    msg.len()
}"#;
        let highlighted = highlight_code_lines(code, Some("rs"));
        assert_eq!(highlighted.len(), 8);

        // Line 0: single-line comment must be green and italic.
        let comment_span = highlighted[0]
            .iter()
            .find(|s| s.content.contains("greeting"))
            .expect("comment span");
        assert!(
            comment_span.style.add_modifier.contains(Modifier::ITALIC),
            "comments should be italic: {:?}",
            comment_span.style
        );
        assert_eq!(comment_span.style.fg, Some(Color::Rgb(106, 153, 85)));

        // Line 1: single-line comment MUST NOT bleed into `pub fn greet(...)`.
        let fn_span = highlighted[1]
            .iter()
            .find(|s| s.content.contains("fn"))
            .expect("fn span");
        assert!(
            !fn_span.style.add_modifier.contains(Modifier::ITALIC),
            "single-line comment leaked italic onto next line!"
        );
        assert_ne!(
            fn_span.style.fg,
            Some(Color::Rgb(106, 153, 85)),
            "single-line comment leaked comment color onto next line!"
        );

        // Collect distinct foreground colors across the snippet — VS Code Dark+
        // should paint at least 5 distinct semantic hues (comments, keywords,
        // control keywords, functions, strings, numbers).
        let colors: HashSet<Color> = highlighted
            .iter()
            .flatten()
            .filter_map(|s| s.style.fg)
            .collect();
        assert!(
            colors.len() >= 5,
            "expected >= 5 distinct VS Code syntax colors, got {colors:?}"
        );
    }

    #[test]
    fn multiline_block_comment_persists_across_lines() {
        let code = "/* start\n   middle\n*/\nlet x = 42;";
        let highlighted = highlight_code_lines(code, Some("rs"));
        assert_eq!(highlighted.len(), 4);

        let middle = highlighted[1]
            .iter()
            .find(|s| s.content.contains("middle"))
            .expect("middle span");
        assert_eq!(middle.style.fg, Some(Color::Rgb(106, 153, 85)));
        assert!(middle.style.add_modifier.contains(Modifier::ITALIC));

        let num = highlighted[3]
            .iter()
            .find(|s| s.content.contains("42"))
            .expect("number span");
        assert_eq!(num.style.fg, Some(Color::Rgb(181, 206, 168)));
    }

    #[test]
    fn language_aliases_highlight_without_monochrome_fallback() {
        let cases: &[(&str, &str)] = &[
            ("ts", "export const count = 42; // hi"),
            ("tsx", "const el = \"hello\"; return 1;"),
            ("jsx", "function App() { return \"ok\"; }"),
            ("toml", "name = \"rayu\" # pkg"),
            ("sh", "if [ -f foo ]; then echo \"ok\"; fi"),
            ("zsh", "export PATH=\"/usr/bin\""),
            ("yaml", "enabled: true"),
            ("json", "{\"name\": \"rayu\", \"count\": 2}"),
            ("rs", "pub fn main() { let x = \"hi\"; }"),
            ("py", "def run(x): return \"ok\" if x else 0"),
            ("go", "func main() { x := 42 }"),
            ("scss", ".btn { color: #ff0000; }"),
            ("svelte", "<div class=\"card\">hi</div>"),
        ];
        for &(lang, sample) in cases {
            let spans = highlight_line(sample, Some(lang));
            let colors: HashSet<Color> = spans.iter().filter_map(|s| s.style.fg).collect();
            assert!(
                colors.len() >= 2,
                "language `{lang}` fell back to monochrome spans: {spans:?}"
            );
        }
    }
}
