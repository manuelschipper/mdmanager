//! The TUI Hooks page: the hook report as a grid, one row per hook and one column per runtime
//! whose hooks mdmanager models, with the selected cell's preview. Also owns the hook preview
//! the Context page's HOOKS block shows, so a hook reads the same on both pages.
//!
//! Narrow grids shorten status words (`HookStatus::short_label`) and head Antigravity's column
//! `Agy` before they cut hook names. Read-only, like every hook surface.

use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, HighlightSpacing, List, ListItem, ListState, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::active_theme;
use super::document::{
    DocumentState, bounded, pad_right, render_about_and_contents, truncate_end, wrap_line,
};
use crate::context::ContextRuntime;
use crate::context::hook_report::{
    HookFile, HookReport, HookRow, HookStatus, RuntimeHook, RuntimeHooks,
};

/// Columns between the grid's label and runtime columns.
const HOOK_GRID_GAP: usize = 2;
/// The fewest hook-name columns the grid keeps before it shortens status words.
const HOOK_GRID_FULL_LABEL_WIDTH: usize = 12;
/// The selection marker before each grid row.
const HOOK_GRID_MARKER: &str = "▸ ";

/// A hook preview: the title Enter shows, labeled About rows, and the files' raw text.
pub(super) struct HookPreview {
    pub(super) title: String,
    pub(super) summary: String,
    pub(super) content: Arc<str>,
}

/// What a runtime does with one hook, shown beside the Hooks grid, beside the Context page's
/// HOOKS block and by Enter on either: its status, each problem sentence with its fix, then
/// every copy with its event, matcher, the runtime's own name when it differs from the row's,
/// file, origin, command and status, then the text of each file a copy is in.
pub(super) fn hook_preview(hooks: &RuntimeHooks, hook: &RuntimeHook) -> HookPreview {
    let runtime = hooks.runtime.label();
    let mut lines = vec![
        format!("Hook       {}", hook.label()),
        format!("Runtime    {runtime}"),
        format!("Status     {}", hook.status().label()),
    ];
    lines.extend(
        hook.problems()
            .iter()
            .map(|problem| format!("Problem    {}", problem.sentence())),
    );
    lines.push("Ownership  reported only · mdmanager never edits hooks".into());
    for (number, copy) in hook.copies.iter().enumerate() {
        let matcher = copy
            .matcher
            .as_ref()
            .map_or_else(String::new, |matcher| format!(" [{matcher}]"));
        lines.push(format!(
            "{:<11}{}{matcher} · {}",
            format!("Copy {}", number + 1),
            copy.event,
            copy.status().label()
        ));
        if let Some(name) = copy.name.as_ref().filter(|name| **name != hook.name) {
            lines.push(format!("Name       {name}"));
        }
        lines.push(format!("File       {} · {}", copy.display, copy.origin));
        lines.push(format!("Command    {}", copy.command));
        for gate in copy.gate.iter().chain(&copy.also) {
            lines.push(format!(
                "Reason     {} · {}",
                gate.status.label(),
                gate.reason
            ));
            lines.push(format!("Fix        {}", gate.fix));
        }
        if let Some(note) = &copy.note {
            lines.push(format!("Note       {note}"));
        }
    }
    HookPreview {
        title: format!("{runtime} hook · {}", hook.label()),
        summary: lines.join("\n"),
        content: hook_files_content(hooks, hook),
    }
}

/// The text of each hook file `hook` has a copy in, headed by its path when there are several.
fn hook_files_content(hooks: &RuntimeHooks, hook: &RuntimeHook) -> Arc<str> {
    let mut files: Vec<&HookFile> = Vec::new();
    for copy in &hook.copies {
        if let Some(file) = hooks.file(&copy.path)
            && !files.iter().any(|known| known.path == file.path)
        {
            files.push(file);
        }
    }
    match files[..] {
        [file] => file.content.clone(),
        _ => files
            .iter()
            .map(|file| format!("── {} ──\n{}", file.display, file.content))
            .collect::<Vec<_>>()
            .join("\n\n")
            .into(),
    }
}

