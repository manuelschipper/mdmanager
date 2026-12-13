//! How Claude Code reads a hook matcher that is a regular expression: JavaScript's
//! `new RegExp(matcher)`, observed on Claude Code 2.1.337 for mdmanager-371 (its debug log names
//! each pattern it cannot compile, and such a matcher's handlers never ran). mdmanager evaluates a
//! pattern with Rust's `regex` only when both engines read its syntax alike.

/// How JavaScript's `new RegExp(pattern)` (no flags, so Annex B syntax) reads a pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClaudeRegexSyntax {
    /// Only literals, `.`, `^`, `$`, `|`, groups, `(?:`, classes with ranges, `\d \w \s \b`
    /// and their negations, escaped punctuation and quantifiers: Rust reads it alike.
    Shared,
    /// Valid, but uses syntax Rust reads differently or not at all: lookaround, named groups,
    /// backreferences, letter escapes, `[]`, a literal `{`, `}` or `]`, or a `[` inside a class.
    JavaScriptOnly,
    /// A SyntaxError in JavaScript: nothing to repeat, a repeated quantifier, `{2,1}`, a class
    /// range out of order, an unbalanced group or class, or a trailing backslash.
    Invalid,
}

/// What came before a quantifier, which decides whether JavaScript accepts it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudeRegexPrevious {
    /// The pattern's start, `(` or `|`.
    Nothing,
    /// `^`, `$`, `\b` or `\B`, which JavaScript cannot repeat.
    Assertion,
    Atom,
    Quantifier,
    LazyQuantifier,
}

/// Reads `pattern` as JavaScript does, without evaluating it.
pub(super) fn claude_regex_syntax(pattern: &str) -> ClaudeRegexSyntax {
    use ClaudeRegexPrevious::{Assertion, Atom, LazyQuantifier, Nothing, Quantifier};
    let characters: Vec<char> = pattern.chars().collect();
    let mut javascript_only = false;
    let mut depth = 0usize;
    let mut previous = Nothing;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        index += 1;
        let quantifier = match character {
            '*' | '+' | '?' => true,
            '{' => match claude_regex_braced_quantifier(&characters[index..]) {
                Some((length, ordered)) => {
                    if !ordered {
                        return ClaudeRegexSyntax::Invalid;
                    }
                    index += length;
                    true
                }
                None => {
                    javascript_only = true;
                    previous = Atom;
                    continue;
                }
            },
            _ => false,
        };
        if quantifier {
            previous = match previous {
                Atom => Quantifier,
                Quantifier if character == '?' => LazyQuantifier,
                _ => return ClaudeRegexSyntax::Invalid,
            };
            continue;
        }
        previous = match character {
            '\\' => {
                let Some(&escaped) = characters.get(index) else {
                    return ClaudeRegexSyntax::Invalid;
                };
                index += 1;
                match escaped {
                    'b' | 'B' => Assertion,
                    'd' | 'D' | 'w' | 'W' | 's' | 'S' => Atom,
                    escaped if escaped.is_ascii_punctuation() => Atom,
                    _ => {
                        javascript_only = true;
                        Atom
                    }
                }
            }
            '^' | '$' => Assertion,
            '|' => Nothing,
            '(' => {
                if characters.get(index) == Some(&'?') {
                    match characters.get(index + 1) {
                        Some(':') => index += 2,
                        Some('=' | '!') => {
                            javascript_only = true;
                            index += 2;
                        }
                        Some('<') => {
                            let rest = &characters[index + 2..];
                            if matches!(rest.first(), Some('=' | '!')) {
                                index += 3;
                            } else {
                                let name = rest
                                    .iter()
                                    .take_while(|character| {
                                        character.is_ascii_alphanumeric()
                                            || matches!(character, '_' | '$')
                                    })
                                    .count();
                                if name == 0 || rest.get(name) != Some(&'>') {
                                    return ClaudeRegexSyntax::Invalid;
                                }
                                index += 2 + name + 1;
                            }
                            javascript_only = true;
                        }
                        _ => return ClaudeRegexSyntax::Invalid,
                    }
                }
                depth += 1;
                Nothing
            }
            ')' => {
                if depth == 0 {
                    return ClaudeRegexSyntax::Invalid;
                }
                depth -= 1;
                Atom
            }
            '[' => match claude_regex_class(&characters[index..]) {
                Some((length, syntax)) => {
                    index += length;
                    match syntax {
                        ClaudeRegexSyntax::Invalid => return syntax,
                        ClaudeRegexSyntax::JavaScriptOnly => javascript_only = true,
                        ClaudeRegexSyntax::Shared => {}
                    }
                    Atom
                }
                None => return ClaudeRegexSyntax::Invalid,
            },
            ']' | '}' => {
                javascript_only = true;
                Atom
            }
            _ => Atom,
        };
    }
    if depth != 0 {
        ClaudeRegexSyntax::Invalid
    } else if javascript_only {
        ClaudeRegexSyntax::JavaScriptOnly
    } else {
        ClaudeRegexSyntax::Shared
    }
}

