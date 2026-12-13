//! How Grok Build reads a Cursor `.mdc` rule. Since Grok Build 2.0.13 the terminal app loads the
//! `*.mdc` files directly inside `~/.cursor/rules/` and `<dir>/.cursor/rules/`, each by its
//! frontmatter (Grok's changelog for 2.0.13 and the bundled `12-project-rules.md`). Modeled on
//! Grok Build TUI 2.0.15's observed `grok inspect --json` rows and captured prompts: Grok reads
//! the header with Cursor's line parser, not as YAML, so a nested or malformed header still
//! counts, a later key wins, and only the bare word `true` turns `alwaysApply` on.
//! Unsupported: `.mdc` files anywhere else, which Grok does not read.

use std::path::Path;

/// The environment name Grok matches against a rule's `metadata.environments` and
/// `metadata.disabledEnvironments` (observed: other names keep the rule out).
const GROK_LOCAL_ENVIRONMENT: &str = "local";

/// How Grok loads one Cursor `.mdc` rule.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum GrokCursorRuleLoad<'a> {
    /// `alwaysApply: true`: Grok sends this text, the file after its frontmatter, at startup.
    Always(&'a str),
    /// A `description` or `globs`: the prompt names the rule and its path, and the model reads the
    /// file when the rule applies. The reason says what the prompt carries.
    Pointer(String),
    /// Grok loads nothing; the reason says why.
    Skipped(String),
}

/// Whether Grok reads `path` as a Cursor `.mdc` rule, given that it sits directly in a
/// `.cursor/rules` folder. The extension matches in any letter case.
pub(super) fn is_grok_cursor_mdc(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mdc"))
}

/// The frontmatter values Grok acts on, as Cursor's parser leaves them.
#[derive(Default)]
struct CursorRuleFrontmatter {
    /// The last `alwaysApply` value, still quoted if it was.
    always_apply: Option<String>,
    description: String,
    globs: Vec<String>,
    scoped_to: Vec<String>,
    environments: Vec<String>,
    disabled_environments: Vec<String>,
}

/// A frontmatter value without its trailing ` # comment`; a quoted value keeps its quotes.
fn without_frontmatter_comment(value: &str) -> &str {
    let trimmed = value.trim_start();
    if let Some(quote) = trimmed.chars().next().filter(|c| *c == '"' || *c == '\'') {
        // A quoted value followed by a comment keeps just the quoted part.
        if let Some(end) = trimmed[1..].find(quote)
            && trimmed[end + 2..].trim_start().starts_with('#')
            && trimmed[end + 2..].starts_with(char::is_whitespace)
        {
            return &trimmed[..end + 2];
        }
        return trimmed.trim();
    }
    // A `#` after whitespace starts a comment, also right after the colon.
    let end = value
        .char_indices()
        .find(|&(index, c)| c == '#' && value[..index].ends_with(char::is_whitespace))
        .map_or(value.len(), |(index, _)| index);
    value[..end].trim()
}

