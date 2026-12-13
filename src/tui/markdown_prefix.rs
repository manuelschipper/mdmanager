//! Where a Markdown source can be cut so a preview parses only the part it shows.

use std::borrow::Cow;

/// The Markdown a preview parses to style the first `count` source lines exactly as the
/// whole source would: a prefix ending at a line that never continues a block above it,
/// followed by the link reference definitions below that prefix when a line scan can
/// prove which lines those are, or else the whole source. Parsing it keeps the cost of a
/// large file's preview near its visible part.
pub(super) fn independent_markdown_source(source: &str, count: usize) -> Cow<'_, str> {
    let cut = independent_prefix_end(source, count);
    if cut == source.len() {
        return Cow::Borrowed(source);
    }
    let markers = link_reference_markers(source);
    if markers.is_empty() {
        return Cow::Borrowed(&source[..cut]);
    }
    match reference_definitions_below(source, cut, &markers) {
        None => Cow::Borrowed(source),
        Some(definitions) if definitions.is_empty() => Cow::Borrowed(&source[..cut]),
        Some(definitions) => {
            // The prefix ends with a whole line outside any code fence, and each
            // definition keeps the blank line or definition it followed, so CommonMark
            // reads them as it reads them in the whole source.
            let mut prefix = source[..cut].to_owned();
            for definition in definitions {
                if definition.after_blank {
                    prefix.push('\n');
                }
                prefix.push_str(definition.line);
                prefix.push('\n');
            }
            Cow::Owned(prefix)
        }
    }
}

/// The byte offset of the first line at or below line `count` that never continues a
/// block above it, so CommonMark parses the lines above it the same without what follows,
/// apart from link reference definitions below it. The source length when there is none.
///
/// A cut line is one of
/// - a blank line after a non-blank one: it closes every paragraph, no inline span or
///   setext underline reaches across it, and it is not a trailing blank of an indented
///   code block above;
/// - at column 0, a bullet or `1.`/`1)` list item with content, an ATX heading, or a code
///   fence opener: each interrupts a paragraph, and none is a setext underline.
///
/// An open code fence, HTML block or container above the cut runs to the end of the
/// prefix, so its lines above the cut come out as in the whole source.
fn independent_prefix_end(source: &str, count: usize) -> usize {
    let mut offset = 0;
    let mut previous_blank = true;
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let text = line.trim_end_matches(['\n', '\r']);
        let blank = text.trim().is_empty();
        if index >= count
            && index > 0
            && ((blank && !previous_blank) || interrupts_paragraph_at_column_0(text))
        {
            return offset;
        }
        offset += line.len();
        previous_blank = blank;
    }
    source.len()
}

/// Whether a line starts, at column 0, a block that interrupts any paragraph above it:
/// a bullet or `1.`/`1)` list item with content, an ATX heading, or a code fence opener.
/// Thematic breaks are left out, since `---` can also underline a setext heading.
fn interrupts_paragraph_at_column_0(line: &str) -> bool {
    let bytes = line.as_bytes();
    let content_after = |marker: usize| {
        matches!(bytes.get(marker), Some(b' ' | b'\t')) && !line[marker + 1..].trim().is_empty()
    };
    let thematic_break = {
        let marks = line
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<Vec<_>>();
        marks.len() >= 3
            && matches!(marks[0], '-' | '*' | '_')
            && marks.iter().all(|mark| *mark == marks[0])
    };
    let hashes = bytes.iter().take_while(|byte| **byte == b'#').count();
    match bytes.first() {
        Some(b'-' | b'*' | b'+') => content_after(1) && !thematic_break,
        Some(b'1') => matches!(bytes.get(1), Some(b'.' | b')')) && content_after(2),
        Some(b'#') => {
            (1..=6).contains(&hashes) && matches!(bytes.get(hashes), None | Some(b' ' | b'\t'))
        }
        _ => code_fence_opener(line).is_some(),
    }
}

