use super::inspection::loaded_at_startup;
use std::path::PathBuf;
use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::active_theme;
use super::context_ui::ContextScanStatus;
use super::document::{
    DocumentState, Row, bounded, pad_right, relative_message, render_document,
    render_plain_document, render_raw_document, truncate_end, wrap_labeled_line, wrap_labeled_text,
    wrap_line,
};
use super::inspection::HomeItem;
use super::inspection::{
    InstructionInspection, ManagedRef, managed_workspace, symlink_info, symlink_target_status,
};
use crate::config::{GlobalConfig, Paths};
use crate::context::antigravity_hooks::AntigravityHookSource;
use crate::context::antigravity_plugins::AntigravityPluginReport;
use crate::context::grok_hooks::GrokHookSource;
use crate::context::{
    Audit, ContextRuntime, ContextSource, SourceGroup, SourceState, display_path,
};
use crate::local::{self, LocalRepository};
use crate::project::Workspace;
use crate::theme::Theme;

/// Borrowed context view inputs from the session's accepted observations.
pub(super) struct ContextViewInput<'a> {
    pub(super) context_entry_index: usize,
    pub(super) context_nested_expanded: bool,
    pub(super) global: &'a Option<GlobalConfig>,
    pub(super) global_active_profile: &'a Option<String>,
    pub(super) inspection: &'a InstructionInspection,
    pub(super) local_repository: &'a Option<LocalRepository>,
    pub(super) paths: &'a Paths,
    pub(super) project: &'a Option<Workspace>,
    pub(super) project_root: &'a PathBuf,
    pub(super) scan_spinner: Option<&'static str>,
    pub(super) scan_status: &'a ContextScanStatus,
    // A runtime switch's audit is still being resolved on the reload worker.
    pub(super) resolving: bool,
    pub(super) source_index: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ContextEntry {
    /// The runtime's warnings: the first is shown in the list, Enter opens all of them.
    Warnings,
    Source(usize),
    Nested,
    /// One of Grok's hook files, listed after the instruction sources.
    GrokHook(usize),
    /// One of Antigravity's hook files, listed after the instruction sources.
    AntigravityHook(usize),
    /// One Antigravity plugin, listed after its hook files.
    AntigravityPlugin(usize),
}

/// A hook file or plugin row of the Context list: the path selection follows across refreshes,
/// and what its preview and Enter show.
pub(super) struct ContextReportItem<'a> {
    pub(super) path: &'a std::path::Path,
    pub(super) title: String,
    pub(super) summary: String,
    pub(super) content: &'a Arc<str>,
}

/// The hook file or plugin `entry` selects, if it selects one in `audit`.
pub(super) fn context_report_item<'a>(
    audit: &'a Audit,
    entry: ContextEntry,
    paths: &Paths,
) -> Option<ContextReportItem<'a>> {
    match entry {
        ContextEntry::GrokHook(index) => {
            let source = audit.grok_hooks.as_ref()?.get(index)?;
            Some(ContextReportItem {
                path: &source.path,
                title: format!("Grok hooks · {}", source.display),
                summary: hook_source_summary(source),
                content: &source.content,
            })
        }
        ContextEntry::AntigravityHook(index) => {
            let source = audit.antigravity_hooks.as_ref()?.get(index)?;
            Some(ContextReportItem {
                path: &source.path,
                title: format!("Antigravity hooks · {}", source.display),
                summary: antigravity_hook_summary(source, paths, &audit.directory),
                content: &source.content,
            })
        }
        ContextEntry::AntigravityPlugin(index) => {
            let plugin = audit.antigravity_plugins.as_ref()?.get(index)?;
            Some(ContextReportItem {
                path: &plugin.directory,
                title: format!("Antigravity plugin · {}", plugin.name),
                summary: antigravity_plugin_summary(plugin),
                content: &plugin.content,
            })
        }
        ContextEntry::Warnings | ContextEntry::Source(_) | ContextEntry::Nested => None,
    }
}

/// Wrapped rows of the last source's About panel in the accepted inspection.
pub(super) struct SourceAbout {
    source_index: usize,
    width: u16,
    theme: Theme,
    rows: Vec<Row>,
    /// Every field as `Label      value` text, for the full About overlay that `a` opens
    /// when the panel cannot show every row.
    text: String,
}

impl SourceAbout {
    /// The full About text of the source at `source_index`, once a panel has shown it.
    pub(super) fn text_for(about: &Option<Self>, source_index: usize) -> Option<&str> {
        about
            .as_ref()
            .filter(|about| about.source_index == source_index)
            .map(|about| about.text.as_str())
    }
}

