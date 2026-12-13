use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::Clear;
use std::collections::VecDeque;
use std::mem;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::active_theme;
use super::markdown::RenderMode;
use crate::theme::Theme;

const LINE_HIGHLIGHT_DURATION: Duration = Duration::from_millis(1200);

const READABLE_WIDTH: u16 = 100;

pub(super) const COMPACT_WIDTH: u16 = 120;

#[derive(Default)]
/// Viewport and prompts belong to one TUI session; wrapping determines scroll offsets.
pub(super) struct DocumentState {
    pub(super) render_mode: RenderMode,
    pub(super) scroll: u16,
    pub(super) max_scroll: u16,
    // Whether the last frame's `max_scroll` covers only the rows wrapped so far, so a
    // scroll key may pass it and the next layout wraps further and clamps.
    max_scroll_is_partial: bool,
    pub(super) document_width: u16,
    pub(super) document_height: u16,
    pub(super) highlighted_line: Option<(usize, Instant)>,
    pub(super) search: Option<SearchPrompt>,
    last_search: Option<(String, usize)>,
    pub(super) line_prompt: Option<LinePrompt>,
    layout: Option<DocumentLayout>,
    // Whether the last frame drew a highlighted row. Covered or scrolled away,
    // the highlight's timer changes nothing on screen.
    highlight_drawn: bool,
}

/// Styled lines and wrapped rows of the last laid-out document. Both grow from the
/// top only as far as a draw, search or line jump needs, so showing the start of a
/// large file never styles or wraps the rest of it. Draws reuse what is laid out; a
/// change of content, render mode, theme or content width starts over.
struct DocumentLayout {
    // Holding the accepted text keeps its allocation alive, so a caller passing
    // the same allocation is a cache hit without comparing the text.
    content: Arc<str>,
    mode: RenderMode,
    theme: Theme,
    // Source lines in the whole document; `lines` styles a prefix of them.
    line_count: usize,
    lines: Vec<Line<'static>>,
    // Zero until wrapped; real widths are at least 1.
    width: u16,
    rows: Vec<Row>,
    // `row_starts[i]` is the first wrapped row of line `i`; the last entry is the row
    // total of the wrapped lines, which are the first `row_starts.len() - 1`.
    row_starts: Vec<usize>,
}

/// Lines styled at once when a layout needs more of them. A Markdown restyle reparses
/// from the top, so each growth at least doubles the styled lines, and a search or line
/// jump styles through its known last line at once.
const STYLED_LINES_CHUNK: usize = 256;

impl DocumentLayout {
    fn cached<'a>(
        slot: &'a mut Option<Self>,
        content: &Arc<str>,
        mode: RenderMode,
    ) -> &'a mut Self {
        let theme = active_theme();
        match slot {
            Some(layout)
                if layout.mode == mode
                    && layout.theme == theme
                    && (Arc::ptr_eq(&layout.content, content) || layout.content == *content) =>
            {
                // Equal text in a new allocation, such as after a refresh, becomes the identity.
                layout.content = Arc::clone(content);
            }
            _ => {
                *slot = Some(Self {
                    content: Arc::clone(content),
                    mode,
                    theme,
                    // What `content.lines().count()` gives, at half its unoptimized cost.
                    line_count: content.matches('\n').count()
                        + usize::from(!content.is_empty() && !content.ends_with('\n')),
                    lines: Vec::new(),
                    width: 0,
                    rows: Vec::new(),
                    row_starts: vec![0],
                });
            }
        }
        slot.as_mut().unwrap()
    }

    fn wrapped_lines(&self) -> usize {
        self.row_starts.len() - 1
    }

    fn is_fully_wrapped(&self) -> bool {
        self.wrapped_lines() == self.line_count
    }

    /// Wraps for `width`, dropping rows wrapped for another width.
    fn set_width(&mut self, width: u16) {
        if self.width != width {
            self.width = width;
            self.rows.clear();
            self.row_starts = vec![0];
        }
    }

    /// Styles at least the first `line_end` source lines.
    fn style_lines_through(&mut self, line_end: usize) {
        if self.lines.len() < line_end.min(self.line_count) {
            let count = line_end
                .max(self.lines.len() * 2)
                .max(STYLED_LINES_CHUNK)
                .min(self.line_count);
            self.lines = self.mode.first_lines(&self.content, count);
        }
    }

    fn wrap_next_line(&mut self) {
        let next = self.wrapped_lines();
        self.style_lines_through(next + 1);
        self.rows.extend(wrap_line(&self.lines[next], self.width));
        self.row_starts.push(self.rows.len());
    }

    /// Wraps the first `line_end` source lines at `width`.
    fn wrap_lines_through(&mut self, width: u16, line_end: usize) {
        self.set_width(width);
        self.style_lines_through(line_end);
        while self.wrapped_lines() < line_end.min(self.line_count) {
            self.wrap_next_line();
        }
    }

    /// Wraps at `width` until `row_end` rows exist or the document ends.
    fn wrap_rows_through(&mut self, width: u16, row_end: usize) {
        self.set_width(width);
        while self.rows.len() < row_end && !self.is_fully_wrapped() {
            self.wrap_next_line();
        }
    }

    /// Wraps a viewport of `height` rows from `first_row`, plus one more viewport so
    /// scrolling has room, and returns the scroll limit: exact once the document is
    /// fully wrapped, otherwise the furthest scroll the wrapped rows fill.
    fn reveal(&mut self, width: u16, first_row: usize, height: u16) -> ScrollLimit {
        self.wrap_rows_through(width, first_row + 2 * usize::from(height));
        ScrollLimit {
            max_scroll: scroll_max(self.rows.len(), height),
            exact: self.is_fully_wrapped(),
        }
    }
}

/// The furthest a document can scroll as far as its layout has been wrapped.
struct ScrollLimit {
    max_scroll: u16,
    exact: bool,
}