/// The preview of the grid cell at `row` and `column`: the hook's, or what the runtime lacks.
pub(super) fn hook_cell_preview(
    report: &HookReport,
    row: usize,
    column: usize,
) -> Option<HookPreview> {
    let runtime = report.runtimes.get(column)?;
    let rows = report.rows();
    let Some(row) = rows.get(row) else {
        // With no hooks anywhere, the one placeholder row previews each runtime's emptiness.
        return rows.is_empty().then(|| empty_runtime_preview(runtime));
    };
    match row.cells[column] {
        Some(hook) => Some(hook_preview(runtime, hook)),
        None if runtime.hooks.is_empty() => Some(empty_runtime_preview(runtime)),
        None => {
            let name = runtime.runtime.label();
            Some(HookPreview {
                title: format!("{name} hook · {}", row.label),
                summary: format!(
                    "Hook       {}\nRuntime    {name}\nStatus     —\nWhy        {name} registers no {} hook for this folder.",
                    row.label, row.label
                ),
                content: Arc::from(""),
            })
        }
    }
}

fn empty_runtime_preview(runtime: &RuntimeHooks) -> HookPreview {
    let name = runtime.runtime.label();
    HookPreview {
        title: format!("{name} hooks"),
        summary: format!(
            "Runtime    {name}\nHooks      none\nWhy        {name} registers no hooks for this folder."
        ),
        content: Arc::from(""),
    }
}

/// The grid cell's text: the hook's status word, `—` when the runtime lacks this hook, or
/// `none` when the runtime has no hooks at all.
fn hook_cell_text(cell: Option<&RuntimeHook>, runtime: &RuntimeHooks, short: bool) -> String {
    match cell {
        Some(hook) if short => hook.status().short_label(),
        Some(hook) => hook.status().label(),
        None if runtime.hooks.is_empty() => "none".into(),
        None => "—".into(),
    }
}

/// A runtime's column heading; `Agy` for Antigravity and `Grok` for Grok Build in a shortened
/// grid.
fn hook_column_heading(runtime: ContextRuntime, short: bool) -> &'static str {
    match runtime {
        ContextRuntime::Antigravity if short => "Agy",
        ContextRuntime::Grok if short => "Grok",
        runtime => runtime.label(),
    }
}

/// How the grid fits a width: the hook-name column, each runtime column, and whether status
/// words and headings are shortened. Full words are kept while the hook names still get
/// `HOOK_GRID_FULL_LABEL_WIDTH` columns, or all they need when shorter.
struct HookGridLayout {
    label_width: usize,
    columns: Vec<usize>,
    short: bool,
}