/// The chain stays selected while its preview appears beside it or below it when space permits.
pub(super) fn render_context(
    frame: &mut Frame<'_>,
    input: &ContextViewInput<'_>,
    document: &mut DocumentState,
    context_preview: &mut bool,
    about: &mut Option<SourceAbout>,
    area: Rect,
) -> Option<Rect> {
    let scan_in_progress = input.inspection.context.runtime == ContextRuntime::Claude
        && matches!(
            input.scan_status,
            ContextScanStatus::NotStarted | ContextScanStatus::Scanning
        );
    let has_scan_errors = match input.scan_status {
        ContextScanStatus::Failed => true,
        ContextScanStatus::Complete { unreadable } => !unreadable.is_empty(),
        _ => false,
    };
    let hooks = input
        .inspection
        .context
        .grok_hooks
        .as_deref()
        .unwrap_or_default();
    let antigravity_hooks = input
        .inspection
        .context
        .antigravity_hooks
        .as_deref()
        .unwrap_or_default();
    let plugins = input
        .inspection
        .context
        .antigravity_plugins
        .as_deref()
        .unwrap_or_default();
    // Hook files and plugins have previews too, so they keep the preview pane.
    let reports = !hooks.is_empty() || !antigravity_hooks.is_empty() || !plugins.is_empty();
    let notice = if input.resolving {
        Some(Line::styled(
            "checking instructions…",
            Style::new().fg(active_theme().muted),
        ))
    } else if input.inspection.context.sources.is_empty()
        && !reports
        && !scan_in_progress
        && input.inspection.context.warnings.is_empty()
        && !has_scan_errors
    {
        Some(Line::raw(
            "No persistent Markdown instructions found for this runtime.",
        ))
    } else {
        None
    };
    if let Some(notice) = notice {
        (*context_preview) = false;
        document.max_scroll = 0;
        frame.render_widget(
            Paragraph::new(notice)
                .block(
                    Block::default()
                        .title(format!(
                            " {} · {} ",
                            input.inspection.context.runtime.label(),
                            if input.resolving {
                                "load chain"
                            } else {
                                "resolved load chain"
                            }
                        ))
                        .title_style(
                            Style::new()
                                .fg(active_theme().secondary)
                                .add_modifier(Modifier::BOLD),
                        )
                        .border_style(Style::new().fg(active_theme().dim))
                        .style(Style::new().bg(active_theme().surface))
                        .borders(Borders::ALL),
                )
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: false }),
            bounded(area, 72, 5),
        );
        return None;
    }
    let (list_area, detail_area) = if input.inspection.context.sources.is_empty() && !reports {
        (area, None)
    } else if area.width >= 100 {
        let [list, _, detail] = Layout::horizontal([
            Constraint::Percentage(45),
            Constraint::Length(1),
            Constraint::Min(40),
        ])
        .areas(area);
        (list, Some(detail))
    } else if area.height >= 30 {
        let [list, _, detail] = Layout::vertical([
            Constraint::Percentage(45),
            Constraint::Length(1),
            Constraint::Min(12),
        ])
        .areas(area);
        (list, Some(detail))
    } else {
        (area, None)
    };
    (*context_preview) = detail_area.is_some();
    let entries = context_entries(&input.inspection.context, input.context_nested_expanded);
    let selected = entries.get(input.context_entry_index).copied();
    let mut selected_row = None;
    let mut items = Vec::new();
    if input.inspection.context.sources.is_empty() && !scan_in_progress {
        items.push(ListItem::new(
            "No persistent Markdown instructions found for this runtime.",
        ));
        items.push(ListItem::new(""));
    }
    let item_width = list_area.width.saturating_sub(4);
    // One selectable warnings row keeps sources reachable however many warnings there are.
    if let Some(first) = input.inspection.context.warnings.first() {
        if selected == Some(ContextEntry::Warnings) {
            selected_row = Some(items.len());
        }
        let mut lines = wrapped_list_message(
            "  ⚠ ",
            &relative_message(input.project_root, first),
            Style::new().fg(active_theme().warning),
            item_width,
        );
        let more = input.inspection.context.warnings.len() - 1;
        if more > 0 {
            lines.extend(wrapped_list_message(
                "    ",
                &format!("+{more} more · enter shows every warning"),
                Style::new().fg(active_theme().muted),
                item_width,
            ));
        }
        items.push(ListItem::new(lines));
        items.push(ListItem::new(""));
    }
    for group in [
        SourceGroup::Startup,
        SourceGroup::PathFiltered,
        SourceGroup::Nested,
    ] {
        let source_indices = input
            .inspection
            .context
            .sources
            .iter()
            .enumerate()
            .filter(|(_, source)| source.group == group)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if group == SourceGroup::Nested
            && input.inspection.context.runtime != ContextRuntime::Claude
        {
            continue;
        }
        if source_indices.is_empty() && group == SourceGroup::PathFiltered {
            continue;
        }
        if group == SourceGroup::Nested {
            if source_indices.is_empty() {
                let before = items.len();
                push_scan_errors(&mut items, input);
                if items.len() > before {
                    items.push(ListItem::new(""));
                }
                continue;
            }
            if selected == Some(ContextEntry::Nested) {
                selected_row = Some(items.len());
            }
            let files = if source_indices.len() == 1 {
                "file"
            } else {
                "files"
            };
            items.push(ListItem::new(Line::styled(
                format!("{} · {} {files}", group.label(), source_indices.len()),
                Style::new().add_modifier(Modifier::BOLD),
            )));
            if !input.context_nested_expanded {
                push_scan_errors(&mut items, input);
                items.push(ListItem::new(""));
                continue;
            }
        } else {
            let count = if group == SourceGroup::Startup {
                source_indices
                    .iter()
                    .filter(|index| loaded_at_startup(&input.inspection.context.sources[**index]))
                    .count()
            } else {
                source_indices.len()
            };
            items.push(ListItem::new(Line::styled(
                format!("{} · {count}", group.label()),
                Style::new().add_modifier(Modifier::BOLD),
            )));
            if group == SourceGroup::Startup
                && input.inspection.context.runtime == ContextRuntime::Grok
            {
                items.push(ListItem::new(wrapped_list_message(
                    "  ",
                    "Prompt order: project files as workspace rules, then home files as user rules Grok follows if appropriate.",
                    Style::new().fg(active_theme().muted),
                    item_width,
                )));
            }
            if group == SourceGroup::Startup
                && input.inspection.context.runtime == ContextRuntime::Antigravity
            {
                items.push(ListItem::new(wrapped_list_message(
                    "  ",
                    "Prompt order: ~/.gemini user_global files, then plugin rules, then other rules by depth.",
                    Style::new().fg(active_theme().muted),
                    item_width,
                )));
            }
        }
        let mut startup_position = 0;
        for index in source_indices {
            if selected == Some(ContextEntry::Source(index)) {
                selected_row = Some(items.len());
            }
            let position = if group == SourceGroup::Startup
                && loaded_at_startup(&input.inspection.context.sources[index])
            {
                startup_position += 1;
                Some(startup_position)
            } else {
                None
            };
            items.push(context_source_item(
                &input.inspection.context.sources[index],
                position,
                usize::from(item_width),
            ));
        }
        if group == SourceGroup::Nested {
            push_scan_errors(&mut items, input);
        }
        items.push(ListItem::new(""));
    }
    if !hooks.is_empty() {
        let running = hooks
            .iter()
            .map(GrokHookSource::running_handlers)
            .sum::<usize>();
        items.push(ListItem::new(Line::styled(
            format!("HOOKS · {running} run"),
            Style::new().add_modifier(Modifier::BOLD),
        )));
        items.push(ListItem::new(wrapped_list_message(
            "  ",
            "Grok's order; a command in several files runs once, from the first.",
            Style::new().fg(active_theme().muted),
            item_width,
        )));
        for (index, source) in hooks.iter().enumerate() {
            if selected == Some(ContextEntry::GrokHook(index)) {
                selected_row = Some(items.len());
            }
            let status = if source.status() == "runs" {
                source.vendor.label()
            } else {
                source.status()
            };
            items.push(report_row_item(
                &source.display,
                status,
                source.status() == "runs",
                usize::from(item_width),
            ));
        }
    }
    if !antigravity_hooks.is_empty() {
        let running = antigravity_hooks
            .iter()
            .map(AntigravityHookSource::running_handlers)
            .sum::<usize>();
        items.push(ListItem::new(Line::styled(
            format!("HOOKS · {running} run"),
            Style::new().add_modifier(Modifier::BOLD),
        )));
        items.push(ListItem::new(wrapped_list_message(
            "  ",
            "Antigravity runs every copy, by hook name across files.",
            Style::new().fg(active_theme().muted),
            item_width,
        )));
        for (index, source) in antigravity_hooks.iter().enumerate() {
            if selected == Some(ContextEntry::AntigravityHook(index)) {
                selected_row = Some(items.len());
            }
            let runs = source.status() == "runs";
            let origin = source.origin.label();
            items.push(report_row_item(
                &source.display,
                if runs { &origin } else { source.status() },
                runs,
                usize::from(item_width),
            ));
        }
        items.push(ListItem::new(""));
    }
    if !plugins.is_empty() {
        let on = plugins
            .iter()
            .filter(|plugin| plugin.excluded.is_none())
            .count();
        items.push(ListItem::new(Line::styled(
            format!("PLUGINS · {on} on"),
            Style::new().add_modifier(Modifier::BOLD),
        )));
        for (index, plugin) in plugins.iter().enumerate() {
            if selected == Some(ContextEntry::AntigravityPlugin(index)) {
                selected_row = Some(items.len());
            }
            items.push(report_row_item(
                &plugin.display,
                plugin.status(),
                plugin.excluded.is_none(),
                usize::from(item_width),
            ));
        }
    }
    let mut state = ListState::default().with_selected(selected_row);
    frame.render_stateful_widget(
        List::new(items)
            .block(
                Block::default()
                    .title(
                        if input.inspection.context.runtime == ContextRuntime::Claude
                            && matches!(
                                input.scan_status,
                                ContextScanStatus::NotStarted | ContextScanStatus::Scanning
                            )
                        {
                            let scan = input.scan_spinner.map_or_else(
                                || "checking subfolders…".into(),
                                |spinner| format!("{spinner} checking subfolders…"),
                            );
                            Line::from(vec![
                                Span::styled(
                                    format!(" {} · ", input.inspection.context.runtime.label()),
                                    Style::new()
                                        .fg(active_theme().secondary)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(scan, Style::new().fg(active_theme().muted)),
                                Span::raw(" "),
                            ])
                        } else {
                            Line::raw(format!(
                                " {} · resolved load chain ",
                                input.inspection.context.runtime.label()
                            ))
                        },
                    )
                    .title_style(
                        Style::new()
                            .fg(active_theme().secondary)
                            .add_modifier(Modifier::BOLD),
                    )
                    .border_style(Style::new().fg(active_theme().dim))
                    .style(Style::new().bg(active_theme().surface))
                    .borders(Borders::ALL),
            )
            .highlight_style(active_theme().selected())
            .highlight_symbol("▸ "),
        list_area,
        &mut state,
    );
    if let Some(detail_area) = detail_area {
        if let Some(ContextEntry::Source(index)) = selected {
            render_source_panel(frame, input, document, about, detail_area, index, false);
        } else if let Some(item) = selected
            .and_then(|entry| context_report_item(&input.inspection.context, entry, input.paths))
        {
            render_report_panel(frame, &item, document, detail_area);
        } else if selected == Some(ContextEntry::Warnings) {
            frame.render_widget(
                Paragraph::new(context_warnings_text(input.inspection, input.project_root))
                    .style(Style::new().fg(active_theme().warning))
                    .block(
                        Block::default()
                            .title(" Warnings ")
                            .title_style(Style::new().fg(active_theme().secondary))
                            .border_style(Style::new().fg(active_theme().dim))
                            .borders(Borders::ALL),
                    )
                    .wrap(Wrap { trim: false }),
                detail_area,
            );
            document.max_scroll = 0;
        } else {
            frame.render_widget(
                Paragraph::new("Select a source to preview its status and Markdown.")
                    .block(
                        Block::default()
                            .title(" Source ")
                            .title_style(Style::new().fg(active_theme().secondary))
                            .border_style(Style::new().fg(active_theme().dim))
                            .borders(Borders::ALL),
                    )
                    .wrap(Wrap { trim: false }),
                detail_area,
            );
            document.max_scroll = 0;
        }
    } else {
        document.max_scroll = 0;
    }
    scan_in_progress.then(|| Rect::new(list_area.x, list_area.y, list_area.width, 1))
}