/// Reads `n}`, `n,}` or `n,m}` after a `{`: its length and whether its bounds are in order.
/// `None` when the brace is not a quantifier, which JavaScript reads as a literal `{`.
fn claude_regex_braced_quantifier(rest: &[char]) -> Option<(usize, bool)> {
    let digits = |from: usize| {
        rest[from..]
            .iter()
            .take_while(|character| character.is_ascii_digit())
            .count()
    };
    let number = |from: usize, length: usize| {
        rest[from..from + length]
            .iter()
            .collect::<String>()
            .parse::<u64>()
            .unwrap_or(u64::MAX)
    };
    let low = digits(0);
    if low == 0 {
        return None;
    }
    match rest.get(low) {
        Some('}') => Some((low + 1, true)),
        Some(',') => {
            let high = digits(low + 1);
            let end = low + 1 + high;
            (rest.get(end) == Some(&'}')).then(|| {
                let ordered = high == 0 || number(0, low) <= number(low + 1, high);
                (end + 1, ordered)
            })
        }
        _ => None,
    }
}

/// Reads a class after its `[`: its length through `]` and its syntax; `None` when unclosed.
fn claude_regex_class(rest: &[char]) -> Option<(usize, ClaudeRegexSyntax)> {
    let mut syntax = ClaudeRegexSyntax::Shared;
    let mut index = usize::from(rest.first() == Some(&'^'));
    if rest.get(index) == Some(&']') {
        // `[]` matches nothing and `[^]` anything in JavaScript; Rust reads `]` as a member.
        syntax = ClaudeRegexSyntax::JavaScriptOnly;
        index += 1;
        return Some((index, syntax));
    }
    // The previous member, when it is a single character a range can start from.
    let mut range_start: Option<char> = None;
    let mut pending_range: Option<char> = None;
    loop {
        let character = *rest.get(index)?;
        index += 1;
        let member = match character {
            ']' => {
                return Some((index, syntax));
            }
            '\\' => {
                let escaped = *rest.get(index)?;
                index += 1;
                match escaped {
                    'd' | 'D' | 'w' | 'W' | 's' | 'S' => None,
                    escaped if escaped.is_ascii_punctuation() => Some(escaped),
                    _ => {
                        syntax = ClaudeRegexSyntax::JavaScriptOnly;
                        None
                    }
                }
            }
            '[' => {
                syntax = ClaudeRegexSyntax::JavaScriptOnly;
                Some('[')
            }
            '&' | '~' | '-' if rest.get(index) == Some(&character) => {
                // Rust reads `&&`, `~~` and `--` in a class as set operations.
                syntax = ClaudeRegexSyntax::JavaScriptOnly;
                Some(character)
            }
            '-' if range_start.is_some() && rest.get(index) != Some(&']') => {
                pending_range = range_start.take();
                continue;
            }
            other => Some(other),
        };
        if let Some(start) = pending_range.take() {
            match member {
                Some(end) if start > end => return Some((index, ClaudeRegexSyntax::Invalid)),
                Some(_) => {}
                // A class escape ends a range: JavaScript reads the `-` as a member.
                None => syntax = ClaudeRegexSyntax::JavaScriptOnly,
            }
            range_start = None;
        } else {
            range_start = member;
        }
    }
}