/// The marker byte and run length of a code fence opened at column 0.
fn code_fence_opener(line: &str) -> Option<(u8, usize)> {
    let mark = *line
        .as_bytes()
        .first()
        .filter(|mark| matches!(mark, b'`' | b'~'))?;
    let length = line.bytes().take_while(|byte| *byte == mark).count();
    // A backtick fence's info string cannot hold a backtick.
    (length >= 3 && (mark == b'~' || !line[length..].contains('`'))).then_some((mark, length))
}

/// Whether a column-0 line closes a code fence opened with `length` of `mark`.
fn closes_code_fence(line: &str, (mark, length): (u8, usize)) -> bool {
    let run = line.bytes().take_while(|byte| *byte == mark).count();
    run >= length && line[run..].trim().is_empty()
}

/// Byte offsets of every `]:`, which every link reference definition holds. Found by
/// scanning for `]` alone, which stays fast in an unoptimized build.
fn link_reference_markers(source: &str) -> Vec<usize> {
    let mut markers = Vec::new();
    let mut from = 0;
    while let Some(found) = source[from..].find(']') {
        let bracket = from + found;
        if source[bracket + 1..].starts_with(':') {
            markers.push(bracket);
        }
        from = bracket + 1;
    }
    markers
}

/// A link reference definition line and whether a blank line came before it.
struct ReferenceDefinition<'a> {
    line: &'a str,
    after_blank: bool,
}

/// The link reference definitions that start at or below byte `cut`, or `None` when the
/// line scan cannot prove how CommonMark reads every line holding `]:`. It reads one as
/// - code, inside a code fence opened at column 0;
/// - paragraph text, after a column-0 line starting with a letter, which leaves a
///   paragraph open that a definition cannot interrupt;
/// - a definition, when the whole line is `[label]: destination` at column 0 after a blank
///   line or another definition, and a blank line, a definition or the end follows.
///
/// An HTML block or indented fence marker could hide or close a fence the scan does not
/// track, so either gives up, as does a cut inside a fence.
fn reference_definitions_below<'a>(
    source: &'a str,
    cut: usize,
    markers: &[usize],
) -> Option<Vec<ReferenceDefinition<'a>>> {
    let mut definitions = Vec::new();
    let mut markers = markers.iter().peekable();
    let mut fence = None;
    let mut after_blank = true;
    let mut after_definition = false;
    let mut in_paragraph = false;
    let mut offset = 0;
    let mut lines = source.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let mut holds_marker = false;
        while markers.next_if(|marker| **marker < offset).is_some() {
            holds_marker = true;
        }
        if start == cut && fence.is_some() {
            return None;
        }
        let text = line.trim_end_matches(['\n', '\r']);
        let unindented = text.trim_start();
        if unindented.len() < text.len() && code_fence_opener(unindented).is_some() {
            return None;
        }
        if let Some(open) = fence {
            if closes_code_fence(text, open) {
                fence = None;
            }
            (after_blank, after_definition, in_paragraph) = (false, false, false);
            continue;
        }
        if unindented.starts_with('<') {
            return None;
        }
        if let Some(open) = code_fence_opener(text) {
            fence = Some(open);
            (after_blank, after_definition, in_paragraph) = (false, false, false);
            continue;
        }
        if holds_marker {
            if in_paragraph {
                continue;
            }
            let ends_cleanly = lines.peek().is_none_or(|next| {
                let next = next.trim_end_matches(['\n', '\r']);
                next.trim().is_empty() || is_simple_reference_definition(next)
            });
            if !((after_blank || after_definition)
                && is_simple_reference_definition(text)
                && ends_cleanly)
            {
                return None;
            }
            if start >= cut {
                definitions.push(ReferenceDefinition {
                    line: text,
                    after_blank,
                });
            }
            (after_blank, after_definition, in_paragraph) = (false, true, false);
            continue;
        }
        after_blank = text.trim().is_empty();
        after_definition = false;
        in_paragraph = text.starts_with(|c: char| c.is_ascii_alphabetic());
    }
    Some(definitions)
}