/// Each hook's label, or the placeholder row when no runtime has hooks.
fn hook_grid_labels(rows: &[HookRow<'_>]) -> Vec<String> {
    if rows.is_empty() {
        return vec!["(no hooks)".into()];
    }
    rows.iter().map(|row| row.label.clone()).collect()
}

fn hook_grid_layout(report: &HookReport, rows: &[HookRow<'_>], width: usize) -> HookGridLayout {
    let natural_label = hook_grid_labels(rows)
        .iter()
        .map(|label| UnicodeWidthStr::width(label.as_str()))
        .max()
        .unwrap_or(0);
    let columns_for = |short: bool| {
        report
            .runtimes
            .iter()
            .enumerate()
            .map(|(index, runtime)| {
                let cells = rows
                    .iter()
                    .map(|row| hook_cell_text(row.cells[index], runtime, short))
                    .chain(rows.is_empty().then(|| "none".to_owned()))
                    .map(|text| UnicodeWidthStr::width(text.as_str()))
                    .max()
                    .unwrap_or(0);
                cells.max(UnicodeWidthStr::width(hook_column_heading(
                    runtime.runtime,
                    short,
                )))
            })
            .collect::<Vec<_>>()
    };
    let label_room = |columns: &[usize]| {
        width.saturating_sub(columns.iter().map(|column| column + HOOK_GRID_GAP).sum())
    };
    let full = columns_for(false);
    if label_room(&full) >= natural_label.min(HOOK_GRID_FULL_LABEL_WIDTH) {
        return HookGridLayout {
            label_width: natural_label.min(label_room(&full)),
            columns: full,
            short: false,
        };
    }
    let columns = columns_for(true);
    HookGridLayout {
        label_width: natural_label.min(label_room(&columns)).max(1),
        columns,
        short: true,
    }
}

/// The columns the whole grid wants: marker, hook names, runtime columns and borders.
fn hook_grid_natural_width(report: &HookReport) -> u16 {
    let rows = report.rows();
    let layout = hook_grid_layout(report, &rows, usize::MAX / 2);
    let width = UnicodeWidthStr::width(HOOK_GRID_MARKER)
        + layout.label_width
        + layout
            .columns
            .iter()
            .map(|column| column + HOOK_GRID_GAP)
            .sum::<usize>()
        + 2;
    u16::try_from(width).unwrap_or(u16::MAX)
}

/// How a status word is colored: running hooks in the accent color, hooks turned off muted,
/// problems in the warning color.
fn hook_status_style(status: HookStatus) -> Style {
    if status == HookStatus::Off {
        Style::new().fg(active_theme().muted)
    } else if status.is_problem() {
        Style::new().fg(active_theme().warning)
    } else {
        Style::new().fg(active_theme().secondary)
    }
}

/// Borrowed Hooks page inputs from the session's accepted observations.
pub(super) struct HooksViewInput<'a> {
    pub(super) report: Option<&'a HookReport>,
    pub(super) row: usize,
    pub(super) column: usize,
}

/// Draws the grid, then the selected cell's preview beside it on wide screens, below it on tall
/// ones, or nowhere on small ones, where Enter opens it. Returns whether the preview is shown.
pub(super) fn render_hooks(
    frame: &mut Frame<'_>,
    input: &HooksViewInput<'_>,
    document: &mut DocumentState,
    area: Rect,
) -> bool {
    let Some(report) = input.report else {
        document.max_scroll = 0;
        frame.render_widget(
            Paragraph::new(Line::styled(
                "checking hooks…",
                Style::new().fg(active_theme().muted),
            ))
            .block(hooks_block())
            .alignment(Alignment::Center),
            bounded(area, 72, 5),
        );
        return false;
    };
    let (grid_area, preview_area) = if area.width >= 100 {
        // Problem sentences under the grid read better a little wider than the grid itself.
        let grid_width = hook_grid_natural_width(report)
            .max(area.width.saturating_mul(40) / 100)
            .min(area.width.saturating_mul(55) / 100);
        let [grid, _, preview] = Layout::horizontal([
            Constraint::Length(grid_width),
            Constraint::Length(1),
            Constraint::Min(40),
        ])
        .areas(area);
        (grid, Some(preview))
    } else if area.height >= 30 {
        let [grid, _, preview] = Layout::vertical([
            Constraint::Percentage(45),
            Constraint::Length(1),
            Constraint::Min(12),
        ])
        .areas(area);
        (grid, Some(preview))
    } else {
        (area, None)
    };
    render_hook_grid(frame, report, input.row, input.column, grid_area);
    match preview_area {
        Some(preview_area) => {
            match hook_cell_preview(report, input.row, input.column) {
                Some(preview) => render_about_and_contents(
                    frame,
                    &preview.summary,
                    &preview.content,
                    document,
                    preview_area,
                ),
                None => document.max_scroll = 0,
            }
            true
        }
        None => {
            document.max_scroll = 0;
            false
        }
    }
}

fn hooks_block() -> Block<'static> {
    Block::default()
        .title(" Hooks · every runtime ")
        .title_style(
            Style::new()
                .fg(active_theme().secondary)
                .add_modifier(Modifier::BOLD),
        )
        .border_style(Style::new().fg(active_theme().dim))
        .style(Style::new().bg(active_theme().surface))
        .borders(Borders::ALL)
}