/// Every Context warning, paths relative to the project, separated by blank lines.
pub(super) fn context_warnings_text(
    inspection: &InstructionInspection,
    project_root: &std::path::Path,
) -> String {
    inspection
        .context
        .warnings
        .iter()
        .map(|warning| relative_message(project_root, warning))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A message wrapped to the list width; continuation rows align under its first word.
fn wrapped_list_message(
    prefix: &str,
    message: &str,
    style: Style,
    width: u16,
) -> Vec<Line<'static>> {
    let indent = UnicodeWidthStr::width(prefix);
    let rows = wrap_line(
        &Line::raw(message.to_owned()),
        width.saturating_sub(indent as u16).max(1),
    );
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let lead = if index == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(indent)
            };
            Line::styled(format!("{lead}{}", row.text()), style)
        })
        .collect()
}

/// A hook file's or plugin's row: active rows name their origin or state in the accent color,
/// the rest are muted.
fn report_row_item(display: &str, status: &str, active: bool, width: usize) -> ListItem<'static> {
    let prefix = "  · ";
    let style = if active {
        Style::new().fg(active_theme().secondary)
    } else {
        Style::new().fg(active_theme().muted)
    };
    let display_width = width
        .saturating_sub(UnicodeWidthStr::width(prefix))
        .saturating_sub(UnicodeWidthStr::width(status) + 1);
    ListItem::new(Line::from(vec![
        Span::raw(prefix),
        Span::raw(pad_right(
            &truncate_end(display, display_width),
            display_width,
        )),
        Span::raw(" "),
        Span::styled(status.to_owned(), style),
    ]))
}

/// What Grok does with a hook file: its origin, status, and each handler with the reason it
/// does not run. Shown beside the list and by Enter.
fn hook_source_summary(source: &GrokHookSource) -> String {
    let origin = source.plugin.as_ref().map_or_else(
        || format!("{} settings", source.vendor.label()),
        |plugin| format!("plugin {plugin}"),
    );
    let mut lines = vec![
        format!("Path       {}", source.display),
        format!("Origin     {origin}"),
        format!(
            "Status     {}{}",
            source.status(),
            source
                .skipped
                .as_ref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        ),
        "Ownership  reported only · mdmanager never edits hook settings".into(),
    ];
    for handler in &source.handlers {
        let matcher = handler
            .matcher
            .as_ref()
            .map_or_else(String::new, |matcher| format!(" [{matcher}]"));
        lines.push(format!(
            "Hook       {}{matcher}: {}",
            handler.event, handler.command
        ));
        if source.skipped.is_none()
            && let Some(reason) = &handler.skipped
        {
            lines.push(format!("           not run · {reason}"));
        }
        if let Some(note) = &handler.note {
            lines.push(format!("           {note}"));
        }
    }
    lines.join("\n")
}