/// One wrapped row as `Paragraph` draws it. Graphemes keep the boundaries and
/// widths the line was segmented with; zero-width ones draw nothing and are left out.
#[derive(Clone)]
pub(super) struct Row {
    text: String,
    // (end byte in `text`, cell width) of each grapheme.
    graphemes: Vec<(u32, u16)>,
    // (first grapheme, span style) of each run of one span's graphemes.
    styles: Vec<(u32, Style)>,
    line_style: Style,
    alignment: Option<Alignment>,
    width: u16,
}

impl Row {
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// This row drawn after `prefix`, such as a label or a hanging indent.
    fn after(self, prefix: &Self) -> Self {
        let bytes = u32::try_from(prefix.text.len()).unwrap();
        let graphemes = u32::try_from(prefix.graphemes.len()).unwrap();
        Self {
            text: format!("{}{}", prefix.text, self.text),
            graphemes: prefix
                .graphemes
                .iter()
                .copied()
                .chain(
                    self.graphemes
                        .iter()
                        .map(|&(end, width)| (end + bytes, width)),
                )
                .collect(),
            styles: prefix
                .styles
                .iter()
                .copied()
                .chain(
                    self.styles
                        .iter()
                        .map(|&(first, style)| (first + graphemes, style)),
                )
                .collect(),
            line_style: self.line_style,
            alignment: self.alignment,
            width: prefix.width + self.width,
        }
    }

    fn offset(&self, width: u16) -> u16 {
        match self.alignment.unwrap_or(Alignment::Left) {
            Alignment::Left => 0,
            Alignment::Center => (width / 2).saturating_sub(self.width / 2),
            Alignment::Right => width.saturating_sub(self.width),
        }
    }

    /// Draws the row the way `Paragraph` draws a wrapped row. An unwrapped
    /// `Paragraph` would truncate a last wide grapheme that overhangs the width,
    /// which wrapping lets through.
    pub(super) fn render(&self, area: Rect, y: u16, highlight: Option<Style>, buf: &mut Buffer) {
        let mut x = self.offset(area.width);
        let mut start = 0;
        let mut runs = self.styles.iter().peekable();
        let mut style = Style::default();
        for (index, &(end, width)) in (0..).zip(&self.graphemes) {
            if let Some(&(_, span_style)) = runs.next_if(|(first, _)| *first == index) {
                // A highlight replaces the line style and patches every span, as
                // the uncached renderer did.
                style = match highlight {
                    Some(highlight) => highlight.patch(span_style.patch(highlight)),
                    None => self.line_style.patch(span_style),
                };
            }
            if let Some(cell) = buf.cell_mut((area.x + x, y)) {
                cell.set_symbol(&self.text[start..end as usize])
                    .set_style(style);
            }
            start = end as usize;
            x += width;
        }
    }
}

/// Splits one line into the rows `Paragraph` with `Wrap { trim: false }` shows for
/// it. This restates `WordWrapper::process_input` from ratatui-widgets 0.3, which
/// ratatui keeps private, so rows can be cached and drawn without rewrapping their
/// line; `wrapped_rows_match_paragraph_wrapping` holds the two together.
pub(super) fn wrap_line(line: &Line<'_>, width: u16) -> Vec<Row> {
    let mut rows = Vec::new();
    // Items are (span index, grapheme, cell width), so rows keep their spans' styles.
    let mut row = Vec::new();
    let mut row_width = 0;
    let mut word = Vec::new();
    let mut word_width = 0;
    let mut whitespace = VecDeque::new();
    let mut whitespace_width = 0;
    let mut after_word = false;
    for (index, span) in line.spans.iter().enumerate() {
        for grapheme in span.styled_graphemes(Style::default()) {
            let is_whitespace = grapheme.is_whitespace();
            let symbol_width = grapheme.symbol.cell_width();
            if symbol_width > width {
                continue;
            }
            if (after_word && is_whitespace)
                || (row.is_empty() && word_width + whitespace_width + symbol_width > width)
            {
                row.extend(whitespace.drain(..));
                row_width += whitespace_width;
                row.append(&mut word);
                row_width += word_width;
                whitespace_width = 0;
                word_width = 0;
            }
            if row_width >= width
                || (symbol_width > 0 && row_width + whitespace_width + word_width >= width)
            {
                let mut remaining = width.saturating_sub(row_width);
                rows.push(mem::take(&mut row));
                row_width = 0;
                while let Some(&(_, _, item_width)) = whitespace.front() {
                    if item_width > remaining {
                        break;
                    }
                    whitespace_width -= item_width;
                    remaining -= item_width;
                    whitespace.pop_front();
                }
                if is_whitespace && whitespace.is_empty() {
                    continue;
                }
            }
            let item = (index, grapheme.symbol, symbol_width);
            if is_whitespace {
                whitespace_width += symbol_width;
                whitespace.push_back(item);
            } else {
                word_width += symbol_width;
                word.push(item);
            }
            after_word = !is_whitespace;
        }
    }
    row.extend(whitespace);
    row.append(&mut word);
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows.into_iter()
        .map(|items| {
            let mut row = Row {
                text: String::new(),
                graphemes: Vec::new(),
                styles: Vec::new(),
                line_style: line.style,
                alignment: line.alignment,
                width: 0,
            };
            let mut current = None;
            for (index, symbol, width) in items {
                if width == 0 {
                    continue;
                }
                if current != Some(index) {
                    let first = u32::try_from(row.graphemes.len()).unwrap();
                    row.styles.push((first, line.spans[index].style));
                    current = Some(index);
                }
                row.text.push_str(symbol);
                row.graphemes
                    .push((u32::try_from(row.text.len()).unwrap(), width));
                row.width += width;
            }
            row
        })
        .collect()
}

/// Wraps a labeled row so its continuation rows hang under the value column, as in
/// `Status     excluded · …`. A label wider than half the row wraps with its value.
pub(super) fn wrap_labeled_line(label: Span<'_>, value: Line<'_>, width: u16) -> Vec<Row> {
    let indent = u16::try_from(label.width()).unwrap_or(u16::MAX);
    if indent == 0 || indent > width / 2 {
        let mut line = value;
        line.spans.insert(0, label);
        return wrap_line(&line, width);
    }
    let label = wrap_line(&Line::from(label), u16::MAX).remove(0);
    let hang = wrap_line(&Line::raw(" ".repeat(usize::from(indent))), u16::MAX).remove(0);
    wrap_line(&value, width - indent)
        .into_iter()
        .enumerate()
        .map(|(index, row)| row.after(if index == 0 { &label } else { &hang }))
        .collect()
}

