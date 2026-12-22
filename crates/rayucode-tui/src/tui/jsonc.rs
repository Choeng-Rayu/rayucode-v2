//! Small changes to settings files in JSON with comments.
//!
//! People edit the settings of their editor or terminal by hand, so everything
//! around a change stays as it is, with its comments and spacing.
use std::ops::Range;

/// A value and where it stands in the text.
struct Value {
    range: Range<usize>,
    kind: Kind,
}

enum Kind {
    Object(Vec<(String, Value)>),
    Array(Vec<Value>),
    Text(String),
    Other,
}

impl Value {
    /// The member called `name`. In a list, the item whose "guid" that is.
    fn child(&self, name: &str) -> Option<&Value> {
        match &self.kind {
            // As in the programs that read these files, the last one counts.
            Kind::Object(members) => members.iter().rfind(|(key, _)| key == name).map(|m| &m.1),
            Kind::Array(items) => items.iter().find(|item| {
                item.child("guid")
                    .and_then(Value::text)
                    .is_some_and(|guid| guid.eq_ignore_ascii_case(name))
            }),
            _ => None,
        }
    }

    fn text(&self) -> Option<&str> {
        match &self.kind {
            Kind::Text(text) => Some(text),
            _ => None,
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn skip_space(&mut self) {
        loop {
            let rest = &self.text[self.at..];
            let trimmed =
                rest.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
            self.at += rest.len() - trimmed.len();
            let comment = if trimmed.starts_with("//") {
                trimmed.find('\n')
            } else if trimmed.starts_with("/*") {
                trimmed.find("*/").map(|end| end + 2)
            } else {
                return;
            };
            self.at += comment.unwrap_or(trimmed.len());
        }
    }

    fn string(&mut self) -> Option<String> {
        let start = self.at;
        let mut escaped = false;
        for (offset, ch) in self.text[start..].char_indices().skip(1) {
            match ch {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => {
                    self.at = start + offset + 1;
                    return serde_json::from_str(&self.text[start..self.at]).ok();
                }
                _ => {}
            }
        }
        None
    }

    /// The items between two brackets, `None` if one of them is broken.
    fn items<T>(
        &mut self,
        end: char,
        mut item: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        let mut out = Vec::new();
        self.at += 1;
        loop {
            self.skip_space();
            match self.peek()? {
                ch if ch == end => {
                    self.at += 1;
                    return Some(out);
                }
                ',' => self.at += 1,
                _ => out.push(item(self)?),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        self.skip_space();
        let start = self.at;
        let kind = match self.peek()? {
            '{' | '[' if depth == 0 => return None,
            '{' => Kind::Object(self.items('}', |parser| {
                let name = (parser.peek() == Some('"')).then(|| parser.string())??;
                parser.skip_space();
                (parser.peek() == Some(':')).then_some(())?;
                parser.at += 1;
                Some((name, parser.value(depth - 1)?))
            })?),
            '[' => Kind::Array(self.items(']', |parser| parser.value(depth - 1))?),
            '"' => Kind::Text(self.string()?),
            _ => {
                let rest = &self.text[start..];
                let end = |ch: char| ch.is_whitespace() || ",]}/".contains(ch);
                self.at += rest.find(end).unwrap_or(rest.len());
                serde_json::from_str::<serde_json::Value>(&self.text[start..self.at]).ok()?;
                Kind::Other
            }
        };
        Some(Value {
            range: start..self.at,
            kind,
        })
    }
}

/// The whole file, which has to be one object. An empty file counts as `{}`.
fn parse(text: &str) -> Option<Value> {
    let mut parser = Parser { text, at: 0 };
    let value = parser.value(64)?;
    parser.skip_space();
    (parser.at == text.len() && matches!(value.kind, Kind::Object(_))).then_some(value)
}

/// The string at `path`.
pub(super) fn string(text: &str, path: &[&str]) -> Option<String> {
    let root = parse(text)?;
    path.iter()
        .try_fold(&root, |value, name| value.child(name))?
        .text()
        .map(String::from)
}

/// `text` with the string at `path` set to `new`, or `None` if it is not valid or
/// has something else in that place.
pub(super) fn with_string(text: &str, path: &[&str], new: &str) -> Option<String> {
    let text = if text.trim().is_empty() { "{}" } else { text };
    let root = parse(text)?;
    let new = serde_json::to_string(new).ok()?;
    let mut value = &root;
    for (depth, name) in path.iter().enumerate() {
        if let Some(child) = value.child(name) {
            value = child;
            continue;
        }
        let Kind::Object(members) = &value.kind else {
            return None;
        };
        let member = path[depth + 1..]
            .iter()
            .rev()
            .try_fold(new, |inner, name| {
                Some(format!(
                    "{{ {}: {inner} }}",
                    serde_json::to_string(name).ok()?
                ))
            })?;
        let member = format!("{}: {member}", serde_json::to_string(name).ok()?);
        return Some(insert(
            text,
            value.range.start + 1,
            members.is_empty(),
            &member,
        ));
    }
    value.text()?;
    let mut out = text.to_string();
    out.replace_range(value.range.clone(), &new);
    Some(out)
}

/// Put `member` first into the object that opens right before `at`.
fn insert(text: &str, at: usize, empty: bool, member: &str) -> String {
    let (before, after) = text.split_at(at);
    let line = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let indent_of = |line: &str| line[..line.len() - line.trim_start().len()].to_string();
    let outer = indent_of(before.lines().last().unwrap_or_default());
    if empty {
        return format!(
            "{before}{line}{outer}    {member}{line}{outer}{}",
            after.trim_start()
        );
    }
    // The next member is on this line, or on the next one that is not blank.
    match after.split_once('\n') {
        Some((rest, below)) if rest.trim().is_empty() => {
            let next = below.lines().find(|line| !line.trim().is_empty());
            let indent = next.map_or(format!("{outer}    "), indent_of);
            format!("{before}{line}{indent}{member},{line}{below}")
        }
        _ => format!("{before}{member}, {}", after.trim_start()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[&str] = &["terminal.integrated.fontFamily"];

    #[test]
    fn only_the_value_changes() {
        let text = "{\n  // my \"font\": {\n  \"a\": [1, {\"b\": null}],\n  \
                    \"terminal.integrated.fontFamily\": \"Menlo\", /* } */\n  \"z\": true,\n}\n";
        assert_eq!(string(text, KEY).as_deref(), Some("Menlo"));
        let new = with_string(text, KEY, "Menlo, 'Rayu Khmer'").unwrap();
        assert_eq!(new, text.replace("\"Menlo\"", "\"Menlo, 'Rayu Khmer'\""));
    }

    #[test]
    fn a_missing_setting_is_added_in_the_style_of_the_file() {
        for (text, expected) in [
            ("", "{\n    \"terminal.integrated.fontFamily\": \"X\"\n}"),
            (
                "{}\n",
                "{\n    \"terminal.integrated.fontFamily\": \"X\"\n}\n",
            ),
            (
                "{\n  \"a\": 1\n}\n",
                "{\n  \"terminal.integrated.fontFamily\": \"X\",\n  \"a\": 1\n}\n",
            ),
            (
                "{\r\n\t\"a\": 1\r\n}",
                "{\r\n\t\"terminal.integrated.fontFamily\": \"X\",\r\n\t\"a\": 1\r\n}",
            ),
            (
                "{\"a\": 1}",
                "{\"terminal.integrated.fontFamily\": \"X\", \"a\": 1}",
            ),
        ] {
            let new = with_string(text, KEY, "X").unwrap();
            assert_eq!(new, expected);
            assert_eq!(string(&new, KEY).as_deref(), Some("X"));
        }
    }

    #[test]
    fn finds_settings_deep_inside() {
        let text = "{\n    \"profiles\":\n    {\n        \"defaults\": {},\n        \"list\":\n        [\n            {\n                \"guid\": \"{AB-1}\",\n                \"font\": { \"face\": \"Fira Code\" }\n            }\n        ]\n    }\n}\n";
        let face = &["profiles", "list", "{ab-1}", "font", "face"];
        assert_eq!(string(text, face).as_deref(), Some("Fira Code"));
        assert_eq!(
            string(text, &["profiles", "list", "{no}", "font", "face"]),
            None
        );
        let defaults = &["profiles", "defaults", "font", "face"];
        let new = with_string(text, defaults, "A, B").unwrap();
        assert_eq!(string(&new, defaults).as_deref(), Some("A, B"));
        assert!(
            new.contains(
                "\"defaults\": {\n            \"font\": { \"face\": \"A, B\" }\n        },"
            )
        );
        assert_eq!(string(&new, face).as_deref(), Some("Fira Code"));
    }

    #[test]
    fn broken_or_unexpected_files_are_left_alone() {
        for text in [
            "[]",
            "{",
            "{\"a\" 1}",
            "{\"a\": tru}",
            "{} x",
            "{\"terminal.integrated.fontFamily\": 1}",
            "\"text\"",
            "{\"a\": \"no end}",
        ] {
            assert_eq!(with_string(text, KEY, "X"), None, "{text}");
        }
        let deep = "[".repeat(100_000);
        assert_eq!(with_string(&deep, KEY, "X"), None);
    }
}