/// What Antigravity does with a hook file: its origin, status, cwd, and each handler with its
/// hook name and the reason it does not run. Shown beside the list and by Enter.
fn antigravity_hook_summary(
    source: &AntigravityHookSource,
    paths: &Paths,
    directory: &std::path::Path,
) -> String {
    let mut lines = vec![
        format!("Path       {}", source.display),
        format!("Origin     {}", source.origin.label()),
        format!(
            "Status     {}{}",
            source.status(),
            source
                .inactive
                .as_ref()
                .map_or_else(String::new, |reason| format!(" · {reason}"))
        ),
        format!(
            "Cwd        {}",
            display_path(source.cwd(), paths, directory)
        ),
        "Ownership  reported only · mdmanager never edits hooks".into(),
    ];
    for handler in &source.handlers {
        let matcher = handler
            .matcher
            .as_ref()
            .map_or_else(String::new, |matcher| format!(" [{matcher}]"));
        lines.push(format!(
            "Hook       {} · {}{matcher}: {}",
            handler.name, handler.event, handler.command
        ));
        if source.inactive.is_none()
            && let Some(reason) = &handler.skipped
        {
            lines.push(format!("           not run · {reason}"));
        }
    }
    lines.join("\n")
}

/// An Antigravity plugin's inventory, shown beside the list and by Enter.
fn antigravity_plugin_summary(plugin: &AntigravityPluginReport) -> String {
    let mut lines = vec![
        format!("Path       {}", plugin.display),
        format!("Plugin     {}", plugin.name),
    ];
    lines.extend(
        plugin
            .inventory_rows()
            .into_iter()
            .map(|(label, value)| format!("{label:<11}{value}")),
    );
    lines.push(
        "Ownership  reported only · mdmanager never enables, disables or edits plugins".into(),
    );
    lines.join("\n")
}

/// A hook file's or plugin's About rows above its JSON contents, which are never rendered as
/// Markdown, in the same readable column as instruction previews.
fn render_report_panel(
    frame: &mut Frame<'_>,
    item: &ContextReportItem<'_>,
    document: &mut DocumentState,
    area: Rect,
) {
    let rows = wrap_labeled_text(&item.summary, area.width.saturating_sub(2));
    let [about_area, _, contents_area] = Layout::vertical([
        Constraint::Length((rows.len() as u16 + 2).min(area.height / 2)),
        Constraint::Length(1),
        Constraint::Min(3),
    ])
    .areas(area);
    render_about_box(frame, &rows, about_area, "enter");
    render_raw_document(
        frame,
        document,
        contents_area,
        " Contents ",
        item.content,
        true,
    );
}

/// Draws pre-wrapped About rows in their bordered box. When they overflow it, the last
/// row says how many are hidden and which key (`show_all_key`) shows every field.
fn render_about_box(frame: &mut Frame<'_>, rows: &[Row], area: Rect, show_all_key: &str) {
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

fn context_source_item(
    source: &ContextSource,
    position: Option<usize>,
    width: usize,
) -> ListItem<'static> {
    let prefix = position.map_or_else(|| "  · ".into(), |position| format!("  {position} "));
    let remaining = width.saturating_sub(UnicodeWidthStr::width(prefix.as_str()));
    let status = source_list_status(&source.state);
    let status_width = status
        .as_ref()
        .map_or(0, |(status, _)| UnicodeWidthStr::width(*status));
    let source_width = remaining.saturating_sub(status_width + usize::from(status.is_some()));
    let mut spans = vec![
        Span::raw(prefix),
        Span::raw(pad_right(
            &truncate_end(&source.display, source_width),
            source_width,
        )),
    ];
    if let Some((status, style)) = status {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(status, style));
    }
    ListItem::new(Line::from(spans))
}

pub(super) fn source_list_status(state: &SourceState) -> Option<(&'static str, Style)> {
    match state {
        SourceState::Shadowed(_) => Some(("skipped", Style::new().fg(active_theme().muted))),
        SourceState::Empty | SourceState::SelectedEmpty => {
            Some(("empty", Style::new().fg(active_theme().muted)))
        }
        SourceState::Excluded(_) => Some(("excluded", Style::new().fg(active_theme().muted))),
        SourceState::Truncated { .. } => {
            Some(("truncated", Style::new().fg(active_theme().warning)))
        }
        SourceState::Ambiguous(_) => Some(("verify", Style::new().fg(active_theme().warning))),
        SourceState::Unreadable(_) => {
            Some(("cannot read", Style::new().fg(active_theme().warning)))
        }
        SourceState::Startup
        | SourceState::Conditional(_)
        | SourceState::Relevant(_)
        | SourceState::Nested(_) => None,
    }
}

/// The source's state in a few words; its reason belongs to the About panel's Why row.
fn source_status(source: &ContextSource) -> &'static str {
    match &source.state {
        SourceState::Startup => "loads at startup",
        SourceState::Conditional(_) | SourceState::Relevant(_) | SourceState::Nested(_) => {
            source.state.label()
        }
        SourceState::Excluded(_) => "excluded",
        SourceState::Shadowed(_) => "skipped",
        SourceState::Empty => "empty · not loaded",
        SourceState::SelectedEmpty => "selected · empty",
        SourceState::Truncated { .. } => "truncated",
        SourceState::Ambiguous(_) => "needs verification",
        SourceState::Unreadable(_) => "cannot read",
    }
}

fn source_ownership(input: &ContextViewInput<'_>, source: &ContextSource) -> Option<String> {
    if let Some(managed) = &source.managed {
        return Some(format!("global · managed · {}", managed.target));
    }
    if let Some(ownership) = input.project.as_ref().and_then(|project| {
        project.target_names().find_map(|id| {
            (project.target_path(id).ok().as_deref() == Some(source.path.as_path())).then(|| {
                let status = managed_workspace(
                    &input.inspection.managed,
                    &ManagedRef::Project(id.to_owned()),
                )
                .map_or("invalid", |view| view.instruction_status.label());
                format!("project · managed · {status}")
            })
        })
    }) {
        return Some(ownership);
    }
    let local_repository = input.local_repository.as_ref()?;
    for target in [local::ManagedTarget::Agents, local::ManagedTarget::Claude] {
        if source.path == local_repository.root.join(target.filename())
            && input.inspection.home_items.iter().any(
                |item| matches!(item, HomeItem::LocalTarget(candidate) if *candidate == target),
            )
        {
            let status = managed_workspace(&input.inspection.managed, &ManagedRef::Local(target))
                .map_or("invalid", |view| view.instruction_status.label());
            return Some(format!("local · managed · {status}"));
        }
    }
    None
}