/// A scalar without its matching outer quotes.
fn unquoted(value: &str) -> &str {
    let value = value.trim();
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// A `metadata` list written inline: the unquoted value split at commas, brackets kept, as
/// Cursor's parser splits it.
fn metadata_list(value: &str) -> Vec<String> {
    unquoted(value)
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `globs` written inline: a comma list, optionally in brackets, each item unquoted. An empty
/// list, `[]` or `""` gives no globs (observed).
fn inline_globs(value: &str) -> Vec<String> {
    let value = unquoted(value);
    let value = value
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(value);
    value
        .split(',')
        .map(|item| unquoted(item).trim())
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

impl CursorRuleFrontmatter {
    /// The list a `globs:` or `metadata.<key>:` line without a value collects `  - item` lines
    /// into.
    fn list_mut(&mut self, key: &str) -> Option<&mut Vec<String>> {
        match key {
            "globs" => Some(&mut self.globs),
            "metadata.scopedTo" => Some(&mut self.scoped_to),
            "metadata.environments" => Some(&mut self.environments),
            "metadata.disabledEnvironments" => Some(&mut self.disabled_environments),
            _ => None,
        }
    }

    fn set(&mut self, key: &str, value: &str) {
        // A bare `true` or `false` is a boolean, which Grok takes as no description and no globs.
        let boolean = matches!(value.trim(), "true" | "false");
        match key {
            "alwaysApply" => self.always_apply = Some(value.trim().to_owned()),
            "description" if boolean => self.description.clear(),
            "description" => self.description = unquoted(value).trim().to_owned(),
            "globs" if boolean => self.globs.clear(),
            "globs" => self.globs = inline_globs(value),
            // Accounts in `scopedTo` add up: a later key, even an empty one, keeps earlier ones.
            "metadata.scopedTo" => self.scoped_to.extend(metadata_list(value)),
            _ => {
                if key.starts_with("metadata.")
                    && let Some(list) = self.list_mut(key)
                {
                    *list = metadata_list(value);
                }
            }
        }
    }

    /// Cursor's line parser: `key: value` lines, `metadata:` with indented children, and
    /// indented `- item` lines under a list key left without a value. Lines without a colon and
    /// `#` comment lines are skipped.
    fn parse(header: &str) -> Self {
        let mut frontmatter = Self::default();
        let mut parent: Option<&str> = None;
        let mut list_key: Option<String> = None;
        for line in header.lines() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            let item = line
                .strip_prefix(char::is_whitespace)
                .map(str::trim_start)
                .and_then(|rest| rest.strip_prefix('-'))
                .filter(|rest| rest.starts_with(char::is_whitespace));
            if let (Some(item), Some(key)) = (item, list_key.as_deref()) {
                let item = unquoted(without_frontmatter_comment(item)).to_owned();
                if let Some(list) = frontmatter.list_mut(key) {
                    list.push(item);
                }
                continue;
            }
            let indented = line.starts_with("  ") || line.starts_with('\t');
            if let Some(parent) = parent.filter(|_| indented) {
                let trimmed = line.trim();
                let Some((child, value)) = trimmed.split_once(':') else {
                    continue;
                };
                let key = format!("{parent}.{}", child.trim());
                let value = without_frontmatter_comment(value);
                if value.is_empty() {
                    if key != "metadata.scopedTo"
                        && let Some(list) = frontmatter.list_mut(&key)
                    {
                        list.clear();
                    }
                    list_key = Some(key);
                } else {
                    frontmatter.set(&key, value);
                    list_key = None;
                }
                continue;
            }
            parent = None;
            list_key = None;
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let value = if key == "description" {
                value.trim()
            } else {
                without_frontmatter_comment(value)
            };
            if value.is_empty() && key == "metadata" {
                parent = Some("metadata");
                continue;
            }
            if value.is_empty() && key == "globs" {
                frontmatter.globs.clear();
                list_key = Some(key.to_owned());
                continue;
            }
            frontmatter.set(key, value);
        }
        frontmatter.globs.retain(|glob| !glob.trim().is_empty());
        frontmatter
    }
}

/// Splits a rule into its frontmatter and the text after it, as Grok does: after leading
/// whitespace and a byte-order mark, the first line must be `---`, and a later line that is
/// `---` and ends in a line break closes it. The text after it loses its leading whitespace.
fn split_cursor_frontmatter(content: &str) -> Option<(&str, &str)> {
    let content = content.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (opening, mut rest) = content.split_once('\n')?;
    if opening.trim() != "---" {
        return None;
    }
    let header = rest;
    let mut header_len = 0;
    while let Some((line, after)) = rest.split_once('\n') {
        if line.trim() == "---" {
            return Some((&header[..header_len], after.trim_start()));
        }
        header_len += line.len() + 1;
        rest = after;
    }
    None
}

/// How Grok loads a Cursor `.mdc` rule with this text.
pub(super) fn read_grok_cursor_rule(content: &str) -> GrokCursorRuleLoad<'_> {
    let Some((header, body)) = split_cursor_frontmatter(content) else {
        return GrokCursorRuleLoad::Skipped(
            "Cursor rule without a --- frontmatter header: Grok loads nothing until it is mentioned with @"
                .into(),
        );
    };
    let frontmatter = CursorRuleFrontmatter::parse(header);
    if !frontmatter.scoped_to.is_empty() {
        return GrokCursorRuleLoad::Skipped(format!(
            "Cursor rule scoped to accounts in metadata.scopedTo ({}): Grok skips it",
            frontmatter.scoped_to.join(", ")
        ));
    }
    if !frontmatter.environments.is_empty()
        && !frontmatter
            .environments
            .iter()
            .any(|environment| environment == GROK_LOCAL_ENVIRONMENT)
    {
        return GrokCursorRuleLoad::Skipped(format!(
            "Cursor rule whose metadata.environments ({}) leaves out {GROK_LOCAL_ENVIRONMENT}: Grok skips it",
            frontmatter.environments.join(", ")
        ));
    }
    if frontmatter
        .disabled_environments
        .iter()
        .any(|environment| environment == GROK_LOCAL_ENVIRONMENT)
    {
        return GrokCursorRuleLoad::Skipped(format!(
            "Cursor rule whose metadata.disabledEnvironments names {GROK_LOCAL_ENVIRONMENT}: Grok skips it"
        ));
    }
    if frontmatter.always_apply.as_deref() == Some("true") {
        return GrokCursorRuleLoad::Always(body);
    }
    let mut carried = Vec::new();
    if !frontmatter.description.is_empty() {
        carried.push(format!("description \"{}\"", frontmatter.description));
    }
    if !frontmatter.globs.is_empty() {
        carried.push(format!(
            "globs {}, which Grok does not match against edited files",
            frontmatter.globs.join(", ")
        ));
    }
    if !carried.is_empty() {
        return GrokCursorRuleLoad::Pointer(format!(
            "Cursor rule without alwaysApply: true: the prompt carries its path and {}, and the model reads the file when the rule applies",
            carried.join(" and ")
        ));
    }
    GrokCursorRuleLoad::Skipped(match frontmatter.always_apply {
        Some(value) => format!(
            "Cursor rule with alwaysApply: {value}, no description and no globs: Grok loads nothing until it is mentioned with @, and only the bare word true applies a rule always"
        ),
        None => "Cursor rule whose frontmatter sets no alwaysApply: true, description or globs: Grok loads nothing until it is mentioned with @".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(content: &str) -> GrokCursorRuleLoad<'_> {
        read_grok_cursor_rule(content)
    }

    /// Each header against what Grok Build 2.0.15 loaded for it (`grok inspect --json` sizes and
    /// a captured prompt): the text it sends, a pointer, or nothing.
    #[test]
    fn grok_reads_cursor_rule_frontmatter_as_grok_2_0_15_does() {
        let always = [
            // mdmanager 0.5 rendered its Cursor target with this header.
            (
                "---\nalwaysApply: true\n---\n\n# title\n\nBody\n",
                "# title\n\nBody\n",
            ),
            ("---\nalwaysApply:true\n---\nBody\n", "Body\n"),
            ("---\nalwaysApply: true # comment\n---\nBody\n", "Body\n"),
            ("---\n  alwaysApply: true\n---\nBody\n", "Body\n"),
            ("---\nfoo:\n  alwaysApply: true\n---\nBody\n", "Body\n"),
            (
                "---\nalwaysApply: false\nalwaysApply: true\n---\nBody\n",
                "Body\n",
            ),
            ("---\nalwaysApply: true\n  bad: [\n---\nBody\n", "Body\n"),
            (
                "---\nalwaysApply: true\ndescription: d\n---\nBody\n",
                "Body\n",
            ),
            ("---\r\nalwaysApply: true\r\n---\r\nBody\r\n", "Body\r\n"),
            ("\u{feff}---\nalwaysApply: true\n---\nBody\n", "Body\n"),
            ("\n\t---\nalwaysApply: true\n---\nBody\n", "Body\n"),
            ("--- \nalwaysApply: true\n--- \nBody\n", "Body\n"),
            ("---\nalwaysApply: true\n----\nx\n---\nBody\n", "Body\n"),
            (
                "---\nalwaysApply: true\n---\n---\nx: y\n---\nB\n",
                "---\nx: y\n---\nB\n",
            ),
            ("---\nalwaysApply: true\n---\n", ""),
            // Metadata that keeps a rule in local sessions, or names no accounts.
            (
                "---\nalwaysApply: true\nmetadata:\n  environments: local\n---\nB\n",
                "B\n",
            ),
            (
                "---\nalwaysApply: true\nmetadata:\n  environments:\n    - local\n---\nB\n",
                "B\n",
            ),
            (
                "---\nalwaysApply: true\nmetadata:\n  disabledEnvironments: cloud\n---\nB\n",
                "B\n",
            ),
            (
                "---\nalwaysApply: true\nmetadata:\n  disabledEnvironments: [\"local\"]\n---\nB\n",
                "B\n",
            ),
            (
                "---\nalwaysApply: true\nmetadata:\n  scopedTo:\n---\nB\n",
                "B\n",
            ),
            (
                "---\nalwaysApply: true\nmetadata:\n  scopedTo: \"\"\n---\nB\n",
                "B\n",
            ),
            ("---\nalwaysApply: true\nscopedTo: x\n---\nB\n", "B\n"),
            // A later `environments` replaces an earlier one.
            (
                "---\nalwaysApply: true\nmetadata:\n  environments: cloud\nmetadata:\n  environments:\n---\nB\n",
                "B\n",
            ),
        ];
        for (content, body) in always {
            assert_eq!(
                load(content),
                GrokCursorRuleLoad::Always(body),
                "{content:?}"
            );
        }

        let pointers = [
            ("---\ndescription: describe me\n---\nB\n", "describe me"),
            (
                "---\nalwaysApply: false\ndescription: d2\nglobs:\n---\nB\n",
                "d2",
            ),
            ("---\nglobs: \"*.rs\"\n---\nB\n", "*.rs"),
            ("---\nglobs: [\"a\", \"b\"]\n---\nB\n", "a, b"),
            ("---\nglobs:\n  - a\n  - b\n---\nB\n", "a, b"),
            ("---\nglobs: 5\n---\nB\n", "5"),
            ("---\ndescription: # x\n---\nB\n", "# x"),
            ("---\ndescription: >\n  folded\n---\nB\n", ">"),
            ("---\nalwaysApply: ~\ndescription: z\n---\nB\n", "z"),
            ("---\ndescription: \"true\"\n---\nB\n", "true"),
        ];
        for (content, carried) in pointers {
            assert!(
                matches!(load(content), GrokCursorRuleLoad::Pointer(reason) if reason.contains(carried)),
                "{content:?}"
            );
        }

        let skipped = [
            "---\n---\nB\n",
            "B\n",
            "---\nalwaysApply: \"true\"\n---\nB\n",
            "---\nalwaysApply: 'true'\n---\nB\n",
            "---\nalwaysApply: \"true\" # c\n---\nB\n",
            "---\nalwaysApply: True\n---\nB\n",
            "---\nalwaysApply: TRUE\n---\nB\n",
            "---\nalwaysApply: 1\n---\nB\n",
            "---\nalwaysapply: true\n---\nB\n",
            "---\n# alwaysApply: true\n---\nB\n",
            "---\nalwaysApply: true\nalwaysApply: false\n---\nB\n",
            "---\ndescription: \"\"\n---\nB\n",
            "---\ndescription: \"  \"\n---\nB\n",
            "---\ndescription:\nglobs:\n---\nB\n",
            "---\nglobs: \"\"\n---\nB\n",
            "---\nglobs: []\n---\nB\n",
            "---\nglobs: [ ]\n---\nB\n",
            "---\nglobs: [\"\"]\n---\nB\n",
            "---\nglobs: \",\"\n---\nB\n",
            "---\nglobs: # x\n---\nB\n",
            "---\nglobs:\n  - \"\"\n---\nB\n",
            "---\n- list\n---\nB\n",
            // An unclosed header, or one closed without a line break, is no header.
            "---\nalwaysApply: true\nB\n",
            "---\nalwaysApply: true\n---",
            "---\nalwaysApply: true\n...\nB\n",
            "---x\nalwaysApply: true\n---\nB\n",
            // Metadata that keeps a rule out of local sessions or scopes it to accounts.
            "---\nalwaysApply: true\nmetadata:\n  scopedTo: [\"acct\"]\n---\nB\n",
            "---\nalwaysApply: true\nmetadata:\n  scopedTo: []\n---\nB\n",
            "---\nalwaysApply: true\nmetadata.scopedTo: x\n---\nB\n",
            "---\nalwaysApply: true\nmetadata:\n  environments: [\"local\"]\n---\nB\n",
            "---\nalwaysApply: true\nmetadata:\n  environments: cloud\n---\nB\n",
            "---\nalwaysApply: true\nmetadata:\n  disabledEnvironments: local\n---\nB\n",
            // An earlier account scope survives a later empty `scopedTo`.
            "---\nalwaysApply: true\nmetadata:\n  scopedTo: account\nmetadata:\n  scopedTo:\n---\nB\n",
            "---\nalwaysApply: true\nmetadata:\n  scopedTo: account\n  scopedTo: \"\"\n---\nB\n",
            // A bare boolean is no description and no globs.
            "---\ndescription: true\n---\nB\n",
            "---\ndescription: false\n---\nB\n",
            "---\nglobs: true\n---\nB\n",
            "---\ndescription: a\ndescription:\n---\nB\n",
            "---\nglobs: a\nglobs:\n---\nB\n",
        ];
        for content in skipped {
            assert!(
                matches!(load(content), GrokCursorRuleLoad::Skipped(_)),
                "{content:?}: {:?}",
                load(content)
            );
        }
    }
}
