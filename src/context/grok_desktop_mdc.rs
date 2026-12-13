//! How the Grok Build desktop app (Cursor.app 3.33.23) reads a Cursor `.mdc` rule: a port of its
//! bundled daemon's `parseCursorRulesMdcContent`, `parseGlobs` and `cursorRuleFromParsedMdc`,
//! checked against that loader run offline. It differs from the terminal app's reading
//! ([grok_cursor_rules](super::grok_cursor_rules)): globs are kept as written, brace expressions
//! and brackets included, `globs: []` is a pattern, and an empty header makes a manual rule.
//! Unsupported: a rule's `metadata` (`scopedTo`, `environments`), which Context ignores.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

/// The rule type the app gives a `.mdc` rule: `alwaysApply: true` first, then `globs`, then a
/// `description`, else a manual rule.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum GrokDesktopRuleType {
    /// Always applied, in every chat.
    AlwaysApply,
    /// Attached when a file matching one of these globs, as written, is in context.
    FileGlobs(Vec<String>),
    /// Offered to the agent by this description; the agent decides whether to read it.
    AgentFetched(String),
    /// Applied only when mentioned with `@`.
    Manual,
}

/// One rule as the app reads it: its type and the text it sends.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct GrokDesktopRule {
    pub(super) rule_type: GrokDesktopRuleType,
    pub(super) text: String,
}

/// A frontmatter value as the app's line parser leaves it.
#[derive(Clone, Debug)]
enum FrontmatterValue {
    Boolean(bool),
    Text(String),
    List(Vec<String>),
}

/// JavaScript's `trim`: Unicode whitespace and the byte-order mark.
fn is_js_whitespace(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// The text without matching outer quotes; a lone quote counts as both ends, as in the app.
fn without_matching_quotes(text: &str) -> &str {
    for quote in ['"', '\''] {
        if text.starts_with(quote) && text.ends_with(quote) {
            return text.get(1..text.len().saturating_sub(1)).unwrap_or("");
        }
    }
    text
}

/// A value without its trailing ` # comment` (`withoutFrontmatterComment`).
fn without_frontmatter_comment(text: &str) -> String {
    static QUOTED_THEN_COMMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*("(?:[^"\\]|\\.)*"|'(?:[^']|'')*')\s+#"#).expect("valid regex")
    });
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s#.*$").expect("valid regex"));
    if let Some(captures) = QUOTED_THEN_COMMENT.captures(text) {
        return captures[1].to_owned();
    }
    let start = text.trim_start_matches(is_js_whitespace);
    if start.starts_with('"') || start.starts_with('\'') {
        return js_trim(text).to_owned();
    }
    js_trim(&COMMENT.replacen(text, 1, "")).to_owned()
}

/// A scalar: bare `true` or `false` is a boolean, otherwise text without matching quotes.
fn scalar_value(raw: &str) -> FrontmatterValue {
    let value = js_trim(raw);
    match value {
        "true" => FrontmatterValue::Boolean(true),
        "false" => FrontmatterValue::Boolean(false),
        _ => FrontmatterValue::Text(without_matching_quotes(value).to_owned()),
    }
}

fn scalar_text(value: &FrontmatterValue) -> String {
    match value {
        FrontmatterValue::Boolean(value) => value.to_string(),
        FrontmatterValue::Text(text) => text.clone(),
        FrontmatterValue::List(items) => items.join(","),
    }
}