fn push_scan_errors(items: &mut Vec<ListItem<'static>>, input: &ContextViewInput<'_>) {
    match &input.scan_status {
        ContextScanStatus::Complete { unreadable } => {
            for path in unreadable {
                items.push(ListItem::new(Line::styled(
                    format!(
                        "  Could not read {}",
                        display_path(path, input.paths, &input.inspection.context.directory)
                    ),
                    Style::new().fg(active_theme().warning),
                )));
            }
        }
        ContextScanStatus::Failed => items.push(ListItem::new(Line::styled(
            "  Could not inspect subfolder instructions",
            Style::new().fg(active_theme().warning),
        ))),
        _ => {}
    }
}

pub(super) fn render_source(
    frame: &mut Frame<'_>,
    input: &ContextViewInput<'_>,
    document: &mut DocumentState,
    about: &mut Option<SourceAbout>,
    area: Rect,
) {
    if input.source_index < input.inspection.context.sources.len() {
        render_source_panel(
            frame,
            input,
            document,
            about,
            area,
            input.source_index,
            true,
        );
    } else {
        render_document(
            frame,
            document,
            area,
            "Source",
            "",
            &"No source selected.".into(),
            false,
        );
    }
}

fn render_source_panel(
    frame: &mut Frame<'_>,
    input: &ContextViewInput<'_>,
    document: &mut DocumentState,
    about: &mut Option<SourceAbout>,
    area: Rect,
    source_index: usize,
    numbered: bool,
) {
    let source = &input.inspection.context.sources[source_index];
    let width = area.width.saturating_sub(2);
    let theme = active_theme();
    if about.as_ref().is_none_or(|about| {
        about.source_index != source_index || about.width != width || about.theme != theme
    }) {
        // The box grows to every wrapped row while Contents keeps room; past that,
        // the full About overlay shows the rest.
        let metadata = source_metadata(input, source);
        let text = metadata
            .iter()
            .map(|(label, value)| format!("{}{value}", label.content))
            .collect::<Vec<_>>()
            .join("\n");
        let rows = metadata
            .into_iter()
            .flat_map(|(label, value)| wrap_labeled_line(label, value, width))
            .collect();
        *about = Some(SourceAbout {
            source_index,
            width,
            theme,
            rows,
            text,
        });
    }
    let about = about.as_ref().unwrap();
    let [metadata_area, _, document_area] = Layout::vertical([
        Constraint::Length((about.rows.len() as u16 + 2).min(area.height.saturating_sub(4))),
        Constraint::Length(1),
        Constraint::Min(3),
    ])
    .areas(area);
    render_about_box(frame, &about.rows, metadata_area, "a");
    render_plain_document(
        frame,
        document,
        document_area,
        " Contents ",
        &source.content,
        true,
        numbered,
    );
}