/// Wraps plain text whose rows hang under their value column: after a label padded by
/// two or more spaces (`Points to  …`), or under their own indentation.
pub(super) fn wrap_labeled_text(text: &str, width: u16) -> Vec<Row> {
    text.lines()
        .flat_map(|line| {
            let value = line.trim_start_matches(' ');
            let mut start = line.len() - value.len();
            if start == 0
                && let Some(end) = value.find("  ")
            {
                start = line.len() - value[end..].trim_start_matches(' ').len();
            }
            wrap_labeled_line(Span::raw(&line[..start]), Line::raw(&line[start..]), width)
        })
        .collect()
}

pub(super) struct LinePrompt {
    pub(super) input: String,
}

pub(super) struct SearchPrompt {
    pub(super) query: String,
}

/// Renders accepted document text; never reads its source path from disk.
pub(super) fn render_document(
    frame: &mut Frame<'_>,
    document: &mut DocumentState,
    area: Rect,
    title: &str,
    about: &str,
    content: &Arc<str>,
    numbered: bool,
) {
    if about.is_empty() {
        render_plain_document(
            frame,
            document,
            area,
            &format!(" {title} "),
            content,
            true,
            numbered,
        );
        return;
    }
    let inner_width = area.width.saturating_sub(2).max(1);
    let max_about_height = area.height.saturating_sub(4);
    let mut displayed_about = about.to_owned();
    let mut lines = Paragraph::new(displayed_about.as_str())
        .wrap(Wrap { trim: false })
        .line_count(inner_width);
    if lines.saturating_add(2) > usize::from(max_about_height) {
        // Keep usage metadata and Contents reachable when the full path would consume the screen.
        displayed_about = about
            .lines()
            .map(|line| {
                if let Some(path) = line.strip_prefix("Path: ") {
                    format!(
                        "Path: {}",
                        truncate_start(path, usize::from(inner_width).saturating_sub(6))
                    )
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        lines = Paragraph::new(displayed_about.as_str())
            .wrap(Wrap { trim: false })
            .line_count(inner_width);
    }
    let about_height = u16::try_from(lines)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(max_about_height);
    let [about_area, _, content_area] = Layout::vertical([
        Constraint::Length(about_height),
        Constraint::Length(1),
        Constraint::Min(3),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(displayed_about)
            .block(
                Block::default()
                    .title(" About ")
                    .title_style(Style::new().fg(active_theme().secondary))
                    .border_style(Style::new().fg(active_theme().dim))
                    .borders(Borders::ALL),
            )
            .wrap(Wrap { trim: false }),
        about_area,
    );
    render_plain_document(
        frame,
        document,
        content_area,
        " Contents ",
        content,
        true,
        numbered,
    );
}

pub(super) fn render_plain_document(
    frame: &mut Frame<'_>,
    document: &mut DocumentState,
    area: Rect,
    title: &str,
    content: &Arc<str>,
    readable: bool,
    numbered: bool,
) {
    let mode = document.render_mode;
    render_lines(
        frame, document, area, title, content, mode, readable, numbered,
    );
}

/// A hook's or plugin's labeled About rows (`summary`) above its file contents, which are never
/// rendered as Markdown, in the same readable column as instruction previews.
pub(super) fn render_about_and_contents(
    frame: &mut Frame<'_>,
    summary: &str,
    content: &Arc<str>,
    document: &mut DocumentState,
    area: Rect,
) {
    let rows = wrap_labeled_text(summary, area.width.saturating_sub(2));
    let [about_area, _, contents_area] = Layout::vertical([
        Constraint::Length((rows.len() as u16 + 2).min(area.height / 2)),
        Constraint::Length(1),
        Constraint::Min(3),
    ])
    .areas(area);
    render_about_box(frame, &rows, about_area, "enter");
    render_raw_document(frame, document, contents_area, " Contents ", content, true);
}

/// Draws pre-wrapped About rows in their bordered box. When they overflow it, the last
/// row says how many are hidden and which key (`show_all_key`) shows every field.
pub(super) fn render_about_box(
    frame: &mut Frame<'_>,
    rows: &[Row],
    area: Rect,
    show_all_key: &str,
) {
    let block = Block::default()
        .title(" About ")
        .title_style(Style::new().fg(active_theme().secondary))
        .border_style(Style::new().fg(active_theme().dim))
        .borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(inner.height);
    let shown = if rows.len() > height {
        height.saturating_sub(1)
    } else {
        rows.len()
    };
    for (row, y) in rows[..shown].iter().zip(inner.top()..) {
        row.render(inner, y, None, frame.buffer_mut());
    }
    if shown < rows.len() && height > 0 {
        frame.render_widget(
            Paragraph::new(format!(
                "+{} more rows · {show_all_key} shows every field",
                rows.len() - shown
            ))
            .style(Style::new().fg(active_theme().muted)),
            Rect::new(inner.x, inner.y + shown as u16, inner.width, 1),
        );
    }
}

/// Renders text verbatim whatever the document's render mode, such as JSON or a diff.
/// `readable` gives it the centered readable column that instruction previews use.
pub(super) fn render_raw_document(
    frame: &mut Frame<'_>,
    document: &mut DocumentState,
    area: Rect,
    title: &str,
    content: &Arc<str>,
    readable: bool,
) {
    render_lines(
        frame,
        document,
        area,
        title,
        content,
        RenderMode::Raw,
        readable,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_lines(
    frame: &mut Frame<'_>,
    document: &mut DocumentState,
    area: Rect,
    title: &str,
    content: &Arc<str>,
    mode: RenderMode,
    readable: bool,
    numbered: bool,
) {
    let block = Block::default()
        .title(title)
        .title_style(Style::new().fg(active_theme().secondary))
        .border_style(Style::new().fg(active_theme().dim))
        .borders(Borders::ALL);
    let inner = block.inner(area);
    let width = if readable {
        inner.width.min(READABLE_WIDTH)
    } else {
        inner.width
    };
    let x = if numbered {
        inner.x
    } else {
        inner.x + inner.width.saturating_sub(width) / 2
    };
    let readable_area = Rect::new(x, inner.y, width, inner.height);
    let highlighted = document.highlighted_line();
    let layout = DocumentLayout::cached(&mut document.layout, content, mode);
    let number_width = layout.line_count.max(1).to_string().len().max(3);
    let gutter_width = if numbered {
        u16::try_from(number_width)
            .unwrap_or(u16::MAX)
            .saturating_add(3)
            .min(readable_area.width.saturating_sub(1))
    } else {
        0
    };
    let [gutter_area, content_area] =
        Layout::horizontal([Constraint::Length(gutter_width), Constraint::Min(1)])
            .areas(readable_area);
    let limit = layout.reveal(
        content_area.width.max(1),
        usize::from(document.scroll),
        content_area.height,
    );
    document.document_width = content_area.width.max(1);
    document.document_height = content_area.height;
    // Field by field: `layout` still borrows `document.layout` for the rows below.
    document.max_scroll = limit.max_scroll;
    document.max_scroll_is_partial = !limit.exact;
    document.scroll = document.scroll.min(document.max_scroll);
    let first_row = usize::from(document.scroll);
    let end_row = (first_row + usize::from(content_area.height)).min(layout.rows.len());
    let mut line = layout
        .row_starts
        .partition_point(|start| *start <= first_row)
        .saturating_sub(1);
    let highlight = Style::new()
        .fg(active_theme().background)
        .bg(active_theme().warning);
    let prompt_area = (document.search.is_some() || document.line_prompt.is_some())
        .then(|| prompt_area(frame.area()));
    let mut gutter = Vec::new();
    frame.render_widget(block, area);
    for (y, row_index) in (content_area.y..).zip(first_row..end_row) {
        while layout.row_starts[line + 1] <= row_index {
            line += 1;
        }
        let highlighted = highlighted == Some(line + 1);
        let row = &layout.rows[row_index];
        if highlighted && let Some(&(_, last_width)) = row.graphemes.last() {
            let x = content_area.x + row.offset(content_area.width);
            let last = x + row.width - last_width;
            document.highlight_drawn |= prompt_area.is_none_or(|area| {
                !area.contains((x, y).into()) || !area.contains((last, y).into())
            });
        }
        row.render(
            content_area,
            y,
            highlighted.then_some(highlight),
            frame.buffer_mut(),
        );
        if numbered {
            let label = if row_index == layout.row_starts[line] {
                format!("{:>number_width$} │ ", line + 1)
            } else {
                format!("{:number_width$} │ ", "")
            };
            gutter.push(Line::styled(label, Style::new().fg(active_theme().muted)));
        }
    }
    if numbered {
        frame.render_widget(Paragraph::new(gutter), gutter_area);
    }
}

/// How an Info panel lays out its text.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum InfoLayout {
    /// Prose wrapped in a narrow panel.
    Prose,
    /// Labeled rows (`Status     runs`) hanging under their value column, then
    /// preformatted text such as a hook file's JSON. The panel widens to the longest
    /// row, up to the screen width.
    Labeled,
}

pub(super) fn render_info(
    frame: &mut Frame<'_>,
    document: &mut DocumentState,
    screen: Rect,
    title: &str,
    text: &str,
    layout: InfoLayout,
) {
    let (area, wrapped_lines) = info_panel_geometry(screen, text, layout);
    let block = Block::default()
        .title(format!(" mdmanager · {title} "))
        .title_style(
            Style::new()
                .fg(active_theme().primary)
                .add_modifier(Modifier::BOLD),
        )
        .border_style(Style::new().fg(active_theme().primary))
        .style(Style::new().bg(active_theme().surface_raised))
        .borders(Borders::ALL);
    let inner = block.inner(area);
    let [content_area, controls_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(inner);
    let text_area = Rect::new(
        content_area.x.saturating_add(2),
        content_area.y.saturating_add(1),
        content_area.width.saturating_sub(4),
        content_area.height.saturating_sub(2),
    );
    document.max_scroll = wrapped_lines.saturating_sub(text_area.height);
    document.scroll = document.scroll.min(document.max_scroll);
    frame.render_widget(block, area);
    match layout {
        InfoLayout::Prose => frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .scroll((document.scroll, 0)),
            text_area,
        ),
        InfoLayout::Labeled => {
            let rows = wrap_labeled_text(text, text_area.width.max(1));
            for (row, y) in rows
                .iter()
                .skip(usize::from(document.scroll))
                .zip(text_area.top()..text_area.bottom())
            {
                row.render(text_area, y, None, frame.buffer_mut());
            }
        }
    }
    let controls = if document.max_scroll > 0 {
        "↑↓ scroll · Shift+↑/↓ page · Esc back"
    } else {
        "Esc back"
    };
    frame.render_widget(
        Paragraph::new(controls)
            .block(Block::default().borders(Borders::TOP))
            .alignment(Alignment::Center)
            .style(Style::new().fg(active_theme().muted)),
        controls_area,
    );
}

fn scroll_max(line_count: usize, height: u16) -> u16 {
    u16::try_from(line_count)
        .unwrap_or(u16::MAX)
        .saturating_sub(height)
}

pub(super) fn pad_right(value: &str, width: usize) -> String {
    let padding = width.saturating_sub(UnicodeWidthStr::width(value));
    format!("{value}{}", " ".repeat(padding))
}

pub(super) fn fit_column(value: &str, width: usize) -> String {
    pad_right(&truncate_end(value, width), width)
}

pub(super) fn truncate_start(value: &str, width: usize) -> String {
    if UnicodeWidthStr::width(value) <= width {
        return value.to_owned();
    }
    if width <= 1 {
        return "…".repeat(width);
    }
    let mut suffix = String::new();
    let mut used = 1;
    for character in value.chars().rev() {
        let character_width = character.width().unwrap_or(0);
        if used + character_width > width {
            break;
        }
        suffix.insert(0, character);
        used += character_width;
    }
    format!("…{suffix}")
}

pub(super) fn truncate_end(value: &str, width: usize) -> String {
    if UnicodeWidthStr::width(value) <= width {
        return value.to_owned();
    }
    if width <= 1 {
        return "…".repeat(width);
    }
    let mut prefix = String::new();
    let mut used = 1;
    for character in value.chars() {
        let character_width = character.width().unwrap_or(0);
        if used + character_width > width {
            break;
        }
        prefix.push(character);
        used += character_width;
    }
    format!("{prefix}…")
}

pub(super) fn bounded(area: Rect, max_width: u16, max_height: u16) -> Rect {
    let [vertical] = Layout::vertical([Constraint::Length(area.height.min(max_height))])
        .flex(Flex::Center)
        .areas(area);
    let [centered] = Layout::horizontal([Constraint::Length(area.width.min(max_width))])
        .flex(Flex::Center)
        .areas(vertical);
    centered
}

pub(super) fn bounded_around(screen: Rect, anchor: Rect, max_width: u16, max_height: u16) -> Rect {
    let width = screen.width.min(max_width);
    let height = screen.height.min(max_height);
    let center_x = anchor.x.saturating_add(anchor.width / 2);
    let center_y = anchor.y.saturating_add(anchor.height / 2);
    let max_x = screen.x.saturating_add(screen.width.saturating_sub(width));
    let max_y = screen
        .y
        .saturating_add(screen.height.saturating_sub(height));
    Rect::new(
        center_x.saturating_sub(width / 2).clamp(screen.x, max_x),
        center_y.saturating_sub(height / 2).clamp(screen.y, max_y),
        width,
        height,
    )
}

pub(super) fn info_panel_geometry(screen: Rect, text: &str, layout: InfoLayout) -> (Rect, u16) {
    // The panel's text sits inside its border and two columns of padding on each side.
    let max_width = match layout {
        InfoLayout::Prose => 88,
        InfoLayout::Labeled => text
            .lines()
            .map(|line| u16::try_from(line.width()).unwrap_or(u16::MAX))
            .max()
            .unwrap_or(0)
            .saturating_add(6)
            .max(88),
    };
    let text_width = screen.width.min(max_width).saturating_sub(6).max(1);
    let wrapped_lines = u16::try_from(match layout {
        InfoLayout::Prose => Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .line_count(text_width),
        InfoLayout::Labeled => wrap_labeled_text(text, text_width).len(),
    })
    .unwrap_or(u16::MAX);
    let max_height = screen.height.saturating_sub(4).clamp(8, 30);
    let height = wrapped_lines.saturating_add(6).max(8).min(max_height);
    (bounded(screen, max_width, height), wrapped_lines)
}

impl DocumentState {
    /// The highlighted line number while its highlight lasts.
    fn highlighted_line(&self) -> Option<usize> {
        self.highlighted_line.and_then(|(line, started)| {
            (started.elapsed() < LINE_HIGHLIGHT_DURATION).then_some(line)
        })
    }

    /// Drops an expired highlight even while the document is hidden, and reports
    /// whether the screen still shows it, so the session redraws once to remove it.
    pub(super) fn expire_highlight(&mut self) -> bool {
        let expired = self.highlighted_line.is_some() && self.highlighted_line().is_none();
        if expired {
            self.highlighted_line = None;
        }
        expired && self.highlight_drawn
    }

    /// Records that the screen shows no highlighted row: at the start of each
    /// frame, before document renders mark one, and when an overlay masks it.
    pub(super) fn hide_highlight(&mut self) {
        self.highlight_drawn = false;
    }

    fn set_scroll_limit(&mut self, limit: &ScrollLimit) {
        self.max_scroll = limit.max_scroll;
        self.max_scroll_is_partial = !limit.exact;
    }

    /// Forgets the last frame's partial scroll limit. Each frame starts here, and a
    /// document render that wraps only part of its document sets it again.
    pub(super) fn reset_partial_scroll_limit(&mut self) {
        self.max_scroll_is_partial = false;
    }

    /// Scrolls down by `rows` within the last layout's limit, and reports whether
    /// the next key needs a new layout first: past a limit that covers only the rows
    /// wrapped so far, the scroll moves on and that layout wraps further and clamps.
    pub(super) fn scroll_down(&mut self, rows: u16) -> bool {
        let scroll = self.scroll.saturating_add(rows);
        if self.max_scroll_is_partial && scroll >= self.max_scroll {
            self.scroll = scroll;
            return true;
        }
        self.scroll = scroll.min(self.max_scroll);
        false
    }

    pub(super) fn go_to_line(&mut self, text: &Arc<str>, input: String) -> (bool, String) {
        let layout = DocumentLayout::cached(&mut self.layout, text, self.render_mode);
        let count = layout.line_count;
        if count == 0 {
            return (false, "Document has no lines".into());
        }
        let Ok(line) = input.parse::<usize>() else {
            return (false, format!("Line must be between 1 and {count}"));
        };
        if line == 0 || line > count {
            return (false, format!("Line must be between 1 and {count}"));
        }
        let width = self.document_width.max(1);
        layout.wrap_lines_through(width, line);
        let scroll = u16::try_from(layout.row_starts[line - 1])
            .unwrap_or(u16::MAX)
            .saturating_sub(self.document_height / 2);
        let limit = layout.reveal(width, usize::from(scroll), self.document_height);
        self.set_scroll_limit(&limit);
        self.scroll = scroll.min(self.max_scroll);
        self.highlighted_line = Some((line, Instant::now()));
        (true, format!("Line {line}"))
    }

    pub(super) fn apply_search(
        &mut self,
        text: &Arc<str>,
        query: String,
        raw: bool,
    ) -> Option<(bool, String)> {
        if query.is_empty() {
            return None;
        }
        let needle = query.to_lowercase();
        let lines = text.lines().collect::<Vec<_>>();
        if lines.is_empty() {
            return None;
        }
        let width = self.document_width.max(1);
        let mode = if raw {
            RenderMode::Raw
        } else {
            self.render_mode
        };
        let layout = DocumentLayout::cached(&mut self.layout, text, mode);
        // Matches can sit anywhere, so search lays out the whole document.
        layout.wrap_lines_through(width, layout.line_count);
        let limit = layout.reveal(width, 0, self.document_height);
        let displayed = &layout.lines;
        let matches = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                line.to_lowercase().find(&needle)?;
                let visible = displayed[index].to_string();
                let Some(match_start) = visible.to_lowercase().find(&needle) else {
                    return Some(layout.row_starts[index]);
                };
                let match_end = match_start + needle.len();
                let mut folded_bytes = 0;
                let end = visible.char_indices().find_map(|(byte, character)| {
                    folded_bytes += character.to_lowercase().map(char::len_utf8).sum::<usize>();
                    (folded_bytes >= match_end).then_some(byte + character.len_utf8())
                })?;
                let within_line = Paragraph::new(&visible[..end])
                    .wrap(Wrap { trim: false })
                    .line_count(width)
                    .saturating_sub(1);
                Some(layout.row_starts[index] + within_line)
            })
            .collect::<Vec<_>>();
        self.set_scroll_limit(&limit);
        // The last match can lie below the maximum viewport origin. Retain its
        // identity so repeating search advances even when scrolling was clamped.
        let after = self
            .last_search
            .as_ref()
            .filter(|(previous, offset)| {
                previous == &needle
                    && self.scroll
                        == u16::try_from(*offset)
                            .unwrap_or(u16::MAX)
                            .min(self.max_scroll)
            })
            .map_or(usize::from(self.scroll), |(_, offset)| *offset);
        let found = matches
            .iter()
            .copied()
            .find(|offset| *offset > after)
            .or_else(|| matches.first().copied());
        if let Some(offset) = found {
            self.last_search = Some((needle, offset));
            self.scroll = u16::try_from(offset)
                .unwrap_or(u16::MAX)
                .min(self.max_scroll);
            Some((true, format!("Found “{query}”")))
        } else {
            Some((false, format!("No match for “{query}”")))
        }
    }
}

pub(super) fn relative_message(project_root: &Path, message: &str) -> String {
    message.replace(
        &project_root.display().to_string(),
        project_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("."),
    )
}

fn prompt_area(screen: Rect) -> Rect {
    bounded(screen, 68, 5)
}

pub(super) fn render_search(frame: &mut Frame<'_>, document: &DocumentState) {
    let query = &document.search.as_ref().unwrap().query;
    let area = prompt_area(frame.area());
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(format!("Search: {}_\nenter find · esc cancel", query)).block(
            Block::default()
                .title(" Find in document ")
                .title_style(
                    Style::new()
                        .fg(active_theme().primary)
                        .add_modifier(Modifier::BOLD),
                )
                .border_style(Style::new().fg(active_theme().primary))
                .style(Style::new().bg(active_theme().surface_raised))
                .borders(Borders::ALL),
        ),
        area,
    );
}

pub(super) fn render_line_prompt(frame: &mut Frame<'_>, document: &DocumentState) {
    let input = &document.line_prompt.as_ref().unwrap().input;
    let area = prompt_area(frame.area());
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(format!("Go to line: {input}_\nenter go · esc cancel")).block(
            Block::default()
                .title(" Go to line ")
                .title_style(
                    Style::new()
                        .fg(active_theme().primary)
                        .add_modifier(Modifier::BOLD),
                )
                .border_style(Style::new().fg(active_theme().primary))
                .style(Style::new().bg(active_theme().surface_raised))
                .borders(Borders::ALL),
        ),
        area,
    );
}

/// Returns a submitted search query; editing and cancellation remain in document state.
pub(super) fn handle_search_key(document: &mut DocumentState, key: KeyEvent) -> Option<String> {
    match key.code {
        KeyCode::Esc => document.search = None,
        KeyCode::Backspace => {
            document.search.as_mut().unwrap().query.pop();
        }
        KeyCode::Enter => {
            let query = document.search.take().unwrap().query;
            return Some(query);
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            document.search.as_mut().unwrap().query.push(character);
        }
        _ => {}
    }
    None
}

/// Returns a submitted line number; App supplies the current numbered document.
pub(super) fn handle_line_prompt_key(
    document: &mut DocumentState,
    key: KeyEvent,
) -> Option<String> {
    match key.code {
        KeyCode::Esc => document.line_prompt = None,
        KeyCode::Backspace => {
            document.line_prompt.as_mut().unwrap().input.pop();
        }
        KeyCode::Enter => {
            let input = document.line_prompt.take().unwrap().input;
            return Some(input);
        }
        KeyCode::Char(character) if character.is_ascii_digit() => {
            document.line_prompt.as_mut().unwrap().input.push(character);
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::tests::{draw_at, fixture};
    use super::super::*;
    use super::prompt_area;
    use std::fs;

    #[test]
    fn document_navigation_reveals_matches_and_page_boundaries() {
        let (_home, repository, _paths, mut app) = fixture();
        let content = format!(
            "FIRST-BOUNDARY\n{}\nneedle-alpha\n{} needle-beta\n{}\nneedle-gamma\nLAST-BOUNDARY",
            "**ordinary** line\n".repeat(40),
            "**İ界 wrapped words** ".repeat(300),
            "**ordinary** line\n".repeat(40),
        );
        fs::write(repository.path().join("AGENTS.md"), content).unwrap();
        app.reload_from_disk();
        app.open(View::File {
            title: "AGENTS.md".into(),
            path: repository.path().join("AGENTS.md"),
            about: "Project file".into(),
        });
        let page_down = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
        for mode in [RenderMode::Markdown, RenderMode::Raw] {
            app.document.render_mode = mode;
            app.document.scroll = 0;
            assert!(draw_at(&mut app, 80, 20).contains("FIRST-BOUNDARY"));
            // Held keys share one layout until a key passes the rows wrapped so far;
            // the session then lays out again, as here, before the next key. Every
            // page moves a full page until the document's end.
            for pages in 1..=100 {
                if handle_key(&mut app, page_down) == SessionAction::Continue {
                    draw_at(&mut app, 80, 20);
                }
                let at_end = !app.document.max_scroll_is_partial
                    && app.document.scroll == app.document.max_scroll;
                assert!(
                    at_end || app.document.scroll == pages * PAGE_LINES,
                    "page {pages}"
                );
            }
            assert!(draw_at(&mut app, 80, 20).contains("LAST-BOUNDARY"));
            handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
            assert!(draw_at(&mut app, 80, 20).contains("LAST-BOUNDARY"));
            for _ in 0..100 {
                handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
            }
            assert!(draw_at(&mut app, 80, 20).contains("FIRST-BOUNDARY"));
            handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
            assert!(draw_at(&mut app, 80, 20).contains("FIRST-BOUNDARY"));
            for expected in [
                "needle-alpha",
                "needle-beta",
                "needle-gamma",
                "needle-alpha",
            ] {
                app.apply_search("NEEDLE".into());
                let screen = draw_at(&mut app, 80, 20);
                assert!(screen.contains(expected), "{expected} missing: {screen}");
            }
        }
    }

    #[test]
    fn go_to_line_centers_and_highlights_the_source_line() {
        let (_home, repository, _paths, mut app) = fixture();
        let content = (1..=100)
            .map(|line| match line {
                20 | 22 => "```".into(),
                21 => "# verbatim code".into(),
                1..=70 => format!("## {}", "**wrapped words** ".repeat(12)),
                _ => format!("line {line}"),
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(repository.path().join("AGENTS.md"), content).unwrap();
        app.reload_from_disk();
        app.open(View::File {
            title: "AGENTS.md".into(),
            path: repository.path().join("AGENTS.md"),
            about: "Project file".into(),
        });
        draw_at(&mut app, 80, 24);

        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        );
        assert!(draw_at(&mut app, 80, 24).contains("Go to line: _"));
        for digit in ['8', '0'] {
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(digit), KeyModifiers::NONE),
            );
        }
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(app.document.scroll > 0);
        assert!(matches!(app.document.highlighted_line, Some((80, _))));
        let screen = draw_at(&mut app, 80, 24);
        let row = screen
            .lines()
            .find(|line| line.contains("line 80"))
            .unwrap();
        assert_eq!(row.split('│').nth(1).unwrap().trim(), "80");

        // A highlight changes the screen only when it expires: shown, its expiry
        // redraws once; masked by Help or hidden by an overlay, expiry only drops it.
        assert!(!app.animating());
        let expired = Instant::now() - Duration::from_secs(2);
        app.document.highlighted_line = Some((80, expired));
        assert!(app.document.expire_highlight());

        // Scroll the highlighted text under the search box, leaving its gutter outside it.
        let highlighted_y = screen
            .lines()
            .position(|row| row.contains("line 80"))
            .unwrap();
        let prompt_y = usize::from(prompt_area(Rect::new(0, 0, 80, 24)).y + 2);
        app.document.scroll = (usize::from(app.document.scroll) + highlighted_y - prompt_y) as u16;
        app.document.highlighted_line = Some((80, Instant::now()));
        assert!(draw_at(&mut app, 80, 24).contains("line 80"));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        );
        let covered = draw_at(&mut app, 80, 24);
        assert!(covered.contains("Find in document"));
        assert!(!covered.contains("line 80"));
        app.document.highlighted_line = Some((80, expired));
        assert!(!app.document.expire_highlight());
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        for hide in [|app: &mut App| app.help = true, App::open_theme_picker] {
            app.document.highlighted_line = Some((80, Instant::now()));
            hide(&mut app);
            draw_at(&mut app, 80, 24);
            app.document.highlighted_line = Some((80, expired));
            assert!(!app.document.expire_highlight());
            assert!(app.document.highlighted_line.is_none());
            app.help = false;
        }
    }

    #[test]
    fn wrapped_rows_match_paragraph_wrapping() {
        use ratatui::buffer::Buffer;
        use ratatui::text::Span;
        use ratatui::widgets::Widget;

        let bold = Style::new().add_modifier(Modifier::BOLD);
        let lines = [
            Line::default(),
            Line::raw("   "),
            Line::raw("  leading and trailing  "),
            Line::raw("a  b   c    d supercalifragilisticexpialidocious end"),
            Line::raw("漢字かな交じり文 wide ｶﾞｷﾞ and e\u{301}combining 👍🏽 emoji"),
            Line::raw("no\u{a0}break\u{a0}space and zero\u{200b}width\u{200b}space"),
            Line::raw("A\t\u{301}BC after a filtered tab"),
            Line::from(vec![
                Span::styled("hel", bold),
                Span::raw("lo wor"),
                Span::styled("ld  again ", Style::new().fg(Color::Red)),
                Span::raw("and again"),
            ])
            .style(Style::new().fg(Color::Blue)),
        ];
        for line in &lines {
            for width in 1..=16 {
                let expected_rows = Paragraph::new(line.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(width);
                let rows = super::wrap_line(line, width);
                assert_eq!(rows.len(), expected_rows, "{line} at {width}");
                let area = Rect::new(0, 0, width, u16::try_from(rows.len()).unwrap());
                let mut expected = Buffer::empty(area);
                Paragraph::new(line.clone())
                    .wrap(Wrap { trim: false })
                    .render(area, &mut expected);
                let mut actual = Buffer::empty(area);
                for (y, row) in (0..).zip(&rows) {
                    row.render(area, y, None, &mut actual);
                }
                assert_eq!(actual, expected, "{line} at {width}");

                // The uncached highlight patched every span and replaced the line style.
                let highlight = Style::new().fg(Color::Black).bg(Color::Yellow);
                let mut highlighted = line.clone();
                for span in &mut highlighted.spans {
                    span.style = span.style.patch(highlight);
                }
                let mut expected = Buffer::empty(area);
                Paragraph::new(highlighted.style(highlight))
                    .wrap(Wrap { trim: false })
                    .render(area, &mut expected);
                let mut actual = Buffer::empty(area);
                for (y, row) in (0..).zip(&rows) {
                    row.render(area, y, Some(highlight), &mut actual);
                }
                assert_eq!(actual, expected, "highlighted {line} at {width}");
            }
        }
    }

    #[test]
    fn markdown_styles_preserve_source_rows_and_code_bytes() {
        let source = "# Heading\n## Heading\n### Heading\n\n- **bold** and *italic* with `code`\n  - nested\n\n7. ordered\n3. retained\n\n[link](https://example.com)\n```rust\n# **verbatim**\n\n  indented\n```\nlast\n`multi\nline`";
        let lines = RenderMode::Markdown.first_lines(source, usize::MAX);
        assert_eq!(lines.len(), source.lines().count());
        for (row, bold) in [(0, true), (1, true), (2, false)] {
            assert_eq!(lines[row].spans.len(), 1);
            let span = &lines[row].spans[0];
            assert!(!span.content.starts_with('#'));
            assert_eq!(span.style.fg, Some(active_theme().primary));
            assert_eq!(span.style.add_modifier.contains(Modifier::BOLD), bold);
        }
        assert!(lines[3].spans.is_empty());
        assert_eq!(lines[4].spans[0].content, "• ");
        for modifier in [Modifier::BOLD, Modifier::ITALIC] {
            assert!(
                lines[4]
                    .spans
                    .iter()
                    .any(|span| span.style.add_modifier.contains(modifier))
            );
        }
        assert!(
            lines[4]
                .spans
                .iter()
                .any(|span| span.style.fg == Some(active_theme().muted)
                    && !span.content.contains('`'))
        );
        assert_eq!(lines[5].spans[0].content, "  • ");
        for row in [7, 8] {
            assert!(
                lines[row].to_string().starts_with(
                    source
                        .lines()
                        .nth(row)
                        .unwrap()
                        .split_whitespace()
                        .next()
                        .unwrap()
                )
            );
        }
        assert!(
            lines[10]
                .spans
                .last()
                .unwrap()
                .style
                .add_modifier
                .contains(Modifier::DIM)
        );
        for row in [11, 15] {
            assert!(lines[row].spans.is_empty());
        }
        for row in [12, 13, 14] {
            assert_eq!(
                lines[row].to_string(),
                format!("    {}", source.lines().nth(row).unwrap())
            );
            assert_eq!(lines[row].style.fg, Some(active_theme().muted));
        }
        for row in [17, 18] {
            assert_eq!(lines[row].spans.len(), 1);
            assert_eq!(lines[row].spans[0].style.fg, Some(active_theme().muted));
            assert_eq!(
                lines[row].to_string(),
                source.lines().nth(row).unwrap().trim_matches('`')
            );
        }
        assert_eq!(
            RenderMode::Raw
                .first_lines(source, usize::MAX)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            source.lines().collect::<Vec<_>>()
        );
    }

    #[test]
    fn long_info_is_height_capped_and_scrollable() {
        let (_home, _repository, _paths, mut app) = fixture();
        app.open(View::Info {
            kind: DiagnosticKind::General,
            title: "Configuration error".into(),
            text: (1..=80)
                .map(|line| format!("error detail {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        });

        let screen = draw_at(&mut app, 160, 50);
        assert!(screen.contains("error detail 1"));
        assert!(!screen.contains("error detail 80"));
        for _ in 0..80 {
            handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        }
        assert!(draw_at(&mut app, 160, 50).contains("error detail 80"));
    }

    #[test]
    fn numbered_viewport_follows_wrapped_rows_at_every_scroll() {
        let (_home, repository, _paths, mut app) = fixture();
        let content = (1..=60)
            .map(|line| {
                if line % 3 == 0 {
                    format!("**L{line}** ").repeat(30)
                } else {
                    format!("L{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(repository.path().join("AGENTS.md"), content).unwrap();
        app.reload_from_disk();
        app.open(View::File {
            title: "AGENTS.md".into(),
            path: repository.path().join("AGENTS.md"),
            about: "Project file".into(),
        });
        // Mode and width changes must relayout: each visible row carries only
        // its own line's tokens beside the right gutter number or a continuation.
        for (mode, width) in [
            (RenderMode::Markdown, 80),
            (RenderMode::Raw, 80),
            (RenderMode::Raw, 54),
            (RenderMode::Markdown, 54),
        ] {
            app.document.render_mode = mode;
            app.document.scroll = 0;
            let mut previous_rows = Vec::new();
            // Down moves one row per draw until the end, growing the wrapped rows
            // as the viewport nears their end.
            loop {
                let screen = draw_at(&mut app, width, 24);
                let rows = screen
                    .lines()
                    .skip_while(|row| !row.contains("Contents"))
                    .skip(1)
                    .take_while(|row| !row.contains('└'))
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                // One scroll step moves the viewport by exactly one wrapped row.
                if app.document.scroll > 0 {
                    assert_eq!(rows[..rows.len() - 1], previous_rows[1..], "{screen}");
                }
                let mut current = None;
                let mut last = None;
                for row in &rows {
                    let mut parts = row.split('│').skip(1);
                    let number = parts.next().unwrap().trim();
                    let text = parts.next().unwrap().trim();
                    if !number.is_empty() {
                        let number = number.parse::<usize>().unwrap();
                        if let Some(previous) = current {
                            assert_eq!(number, previous + 1, "{screen}");
                        }
                        current = Some(number);
                    }
                    assert!(!text.is_empty(), "{screen}");
                    assert!(mode == RenderMode::Raw || !text.contains('*'), "{screen}");
                    for token in text.split_whitespace() {
                        let token = token.trim_matches('*');
                        let line = current.unwrap_or_else(|| token[1..].parse::<usize>().unwrap());
                        assert_eq!(token, format!("L{line}"), "{screen}");
                        last = Some(line);
                    }
                }
                let scroll = app.document.scroll;
                handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                if app.document.scroll == scroll {
                    assert!(scroll > 0);
                    assert!(!app.document.max_scroll_is_partial);
                    assert_eq!(last, Some(60), "{screen}");
                    break;
                }
                previous_rows = rows;
            }
        }
    }
}