/// The grid: a heading row of runtimes, one row per hook with the selected cell highlighted,
/// then the problem count and each problem sentence.
fn render_hook_grid(
    frame: &mut Frame<'_>,
    report: &HookReport,
    selected_row: usize,
    selected_column: usize,
    area: Rect,
) {
    let block = hooks_block();
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let marker = UnicodeWidthStr::width(HOOK_GRID_MARKER);
    let width = usize::from(inner.width);
    let rows = report.rows();
    let layout = hook_grid_layout(report, &rows, width.saturating_sub(marker));
    let mut heading = vec![Span::raw(" ".repeat(marker + layout.label_width))];
    for (runtime, column) in report.runtimes.iter().zip(&layout.columns) {
        heading.push(Span::raw(" ".repeat(HOOK_GRID_GAP)));
        heading.push(Span::styled(
            pad_right(hook_column_heading(runtime.runtime, layout.short), *column),
            Style::new()
                .fg(active_theme().secondary)
                .add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(heading)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let labels = hook_grid_labels(&rows);
    let mut items = Vec::new();
    for (index, label) in labels.iter().enumerate() {
        let mut spans = vec![Span::raw(pad_right(
            &truncate_end(label, layout.label_width),
            layout.label_width,
        ))];
        for (column, (runtime, width)) in report.runtimes.iter().zip(&layout.columns).enumerate() {
            let cell = rows.get(index).and_then(|row| row.cells[column]);
            let style = if index == selected_row && column == selected_column {
                active_theme().selected()
            } else {
                cell.map_or(Style::new().fg(active_theme().dim), |hook| {
                    hook_status_style(hook.status())
                })
            };
            spans.push(Span::raw(" ".repeat(HOOK_GRID_GAP)));
            spans.push(Span::styled(
                pad_right(&hook_cell_text(cell, runtime, layout.short), *width),
                style,
            ));
        }
        items.push(ListItem::new(Line::from(spans)));
    }
    // The hook rows scroll above the problems block, which keeps at least its blank line and
    // problem count however many hooks there are.
    let rows_height = usize::from(inner.height - 1);
    let reserved = rows_height.saturating_sub(1).min(2);
    let hooks_height = labels
        .len()
        .min(rows_height - reserved)
        .max(1)
        .min(rows_height);
    let mut state =
        ListState::default().with_selected(Some(selected_row.min(labels.len().saturating_sub(1))));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol(HOOK_GRID_MARKER)
            .highlight_spacing(HighlightSpacing::Always),
        Rect::new(inner.x, inner.y + 1, inner.width, hooks_height as u16),
        &mut state,
    );
    let problems_height = rows_height - hooks_height;
    if problems_height == 0 {
        return;
    }
    let problems = report.problems();
    let sentence_width = u16::try_from(width.saturating_sub(marker + 2)).unwrap_or(u16::MAX);
    let sentences = problems
        .iter()
        .flat_map(|problem| {
            wrap_line(&Line::raw(problem.sentence()), sentence_width.max(1))
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    Line::styled(
                        format!("{}{}", if index == 0 { "· " } else { "  " }, row.text()),
                        Style::new().fg(active_theme().muted),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    // A blank line separates the block from the hooks when there is room for it.
    let blank = usize::from(problems_height >= 2);
    let shown = sentences.len().min(problems_height - blank - 1);
    let count = match problems.len() {
        0 => Line::styled("all run", Style::new().fg(active_theme().success)),
        count => Line::styled(
            format!(
                "⚠ {count} problem{}{}",
                if count == 1 { "" } else { "s" },
                if shown < sentences.len() {
                    " · p shows every problem"
                } else {
                    ""
                }
            ),
            Style::new().fg(active_theme().warning),
        ),
    };
    let lines = std::iter::repeat_n(Line::raw(""), blank)
        .chain(std::iter::once(count))
        .chain(sentences.into_iter().take(shown))
        .collect::<Vec<_>>();
    let indent = marker as u16;
    frame.render_widget(
        Paragraph::new(lines),
        Rect::new(
            inner.x + indent,
            inner.y + 1 + hooks_height as u16,
            inner.width.saturating_sub(indent),
            problems_height as u16,
        ),
    );
}

/// Every problem sentence, for the full-screen list `p` opens on the Hooks page.
pub(super) fn hook_problems_text(report: &HookReport) -> Option<String> {
    let problems = report.problems();
    (!problems.is_empty()).then(|| {
        problems
            .iter()
            .map(|problem| problem.sentence())
            .collect::<Vec<_>>()
            .join("\n\n")
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tempfile::TempDir;

    use super::super::reload::current_watch_signature;
    use super::super::tests::draw_at;
    use super::super::*;
    use super::*;
    use crate::config::Paths;
    use crate::context::hook_report::{HookCopy, HookGate};

    fn press(app: &mut App, code: KeyCode) {
        handle_key(app, KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn await_hook_report(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.inspection.hook_report.is_none() && Instant::now() < deadline {
            app.poll_reload();
            std::thread::yield_now();
        }
        assert!(app.inspection.hook_report.is_some());
    }

    #[test]
    fn hooks_page_shows_every_runtime_from_the_reload_worker() {
        let home = TempDir::new().unwrap();
        let repository = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );
        // Grok holds back the project hook in this untrusted folder; Antigravity runs its own.
        let grok_hooks = repository.path().join(".grok/hooks/guard.json");
        fs::create_dir_all(grok_hooks.parent().unwrap()).unwrap();
        fs::write(
            &grok_hooks,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"guard.sh"}]}]}}"#,
        )
        .unwrap();
        let antigravity_hooks = home.path().join(".gemini/config/hooks.json");
        fs::create_dir_all(antigravity_hooks.parent().unwrap()).unwrap();
        fs::write(
            &antigravity_hooks,
            r#"{"guard": {"PreToolUse": [{"matcher": "run_command", "hooks": [{"command": "guard.sh"}]}]}, "ping": {"Stop": [{"command": "ping"}]}}"#,
        )
        .unwrap();
        let paths = Paths::for_home(home.path());
        let mut app = App::new_at(paths, None, repository.path().to_owned()).unwrap();

        // Startup leaves hook scans to the reload worker, so Home draws before them.
        assert!(app.inspection.hook_report.is_none());
        assert!(draw_at(&mut app, 80, 24).contains("HOOKS · checking hooks…"));
        await_hook_report(&mut app);
        // The worker's first check found no change and resolved only hooks; the files it read
        // join the watch signature, so the next quiet check finds nothing to refresh.
        assert_eq!(
            current_watch_signature(&app.watch_input()),
            app.watcher.signature
        );
        assert!(draw_at(&mut app, 80, 24).contains("HOOKS · 2 hooks · 1 problem"));
        // The startup runtime's Context takes its hooks from the same report, so both pages
        // label them alike.
        assert!(app.inspection.context.hooks.is_some() && app.context.audit.hooks.is_some());

        // Enter on the HOOKS row opens the grid: one row per hook, one column per runtime.
        app.home_index = app
            .home_items()
            .iter()
            .position(|item| matches!(item, HomeItem::Hooks))
            .unwrap();
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.view, View::Hooks));
        let screen = draw_at(&mut app, 80, 24);
        let row = |screen: &str, label: &str| {
            screen
                .lines()
                .find(|line| line.contains(&format!(" {label} ")))
                .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|| panic!("{label}\n{screen}"))
        };
        assert!(
            screen.contains("Claude")
                && screen.contains("Codex")
                && screen.contains("Grok")
                && screen.contains("Antigravity"),
            "{screen}"
        );
        assert!(
            row(&screen, "guard").contains("guard none none held back runs"),
            "{screen}"
        );
        assert!(
            row(&screen, "ping").contains("ping none none — runs"),
            "{screen}"
        );
        assert!(screen.contains("⚠ 1 problem"), "{screen}");

        // At 80x24 Enter opens the selected cell's preview: why the hook does not run, its
        // copy and its file. Claude's and Codex's columns come first; Grok's is next.
        assert_eq!((app.hooks_row, app.hooks_column), (0, 0));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Right);
        assert_eq!((app.hooks_row, app.hooks_column), (0, 2));
        press(&mut app, KeyCode::Enter);
        let screen = draw_at(&mut app, 80, 24);
        assert!(screen.contains("Status     held back"), "{screen}");
        assert!(screen.contains("trusted_folders.toml"), "{screen}");
        assert!(screen.contains("Command    guard.sh"), "{screen}");
        press(&mut app, KeyCode::Esc);
        // p lists every problem sentence full-screen.
        press(&mut app, KeyCode::Char('p'));
        assert!(matches!(&app.view, View::Info { title, .. } if title == "Hook problems"));
        assert!(draw_at(&mut app, 80, 24).contains("guard doesn't run"));
        press(&mut app, KeyCode::Esc);

        // Wide, the selected cell's preview sits beside the grid with its file's contents.
        press(&mut app, KeyCode::Right);
        let screen = draw_at(&mut app, 160, 40);
        assert!(screen.contains("Runtime    Antigravity"), "{screen}");
        assert!(screen.contains(r#"{"guard": {"PreToolUse""#), "{screen}");

        // A runtime switch reuses the report: no hook scan runs again for an unchanged disk.
        let report = app.inspection.hook_report.clone().unwrap();
        let grok = ContextRuntime::ALL
            .iter()
            .position(|runtime| *runtime == ContextRuntime::Grok)
            .unwrap();
        app.select_runtime_resolved(grok);
        assert!(Arc::ptr_eq(
            &report,
            app.inspection.hook_report.as_ref().unwrap()
        ));

        // A hook file of a runtime other than the selected one is watched; the refresh keeps
        // the selected cell.
        fs::write(
            &antigravity_hooks,
            r#"{"guard": {"PreToolUse": [{"matcher": "run_command", "hooks": [{"command": "guard.sh"}]}]}}"#,
        )
        .unwrap();
        app.reload_from_disk();
        let screen = draw_at(&mut app, 80, 24);
        assert!(!screen.contains(" ping "), "{screen}");
        assert_eq!((app.hooks_row, app.hooks_column), (0, 3));
    }

    #[test]
    fn hook_report_refreshes_when_a_configured_grok_plugin_manifest_changes() {
        let home = TempDir::new().unwrap();
        let repository = TempDir::new().unwrap();
        // A [plugins] paths plugin lies outside every folder the watcher lists; its manifest's
        // name decides whether [plugins] disabled turns it off.
        fs::create_dir_all(home.path().join(".grok")).unwrap();
        fs::write(
            home.path().join(".grok/config.toml"),
            "[plugins]\npaths = [\"~/custom/tool\"]\ndisabled = [\"oldname\"]\n",
        )
        .unwrap();
        let plugin = home.path().join("custom/tool");
        fs::create_dir_all(plugin.join("hooks")).unwrap();
        fs::write(plugin.join("plugin.json"), r#"{"name":"oldname"}"#).unwrap();
        fs::write(
            plugin.join("hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"custom-tool"}]}]}}"#,
        )
        .unwrap();
        let mut app = App::new_at(
            Paths::for_home(home.path()),
            None,
            repository.path().to_owned(),
        )
        .unwrap();
        await_hook_report(&mut app);
        let status = |app: &App| {
            let report = app.inspection.hook_report.as_ref().unwrap();
            report
                .runtime(ContextRuntime::Grok)
                .and_then(|grok| grok.hook("custom-tool"))
                .map(RuntimeHook::status)
        };
        assert_eq!(status(&app), Some(HookStatus::Off));

        // Renaming the plugin takes it off [plugins] disabled while Claude stays selected.
        let before = current_watch_signature(&app.watch_input());
        fs::write(plugin.join("plugin.json"), r#"{"name":"newname"}"#).unwrap();
        assert_ne!(current_watch_signature(&app.watch_input()), before);
        app.reload_from_disk();
        assert_ne!(status(&app), Some(HookStatus::Off));
    }

    fn runtime_hooks(
        runtime: ContextRuntime,
        statuses: &[(&str, Option<HookStatus>)],
    ) -> RuntimeHooks {
        RuntimeHooks {
            runtime,
            hooks: statuses
                .iter()
                .map(|(name, status)| RuntimeHook {
                    runtime,
                    name: (*name).to_owned(),
                    program: None,
                    copies: vec![HookCopy {
                        name: Some((*name).to_owned()),
                        path: PathBuf::from("/hooks.json"),
                        display: "/hooks.json".into(),
                        origin: "user".into(),
                        event: "Stop".into(),
                        matcher: None,
                        command: (*name).to_owned(),
                        gate: status.map(|status| HookGate::new(status, "a reason", "a fix")),
                        also: Vec::new(),
                        note: None,
                        inert: false,
                    }],
                })
                .collect(),
            copies: Vec::new(),
            files: Vec::new(),
        }
    }

    #[test]
    fn hook_grid_keeps_the_problem_count_below_more_hooks_than_fit() {
        let mut statuses = (0..23)
            .map(|index| (format!("hook-{index:02}"), None))
            .collect::<Vec<_>>();
        statuses[0].1 = Some(HookStatus::HeldBack);
        let statuses = statuses
            .iter()
            .map(|(name, status)| (name.as_str(), *status))
            .collect::<Vec<_>>();
        let report = HookReport {
            directory: PathBuf::from("/repo"),
            runtimes: vec![runtime_hooks(ContextRuntime::Grok, &statuses)],
            watched_files: Vec::new(),
            watched_folders: Vec::new(),
        };
        // The grid's share of an 80x24 screen holds fewer rows than hooks; with the last hook
        // selected, the count still shows and says how to reach the hidden sentence.
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 18)).unwrap();
        terminal
            .draw(|frame| {
                render_hook_grid(frame, &report, 22, 0, frame.area());
            })
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("▸ hook-22"), "{screen}");
        assert!(
            screen.contains("⚠ 1 problem · p shows every problem"),
            "{screen}"
        );
        assert_eq!(
            hook_problems_text(&report).as_deref(),
            Some(report.problems()[0].sentence().as_str())
        );
    }

    #[test]
    fn hook_grid_shortens_status_words_before_hook_names_at_80_columns() {
        let report = HookReport {
            directory: PathBuf::from("/repo"),
            runtimes: vec![
                runtime_hooks(
                    ContextRuntime::Claude,
                    &[("herdr-agent-state", Some(HookStatus::RunsForeign))],
                ),
                runtime_hooks(
                    ContextRuntime::Codex,
                    &[("herdr-agent-state", Some(HookStatus::Dropped))],
                ),
                runtime_hooks(
                    ContextRuntime::Grok,
                    &[("herdr-agent-state", Some(HookStatus::NeverFires))],
                ),
                runtime_hooks(
                    ContextRuntime::Antigravity,
                    &[("herdr-agent-state", Some(HookStatus::HeldBack))],
                ),
            ],
            watched_files: Vec::new(),
            watched_folders: Vec::new(),
        };
        let rows = report.rows();
        // The 76 columns inside an 80-column grid hold the longest status words of four
        // runtimes whole; the 50 inside the smallest terminal do
        // not, so status words and Antigravity's heading shorten while the hook name stays whole.
        let full = hook_grid_layout(&report, &rows, 76);
        assert!(!full.short);
        assert_eq!(full.label_width, "herdr-agent-state".len());
        let narrow = hook_grid_layout(&report, &rows, 50);
        assert!(narrow.short);
        assert_eq!(narrow.label_width, "herdr-agent-state".len());
        let width = narrow.label_width
            + narrow
                .columns
                .iter()
                .map(|column| column + HOOK_GRID_GAP)
                .sum::<usize>();
        assert!(width <= 50, "{width}");
        let words = report
            .runtimes
            .iter()
            .zip(&rows[0].cells)
            .map(|(runtime, cell)| hook_cell_text(*cell, runtime, true))
            .collect::<Vec<_>>();
        assert_eq!(words, ["foreign", "dropped", "never", "held"]);
    }
}