/// The About fields of a source as (label, value) pairs. Status names the state;
/// Why carries its reason, so the two never repeat each other.
fn source_metadata(
    input: &ContextViewInput<'_>,
    source: &ContextSource,
) -> Vec<(Span<'static>, Line<'static>)> {
    let field = |label: &'static str, value: Line<'static>| {
        (
            Span::styled(
                format!("{label:<11}"),
                Style::new().fg(active_theme().muted),
            ),
            value,
        )
    };
    let reason = source
        .state
        .reason(input.paths, &input.inspection.context.directory)
        .map_or_else(
            || "selected by the runtime".into(),
            |reason| relative_message(input.project_root, &reason),
        );
    let link = symlink_info(input.inspection, &source.path);
    let ownership = source_ownership(input, source)
        .unwrap_or_else(|| "existing file · mdmanager only inspects it".into());
    let mut metadata = vec![field("Path", Line::raw(source.display.clone()))];
    if let Some(info) = &link {
        metadata.extend([
            field("Type", Line::raw("symlink")),
            field("Points to", Line::raw(info.target.display().to_string())),
            field(
                "Target",
                Line::raw(symlink_target_status(
                    input
                        .global
                        .as_ref()
                        .zip(input.global_active_profile.as_deref()),
                    input.inspection,
                    input.local_repository,
                    input.project,
                    input.project_root,
                    &source.path,
                    info,
                )),
            ),
            field("Link", Line::raw("not managed by mdmanager")),
        ]);
    }
    metadata.extend([
        field(
            "Status",
            Line::styled(source_status(source), source_style(&source.state)),
        ),
        field("Scope", Line::raw(source.scope.clone())),
        field("Why", Line::raw(reason)),
    ]);
    if link.is_none() {
        metadata.push(field("Ownership", Line::raw(ownership)));
    }
    if !source.imports.is_empty() {
        metadata.push(field(
            "Imports",
            Line::raw(
                source
                    .imports
                    .iter()
                    .map(|path| {
                        display_path(path, input.paths, &input.inspection.context.directory)
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        ));
    }
    metadata
}

fn source_style(state: &SourceState) -> Style {
    match state {
        SourceState::Startup | SourceState::SelectedEmpty => {
            Style::new().fg(active_theme().success)
        }
        SourceState::Shadowed(_) | SourceState::Empty | SourceState::Excluded(_) => {
            Style::new().fg(active_theme().muted)
        }
        SourceState::Conditional(_) | SourceState::Relevant(_) | SourceState::Nested(_) => {
            Style::new().fg(active_theme().secondary)
        }
        SourceState::Truncated { .. } | SourceState::Ambiguous(_) | SourceState::Unreadable(_) => {
            Style::new().fg(active_theme().warning)
        }
    }
}

pub(super) fn context_entries(audit: &Audit, nested_expanded: bool) -> Vec<ContextEntry> {
    let mut entries = audit
        .sources
        .iter()
        .enumerate()
        .filter(|(_, source)| source.group != SourceGroup::Nested)
        .map(|(index, _)| ContextEntry::Source(index))
        .collect::<Vec<_>>();
    if !audit.warnings.is_empty() {
        entries.insert(0, ContextEntry::Warnings);
    }
    entries.extend((0..audit.grok_hooks.as_ref().map_or(0, Vec::len)).map(ContextEntry::GrokHook));
    entries.extend(
        (0..audit.antigravity_hooks.as_ref().map_or(0, Vec::len))
            .map(ContextEntry::AntigravityHook),
    );
    entries.extend(
        (0..audit.antigravity_plugins.as_ref().map_or(0, Vec::len))
            .map(ContextEntry::AntigravityPlugin),
    );
    if audit.runtime == ContextRuntime::Claude
        && audit
            .sources
            .iter()
            .any(|source| source.group == SourceGroup::Nested)
    {
        let nested_at = entries.len();
        entries.insert(nested_at, ContextEntry::Nested);
        if nested_expanded {
            let nested = audit
                .sources
                .iter()
                .enumerate()
                .filter(|(_, source)| source.group == SourceGroup::Nested)
                .map(|(index, _)| ContextEntry::Source(index))
                .collect::<Vec<_>>();
            entries.splice(nested_at + 1..nested_at + 1, nested);
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::super::tests::{draw, draw_at, finish_context_scan, fixture};
    use super::super::*;
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn source_about_refreshes_imports_at_the_same_path() {
        let (_home, repository, _paths, mut app) = fixture();
        let source = repository.path().join("CLAUDE.md");
        fs::write(&source, "@old-import.md\n").unwrap();
        app.reload_from_disk();
        app.open(View::Context);
        finish_context_scan(&mut app);
        app.context_entry_index = context_entries(&app.inspection.context, false)
            .iter()
            .position(|entry| match entry {
                ContextEntry::Source(index) => app.inspection.context.sources[*index]
                    .path
                    .ends_with("CLAUDE.md"),
                _ => false,
            })
            .unwrap();
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw(&mut app);
        assert!(
            screen
                .lines()
                .any(|row| row.contains("Imports") && row.contains("old-import.md")),
            "{screen}"
        );

        fs::write(&source, "@new-import.md\n").unwrap();
        app.reload_from_disk();
        let screen = draw(&mut app);
        assert!(
            screen
                .lines()
                .any(|row| row.contains("Imports") && row.contains("new-import.md")),
            "{screen}"
        );
    }

    #[test]
    fn source_about_shows_every_field_at_80x24() {
        // Grok excludes the project's AGENTS.md until the folder is trusted; that reason wraps.
        let (_home, repository, _paths, mut app) = fixture();
        app.select_runtime_resolved(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Grok)
                .unwrap(),
        );
        app.open(View::Context);
        app.context_entry_index = context_entries(&app.inspection.context, false)
            .iter()
            .position(|entry| {
                matches!(entry, ContextEntry::Source(index)
                    if matches!(app.inspection.context.sources[*index].state, SourceState::Excluded(_)))
            })
            .unwrap();
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw_at(&mut app, 80, 24);
        let rows = screen
            .lines()
            .map(|row| row.trim_matches('"').trim_matches('│').trim_end())
            .collect::<Vec<_>>();
        let row_starting = |label: &str| rows.iter().position(|row| row.starts_with(label));
        // Status names the state; only Why gives the reason.
        assert_eq!(rows[row_starting("Status").unwrap()], "Status     excluded");
        let why = row_starting("Why").unwrap();
        let ownership = row_starting("Ownership").unwrap();
        assert!(ownership > why + 1, "{screen}");
        for continuation in &rows[why + 1..ownership] {
            assert!(
                continuation.starts_with(&" ".repeat(11)) && !continuation[11..].starts_with(' '),
                "{screen}"
            );
        }
        assert!(rows[ownership + 1].starts_with('└'), "{screen}");

        // Too many rows for the box: the last row says so, and `a` shows every field.
        let imports = (1..=12)
            .map(|index| format!("team/instructions/domain-guidance-{index:02}.md"))
            .collect::<Vec<_>>();
        for import in &imports {
            let path = repository.path().join(import);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "Guidance.\n").unwrap();
        }
        fs::write(
            repository.path().join("CLAUDE.md"),
            imports
                .iter()
                .map(|import| format!("@{import}\n"))
                .collect::<String>(),
        )
        .unwrap();
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.select_runtime_resolved(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Claude)
                .unwrap(),
        );
        app.reload_from_disk();
        finish_context_scan(&mut app);
        app.context_entry_index = context_entries(&app.inspection.context, false)
            .iter()
            .position(|entry| {
                matches!(entry, ContextEntry::Source(index)
                    if app.inspection.context.sources[*index].path == repository.path().join("CLAUDE.md"))
            })
            .unwrap();
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw_at(&mut app, 80, 24);
        assert!(
            screen.contains("more rows · a shows every field"),
            "{screen}"
        );
        assert!(!screen.contains("domain-guidance-12"), "{screen}");
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        );
        assert!(matches!(app.view, View::Info { .. }));
        let mut seen = String::new();
        for _ in 0..4 {
            seen.push_str(&draw_at(&mut app, 80, 24));
            handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        }
        for import in &imports {
            let name = import.rsplit('/').next().unwrap();
            assert!(seen.contains(name), "{name}\n{seen}");
        }
        assert!(seen.contains("Ownership"), "{seen}");
    }

    #[test]
    fn grok_context_reaches_every_warning_at_narrow_and_wide_widths() {
        let (home, _repository, _paths, mut app) = fixture();
        // Four pairs of identical files give four warnings, more than fit above the sources.
        for (index, pair) in [
            [".grok/rules/team-conventions.md", ".claude/CLAUDE.md"],
            [".grok/AGENTS.md", ".cursor/AGENTS.md"],
            [".grok/rules/style.md", ".claude/rules/style.md"],
            [".cursor/rules/review.md", ".claude/rules/review.md"],
        ]
        .iter()
        .enumerate()
        {
            for file in pair {
                let path = home.path().join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, format!("Shared instruction number {index}.\n")).unwrap();
            }
        }
        app.select_runtime_resolved(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Grok)
                .unwrap(),
        );
        app.open(View::Context);
        let warnings = app.inspection.context.warnings.clone();
        assert_eq!(warnings.len(), 4, "{warnings:#?}");
        let shows = |screen: &str, warning: &str| {
            warning.split_whitespace().all(|word| screen.contains(word))
        };

        // The warnings row comes first and wraps its first warning at 80 columns.
        let screen = draw_at(&mut app, 80, 24);
        assert!(shows(&screen, &warnings[0]), "{screen}");
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Info { .. }));
        let screen = draw_at(&mut app, 80, 24);
        for warning in &warnings {
            assert!(shows(&screen, warning), "{warning}\n{screen}");
        }
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(matches!(
            context_entries(&app.inspection.context, false).get(app.context_entry_index),
            Some(ContextEntry::Source(_))
        ));

        // Wide, the selected warnings row lists every warning beside the chain.
        handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        let screen = draw_at(&mut app, 160, 40);
        for warning in &warnings {
            assert!(shows(&screen, warning), "{warning}\n{screen}");
        }
    }

    #[test]
    fn grok_context_lists_hook_files_at_narrow_and_wide_widths() {
        let (home, repository, _paths, mut app) = fixture();
        let settings = home.path().join(".claude/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        // Its labeled Hook row is 103 columns: whole in the preview at 200 columns.
        let command =
            "echo reviewing an intentionally longer but inert hook command for layout tests";
        fs::write(
            &settings,
            format!(
                "{{\n  \"hooks\": {{\n    \"SessionStart\": [\n      {{ \"hooks\": [ {{ \"type\": \"command\", \"command\": \"{command}\" }} ] }}\n    ]\n  }}\n}}\n"
            ),
        )
        .unwrap();
        let project_hooks = repository.path().join(".grok/hooks/guard.json");
        fs::create_dir_all(project_hooks.parent().unwrap()).unwrap();
        fs::write(
            &project_hooks,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"guard.sh"}]}]}}"#,
        )
        .unwrap();
        app.select_runtime(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Grok)
                .unwrap(),
        );
        app.open(View::Context);
        // Switching reads no instruction or hook file on the input thread; the reload worker
        // resolves them.
        assert!(app.context.resolving);
        assert!(app.inspection.context.grok_hooks.is_none());
        for (width, height) in [(80, 24), (160, 40)] {
            let screen = draw_at(&mut app, width, height);
            assert!(screen.contains("checking instructions"), "{screen}");
            assert!(!screen.contains("No persistent Markdown"), "{screen}");
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.inspection.context.grok_hooks.is_none() && Instant::now() < deadline {
            app.poll_reload();
            std::thread::yield_now();
        }
        let hook_entry = |app: &App, path: &std::path::Path| {
            let hooks = app.inspection.context.grok_hooks.as_ref().unwrap();
            context_entries(&app.inspection.context, false)
                .iter()
                .position(|entry| {
                    matches!(entry, ContextEntry::GrokHook(index) if hooks[*index].path == path)
                })
                .unwrap()
        };

        // Narrow, the hook rows follow the instructions and Enter shows what each one runs.
        app.context_entry_index = hook_entry(&app, &project_hooks);
        let screen = draw_at(&mut app, 80, 24);
        assert!(screen.contains("HOOKS · 1 run"), "{screen}");
        assert!(screen.contains("~/.claude/settings.json"), "{screen}");
        assert!(
            screen
                .lines()
                .any(|row| row.contains("guard.json") && row.contains("not run")),
            "{screen}"
        );
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Info { .. }));
        let screen = draw_at(&mut app, 80, 24);
        assert!(screen.contains("PreToolUse [Bash]: guard.sh"), "{screen}");
        assert!(screen.contains("trusted_folders.toml"), "{screen}");
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // A wrapped Hook value hangs under its value column, below the label's padding.
        app.context_entry_index = hook_entry(&app, &settings);
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw_at(&mut app, 80, 24);
        let rows = screen
            .lines()
            .map(|row| row.trim_matches('"').trim_start().trim_start_matches('│'))
            .collect::<Vec<_>>();
        let hook = rows
            .iter()
            .position(|row| row.starts_with("  Hook       SessionStart: echo"))
            .unwrap();
        assert!(
            rows[hook + 1].starts_with(&" ".repeat(13)) && !rows[hook + 1][13..].starts_with(' '),
            "{screen}"
        );
        // Wide, the overlay widens to its longest row and keeps the line whole.
        let screen = draw_at(&mut app, 200, 50);
        assert!(
            screen.contains(&format!("SessionStart: {command}")),
            "{screen}"
        );
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Wide, the selected hook file's summary and contents sit beside the list, and the
        // JSON keeps its indentation although Markdown is the render mode.
        assert_eq!(app.document.render_mode, RenderMode::Markdown);
        let screen = draw_at(&mut app, 200, 50);
        assert!(
            screen.contains(&format!("SessionStart: {command}")),
            "{screen}"
        );
        let column = |text: &str| {
            screen
                .lines()
                .find_map(|row| row.find(text).map(|byte| row[..byte].chars().count()))
                .unwrap()
        };
        assert_eq!(
            column("\"SessionStart\": ["),
            column("\"hooks\": {") + 2,
            "{screen}"
        );
        // Its text starts in the same margin as an instruction file's preview.
        let hook_margin = column("\"hooks\": {") - 2;
        app.context_entry_index = context_entries(&app.inspection.context, false)
            .iter()
            .position(|entry| matches!(entry, ContextEntry::Source(_)))
            .unwrap();
        let screen = draw_at(&mut app, 200, 50);
        let instruction_margin = screen
            .lines()
            .find_map(|row| row.find("Existing").map(|byte| row[..byte].chars().count()))
            .unwrap();
        assert_eq!(hook_margin, instruction_margin, "{screen}");
        app.context_entry_index = hook_entry(&app, &settings);

        // A refresh keeps the selected hook file and shows its new handlers.
        fs::write(
            &settings,
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"swarmr ping"},{"type":"command","command":"herdr state"}]}]}}"#,
        )
        .unwrap();
        app.reload_from_disk();
        assert_eq!(app.context_entry_index, hook_entry(&app, &settings));
        let screen = draw_at(&mut app, 160, 40);
        assert!(screen.contains("HOOKS · 2 run"), "{screen}");
        assert!(screen.contains("SessionStart: herdr state"), "{screen}");
    }

    #[test]
    fn antigravity_context_lists_hook_files_and_plugins_at_narrow_and_wide_widths() {
        let (home, repository, _paths, mut app) = fixture();
        let config = home.path().join(".gemini/config");
        let settings = home.path().join(".gemini/antigravity-cli/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(
            &settings,
            serde_json::json!({ "trustedWorkspaces": [repository.path()] }).to_string(),
        )
        .unwrap();
        let user_hooks = config.join("hooks.json");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            &user_hooks,
            "{\n  \"guard\": {\n    \"PreToolUse\": [\n      { \"matcher\": \"run_command\", \"hooks\": [ { \"command\": \"guard.sh\" } ] }\n    ]\n  }\n}\n",
        )
        .unwrap();
        let plugin = config.join("plugins/team");
        fs::create_dir_all(plugin.join("skills/review")).unwrap();
        fs::write(plugin.join("plugin.json"), r#"{"name": "team"}"#).unwrap();
        fs::write(
            plugin.join("skills/review/SKILL.md"),
            "---\nname: review\n---\n",
        )
        .unwrap();
        fs::write(
            plugin.join("hooks.json"),
            r#"{"team-ping": {"Stop": [{"command": "team ping"}]}}"#,
        )
        .unwrap();
        app.select_runtime(
            ContextRuntime::ALL
                .iter()
                .position(|runtime| *runtime == ContextRuntime::Antigravity)
                .unwrap(),
        );
        app.open(View::Context);
        // Switching reads no hook file or plugin on the input thread.
        assert!(app.context.resolving);
        assert!(app.inspection.context.antigravity_hooks.is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.inspection.context.antigravity_hooks.is_none() && Instant::now() < deadline {
            app.poll_reload();
            std::thread::yield_now();
        }
        let entry = |app: &App, path: &std::path::Path| {
            context_entries(&app.inspection.context, false)
                .into_iter()
                .position(|entry| {
                    context_report_item(&app.inspection.context, entry, &app.paths)
                        .is_some_and(|item| item.path == path)
                })
                .unwrap()
        };

        // Narrow, hook files and plugins follow the instructions; Enter shows each in full.
        app.context_entry_index = entry(&app, &plugin);
        let screen = draw_at(&mut app, 80, 24);
        assert!(screen.contains("HOOKS · 2 run"), "{screen}");
        assert!(screen.contains("PLUGINS · 1 on"), "{screen}");
        assert!(
            screen
                .lines()
                .any(|row| row.contains("~/.gemini/config/hooks.json") && row.contains("user")),
            "{screen}"
        );
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw_at(&mut app, 80, 24);
        assert!(screen.contains("Skills     review"), "{screen}");
        assert!(screen.contains("Hooks      team-ping"), "{screen}");
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.context_entry_index = entry(&app, &user_hooks);
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw_at(&mut app, 80, 24);
        assert!(
            screen.contains("guard · PreToolUse [run_command]: guard.sh"),
            "{screen}"
        );
        assert!(screen.contains("Cwd        ~/.gemini/config"), "{screen}");
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Wide, the hook file's JSON sits beside the list in an instruction preview's margin.
        let screen = draw_at(&mut app, 200, 50);
        let column = |screen: &str, text: &str| {
            screen
                .lines()
                .find_map(|row| row.find(text).map(|byte| row[..byte].chars().count()))
                .unwrap()
        };
        assert_eq!(
            column(&screen, "\"PreToolUse\": ["),
            column(&screen, "\"guard\": {") + 2,
            "{screen}"
        );
        let hook_margin = column(&screen, "\"guard\": {") - 2;
        app.context_entry_index = context_entries(&app.inspection.context, false)
            .iter()
            .position(|entry| matches!(entry, ContextEntry::Source(_)))
            .unwrap();
        let screen = draw_at(&mut app, 200, 50);
        assert_eq!(hook_margin, column(&screen, "Existing"), "{screen}");

        // A refresh keeps the selected hook file and shows its new hooks.
        app.context_entry_index = entry(&app, &user_hooks);
        fs::write(
            &user_hooks,
            r#"{"guard": {"Stop": [{"command": "a"}, {"command": "b"}]}}"#,
        )
        .unwrap();
        app.reload_from_disk();
        assert_eq!(app.context_entry_index, entry(&app, &user_hooks));
        let screen = draw_at(&mut app, 160, 40);
        assert!(screen.contains("HOOKS · 3 run"), "{screen}");
        assert!(screen.contains("guard · Stop: b"), "{screen}");
    }

    #[test]
    fn claude_nested_sources_expand_in_place() {
        let (_home, repository, _paths, mut app) = fixture();
        assert!(app.context.is_scanning());
        fs::create_dir(repository.path().join("child")).unwrap();
        fs::write(repository.path().join("child/CLAUDE.md"), "# Child\n").unwrap();
        app.reload_from_disk();
        assert!(app.context.is_scanning());
        assert!(draw(&mut app).contains("checking subfolders"));
        app.open(View::Context);
        assert!(
            !context_entries(&app.inspection.context, app.context_nested_expanded)
                .contains(&ContextEntry::Nested)
        );
        assert!(draw(&mut app).contains("checking subfolders…"));
        assert!(app.animating());
        // The theme picker replaces the page, so the spinner's timer requests no frames.
        app.open_theme_picker();
        draw(&mut app);
        assert!(!app.animating());
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        finish_context_scan(&mut app);
        // Scan sources join the accepted signature, so they do not look like a disk change.
        assert_eq!(
            app.watcher.signature,
            super::super::reload::current_watch_signature(&app.watch_input())
        );
        let screen = draw(&mut app);
        assert!(screen.contains("SUBFOLDER INSTRUCTIONS · 1 file"));
        app.context_entry_index =
            context_entries(&app.inspection.context, app.context_nested_expanded)
                .iter()
                .position(|entry| *entry == ContextEntry::Nested)
                .unwrap();
        assert!(app.message.is_none());
        assert!(draw(&mut app).contains("enter show"));
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let screen = draw(&mut app);
        assert!(screen.contains("SUBFOLDER INSTRUCTIONS · 1 file"));
        assert!(screen.contains("enter hide"));
        assert!(screen.contains("child/CLAUDE.md"));

        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let stacked = draw_at(&mut app, 90, 36);
        assert!(stacked.contains("child/CLAUDE.md"));
        assert!(stacked.contains("About"));

        app.back();
        let home = draw(&mut app);
        assert!(home.contains("1 load when relevant"));
        assert!(!home.contains("checking subfolders"));

        fs::remove_file(repository.path().join("child/CLAUDE.md")).unwrap();
        app.reload_from_disk();
        assert!(app.context.is_scanning());
        finish_context_scan(&mut app);
        let home = draw(&mut app);
        assert!(!home.contains("load when relevant"));
        assert!(!home.contains("checking subfolders"));
        app.open(View::Context);
        assert!(!context_entries(&app.inspection.context, true).contains(&ContextEntry::Nested));
    }

    #[test]
    fn empty_context_retains_scan_diagnostics_without_a_selection() {
        let (_home, repository, _paths, mut app) = fixture();
        app.open(View::Context);
        finish_context_scan(&mut app);
        app.inspection.context.sources.clear();
        app.context.audit.sources.clear();
        assert!(app.inspection.context.warnings.is_empty());
        let normal = draw(&mut app);
        assert!(normal.contains("No persistent Markdown"));
        assert!(!normal.contains("SUBFOLDER INSTRUCTIONS"));
        assert!(context_entries(&app.inspection.context, false).is_empty());
        assert!(!app.context_preview);

        app.context.scan_status = ContextScanStatus::Complete {
            unreadable: vec![repository.path().join("unreadable-marker")],
        };
        assert!(draw(&mut app).contains("unreadable-marker"));

        app.context.scan_status = ContextScanStatus::Failed;
        let backend = TestBackend::new(100, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|cell| cell.fg == active_theme().warning
                    && cell.symbol().chars().any(char::is_alphabetic))
        );
        assert!(
            terminal
                .backend()
                .to_string()
                .contains("No persistent Markdown")
        );
        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Context));

        app.context.scan_status = ContextScanStatus::Scanning;
        assert!(draw(&mut app).contains("checking subfolders"));
        assert!(!app.context_preview);
    }
}