/// A `metadata` list written inline: split at commas.
fn metadata_list(value: &FrontmatterValue) -> FrontmatterValue {
    FrontmatterValue::List(
        scalar_text(value)
            .split(',')
            .map(js_trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

const METADATA_LISTS: [&str; 3] = [
    "metadata.environments",
    "metadata.disabledEnvironments",
    "metadata.scopedTo",
];

/// The app's frontmatter line parser over a header without its `---` lines.
fn parse_frontmatter(header: &str) -> HashMap<String, FrontmatterValue> {
    static ARRAY_ITEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s+-\s+(.*)$").expect("valid regex"));
    static COMMENT_LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*#").expect("valid regex"));
    let mut frontmatter = HashMap::new();
    let mut parent: Option<String> = None;
    let mut list_key: Option<String> = None;
    for raw_line in header.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if COMMENT_LINE.is_match(line) {
            continue;
        }
        if let (Some(captures), Some(key)) = (ARRAY_ITEM.captures(line), list_key.as_ref()) {
            let item = without_frontmatter_comment(&captures[1]);
            if let Some(FrontmatterValue::List(items)) = frontmatter.get_mut(key) {
                items.push(without_matching_quotes(&item).to_owned());
            }
            continue;
        }
        let indented = line.starts_with("  ") || line.starts_with('\t');
        if let Some(parent) = parent.as_ref().filter(|_| indented) {
            let trimmed = js_trim(line);
            let Some((child, value)) = trimmed.split_once(':') else {
                continue;
            };
            let key = format!("{parent}.{}", js_trim(child));
            let value = without_frontmatter_comment(value);
            if value.is_empty() {
                frontmatter.insert(key.clone(), FrontmatterValue::List(Vec::new()));
                list_key = Some(key);
            } else {
                let parsed = scalar_value(&value);
                let parsed = if METADATA_LISTS.contains(&key.as_str()) {
                    metadata_list(&parsed)
                } else {
                    parsed
                };
                frontmatter.insert(key, parsed);
                list_key = None;
            }
            continue;
        }
        parent = None;
        list_key = None;
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = js_trim(key);
        let value = if key == "description" {
            js_trim(value).to_owned()
        } else {
            without_frontmatter_comment(value)
        };
        if value.is_empty() && key == "metadata" {
            parent = Some(key.to_owned());
            continue;
        }
        if value.is_empty() && key == "globs" {
            frontmatter.insert("globs".into(), FrontmatterValue::List(Vec::new()));
            list_key = Some("globs".into());
            continue;
        }
        let parsed = scalar_value(&value);
        let parsed = if METADATA_LISTS.contains(&key) {
            metadata_list(&parsed)
        } else {
            parsed
        };
        frontmatter.insert(key.to_owned(), parsed);
    }
    frontmatter
}

/// Globs written inline, split at commas outside braces (`splitCommaSeparatedGlobs`); with an
/// unclosed brace the rest is split at every comma.
fn split_comma_separated_globs(value: &str) -> Vec<String> {
    let mut globs = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (index, character) in value.char_indices() {
        match character {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            ',' if depth == 0 => {
                let glob = js_trim(&value[start..index]);
                if !glob.is_empty() {
                    globs.push(glob.to_owned());
                }
                start = index + 1;
            }
            _ => {}
        }
    }
    let rest = &value[start..];
    if depth > 0 {
        globs.extend(
            rest.split(',')
                .map(js_trim)
                .filter(|glob| !glob.is_empty())
                .map(str::to_owned),
        );
    } else if !js_trim(rest).is_empty() {
        globs.push(js_trim(rest).to_owned());
    }
    globs
}

/// The globs the app reads from a `globs` value (`parseGlobs`).
fn rule_globs(value: Option<&FrontmatterValue>) -> Vec<String> {
    match value {
        Some(FrontmatterValue::Text(text)) => split_comma_separated_globs(text),
        Some(FrontmatterValue::List(items)) => items
            .iter()
            .map(|item| js_trim(item))
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(FrontmatterValue::Boolean(_)) | None => Vec::new(),
    }
}

/// How the app reads a `.mdc` rule with this content, or `None` when it skips the file: after
/// leading whitespace (a byte-order mark included) the file must start with `---`; it is split at
/// every `---`, empty pieces dropped, the first piece is the header and the rest, joined again
/// and trimmed, is the text.
pub(super) fn read_grok_desktop_rule(content: &str) -> Option<GrokDesktopRule> {
    let trimmed = content.trim_start_matches(is_js_whitespace);
    if !trimmed.starts_with("---") {
        return None;
    }
    let pieces = trimmed
        .split("---")
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>();
    let (header, rest) = pieces.split_first()?;
    if rest.is_empty() {
        return None;
    }
    let frontmatter = parse_frontmatter(js_trim(header));
    let globs = rule_globs(frontmatter.get("globs"));
    let rule_type = match frontmatter.get("alwaysApply") {
        Some(FrontmatterValue::Boolean(true)) => GrokDesktopRuleType::AlwaysApply,
        _ if !globs.is_empty() => GrokDesktopRuleType::FileGlobs(globs),
        _ => match frontmatter.get("description") {
            Some(FrontmatterValue::Text(description)) if !js_trim(description).is_empty() => {
                GrokDesktopRuleType::AgentFetched(description.clone())
            }
            _ => GrokDesktopRuleType::Manual,
        },
    };
    Some(GrokDesktopRule {
        rule_type,
        text: js_trim(&rest.join("---")).to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule_type(content: &str) -> Option<GrokDesktopRuleType> {
        read_grok_desktop_rule(content).map(|rule| rule.rule_type)
    }

    /// The headers the 3.33.23 loader was run on, with the types and globs it returned.
    #[test]
    fn grok_desktop_rule_types_match_the_app_loader() {
        let globs = |items: &[&str]| {
            Some(GrokDesktopRuleType::FileGlobs(
                items.iter().map(|item| (*item).to_owned()).collect(),
            ))
        };
        assert_eq!(
            rule_type("---\nglobs: **/*.{ts,tsx}, **/*.js\n---\nX"),
            globs(&["**/*.{ts,tsx}", "**/*.js"])
        );
        assert_eq!(rule_type("---\nglobs: []\n---\nX"), globs(&["[]"]));
        assert_eq!(
            rule_type("---\nglobs: a{b,c, d\n---\nX"),
            globs(&["a{b", "c", "d"])
        );
        assert_eq!(
            rule_type("---\nglobs: \"*.md\" # docs\n---\nX"),
            globs(&["*.md"])
        );
        assert_eq!(
            rule_type("---\nglobs: true\ndescription: D\n---\nX"),
            Some(GrokDesktopRuleType::AgentFetched("D".into()))
        );
        assert_eq!(
            rule_type("---\nglobs: [*.rs, *.toml]\n---\nX"),
            globs(&["[*.rs", "*.toml]"])
        );
        assert_eq!(
            rule_type("---\nglobs:\n  - \"*.rs\"\n  - src/**\n---\nX"),
            globs(&["*.rs", "src/**"])
        );
        assert_eq!(
            rule_type("\u{feff}---\nalwaysApply: true\n---\nX"),
            Some(GrokDesktopRuleType::AlwaysApply)
        );
        assert_eq!(
            rule_type("---\nalwaysApply: \"true\"\n---\nX"),
            Some(GrokDesktopRuleType::Manual)
        );
        assert_eq!(rule_type("---\n---\nX"), Some(GrokDesktopRuleType::Manual));
        assert_eq!(
            rule_type("---\ndescription: Use # for tests\n---\nX"),
            Some(GrokDesktopRuleType::AgentFetched("Use # for tests".into()))
        );
        assert_eq!(rule_type("X"), None);
        assert_eq!(
            read_grok_desktop_rule("---\nalwaysApply: true\n---\n\nA\n---\nB\n")
                .map(|rule| rule.text),
            Some("A\n---\nB".into())
        );
    }
}