/// Whether a line is a whole `[label]: destination` at column 0, with no title and no
/// brackets or escapes in its label.
fn is_simple_reference_definition(line: &str) -> bool {
    let Some((label, destination)) = line
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("]:"))
    else {
        return false;
    };
    let destination = destination.trim();
    !label.trim().is_empty()
        && !label.contains(['[', ']', '\\'])
        && !destination.is_empty()
        && !destination.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::super::markdown::RenderMode;
    use super::*;

    #[test]
    fn markdown_prefix_styles_match_the_whole_render() {
        // Every cut rule, next to the constructs a careless cut would break: setext
        // underlines, emphasis and links across lines, lazy continuations, fences and
        // HTML holding blank or block-looking lines, and indented code with blanks.
        let cut_rules = "# Title\nPara **bold\nacross** lines and [a\nlink](https://x.test)\n\
            Setext\n===\n\nUnder\n---\n- item *one\n  still* one\nlazy continuation\n\
            * * *\n- - -\n+ plus\n1. first\n2. second\n10. tenth\n1) paren *across\n\
            3. a lazy* line\n\n> quote\n> # quoted\n> - quoted item\nlazy quote\n\n```sh\n\
            # not a heading\n\n- not an item\n```\n~~~\n``` inner\n~~~\n```bad`fence\n<div>\n\
            - in html\n\n</div>\n<!--\n\n# in comment\n-->\n\nTop *across\n2. lazy* line\n\
            Hash *across\n#hashtag* line\nTick *across\n```bad`fence* line\n\n    indented\n\
            \n\n    code\n\n#hashtag\n####### seven\n## Two\nend";
        // Link reference definitions below the cut, each read as CommonMark reads it:
        // after a blank or another definition, as paragraph text, inside a fence, or a
        // duplicate of an earlier one; and lines the scan gives up on.
        let definitions = "[r]: https://first.test\n\nUses [a][r], [b][b] and [c].\n\n\
            - item\n\n[r]: https://second.test\n[b]: https://b.test\n\n[c]: https://c.test\n";
        let continuation = "Uses [a][r].\n\n- item\n\nParagraph line\n[r]: https://r.test\n";
        let fenced = "Uses [a][r] and [s][s].\n\n- item\n\n```\n\n[r]: https://r.test\n\n```\n\n\
            ```\ncode\n\nmore\n```\n\n[s]: https://s.test\n";
        let unproven = [
            "Uses [a][r].\n\n- item\n\n# Heading\n[r]: https://r.test\n",
            "Uses [a][r].\n\n- item\n\n<!--\n\n[r]: https://r.test\n\n-->\n",
            "Uses [a][r].\n\n- item\n[r]: https://r.test\n",
            "Uses [a][r].\n\n- item\n\n[r]: https://r.test\n'title'\n",
            "Uses [a][r].\n\n- item\n\n```\ncode\n  ```\n\n[r]: https://r.test\n",
        ];
        for proven in [definitions, continuation, fenced] {
            let parsed = independent_markdown_source(proven, 1);
            assert!(parsed.len() < proven.len(), "{proven}");
        }
        assert!(independent_markdown_source(definitions, 1).contains("[c]: https://c.test"));
        for source in unproven {
            assert_eq!(independent_markdown_source(source, 1), source);
        }
        assert!(independent_markdown_source(cut_rules, 1).len() < cut_rules.len());
        for source in [cut_rules, definitions, continuation, fenced]
            .into_iter()
            .chain(unproven)
        {
            let whole = RenderMode::Markdown.first_lines(source, usize::MAX);
            assert_eq!(whole.len(), source.lines().count());
            for count in 0..=whole.len() {
                assert_eq!(
                    RenderMode::Markdown.first_lines(source, count),
                    whole[..count],
                    "first {count} lines of {source}"
                );
            }
        }
    }
}
