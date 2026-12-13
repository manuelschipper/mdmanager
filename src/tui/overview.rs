use super::inspection::HomeItem;
use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState};
use unicode_width::UnicodeWidthStr;

use super::active_theme;
use super::context_ui::ContextScanStatus;
use super::document::{COMPACT_WIDTH, DocumentState, pad_right, relative_message, truncate_start};
use super::inspection::loaded_at_startup;
use super::inspection::{
    InstructionInspection, InstructionStatus, ManagedRef, SymlinkInfo, SymlinkResolution,
    managed_destination, managed_workspace, symlink_info,
};
use crate::config::{GlobalConfig, Paths, target_display_name};
use crate::context::{ContextRuntime, ContextSource, SourceGroup, display_path};
use crate::deploy::GlobalTargetStatus;
use crate::local::{self, LocalRepository};
use crate::project::{self, Workspace};

const HOME_MIN_WIDTH: u16 = 80;
/// The Hooks group: its one row is its own heading, `HOOKS · 3 hooks · 2 problems`.
const HOOKS_GROUP: &str = "HOOKS";

/// Borrowed overview inputs from the session's accepted observations.
pub(super) struct OverviewInput<'a> {
    pub(super) global: &'a Option<GlobalConfig>,
    pub(super) global_active_profile: &'a Option<String>,
    /// Why the Global manifest or its deployment state was refused, when it was.
    pub(super) global_error: &'a Option<String>,
    pub(super) global_sources: &'a Vec<(ContextRuntime, ContextSource)>,
    pub(super) inspection: &'a InstructionInspection,
    pub(super) is_home: bool,
    pub(super) local_repository: &'a Option<LocalRepository>,
    pub(super) message: &'a Option<(bool, String)>,
    pub(super) paths: &'a Paths,
    pub(super) project: &'a Option<Workspace>,
    pub(super) project_root: &'a PathBuf,
    pub(super) scan_spinner: Option<&'static str>,
    pub(super) scan_status: &'a ContextScanStatus,
    // A runtime switch's audit is still being resolved on the reload worker.
    pub(super) context_resolving: bool,
}

#[derive(Clone, Copy)]
enum HomeSignal {
    Current,
    Changed,
    External,
    Missing,
    Invalid,
}

pub(super) fn home_item_key(item: &HomeItem) -> String {
    match item {
        HomeItem::Context => "context".into(),
        HomeItem::Hooks => "hooks".into(),
        HomeItem::ProjectInvalid => "project-invalid".into(),
        HomeItem::ProjectMissing(id) => format!("project-missing:{id}"),
        HomeItem::ProjectTarget(id) => format!("project:{id}"),
        HomeItem::ProjectExternal { id, .. } => format!("project-external:{id}"),
        HomeItem::LocalDisable(runtime, _) => format!("local-disable:{runtime:?}"),
        HomeItem::LocalInvalid(_) => "local-invalid".into(),
        HomeItem::LocalMissing(target) => format!("local-missing:{}", target.id()),
        HomeItem::LocalExternal(target, _) => format!("local-external:{}", target.id()),
        HomeItem::LocalTarget(target) => format!("local:{}", target.id()),
        HomeItem::GlobalInvalid => "global-invalid".into(),
        HomeItem::GlobalSetup => "global-setup".into(),
        HomeItem::GlobalExternal(index) => format!("global-external:{index}"),
        HomeItem::GlobalOwned(index) => format!("global-owned:{index}"),
        HomeItem::GlobalTarget(id) => format!("global:{id}"),
        HomeItem::Library => "library".into(),
    }
}

pub(super) fn home_target_reference(
    input: &OverviewInput<'_>,
    home_index: &usize,
) -> Option<ManagedRef> {
    match input.inspection.home_items.clone().get(*home_index)? {
        HomeItem::ProjectTarget(id) => Some(ManagedRef::Project(id.clone())),
        HomeItem::LocalTarget(target) => Some(ManagedRef::Local(*target)),
        HomeItem::GlobalTarget(target) => {
            input
                .global_active_profile
                .as_ref()
                .map(|profile| ManagedRef::Global {
                    profile: profile.clone(),
                    target: target.clone(),
                })
        }
        _ => None,
    }
}

pub(super) fn home_canvas_width(input: &OverviewInput<'_>, available: u16) -> u16 {
    let item_width = input
        .inspection
        .home_items
        .clone()
        .iter()
        .map(|item| {
            home_line(input, item, usize::MAX)
                .width()
                .max(home_group_title(input, home_group(item)).width())
                + 4
        })
        .max()
        .unwrap_or(0);
    let header_width = home_header_line(input).map_or(0, |line| line.width() + 2);
    let footer_width = UnicodeWidthStr::width(
        "↑↓ select   enter open   d difference   r runtime   t theme   ? help   q quit",
    ) + 2;
    let desired = item_width
        .max(header_width)
        .max(footer_width)
        .clamp(usize::from(HOME_MIN_WIDTH), usize::from(COMPACT_WIDTH));
    u16::try_from(desired)
        .unwrap_or(COMPACT_WIDTH)
        .min(available)
}

pub(super) fn home_canvas_height(input: &OverviewInput<'_>) -> u16 {
    let items = input.inspection.home_items.clone();
    let mut groups = 0usize;
    let mut titles = 0usize;
    let mut previous = "";
    for item in &items {
        let group = home_group(item);
        if group != previous {
            groups += 1;
            titles += usize::from(group != HOOKS_GROUP);
            previous = group;
        }
    }
    let rows = items.len() + titles + groups.saturating_sub(1);
    u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_add(8)
        .max(16)
}

pub(super) fn home_group(item: &HomeItem) -> &'static str {
    match item {
        HomeItem::Context => "CONTEXT",
        HomeItem::Hooks => HOOKS_GROUP,
        HomeItem::ProjectInvalid
        | HomeItem::ProjectMissing(_)
        | HomeItem::ProjectTarget(_)
        | HomeItem::ProjectExternal { .. } => "PROJECT",
        HomeItem::LocalDisable(_, _)
        | HomeItem::LocalInvalid(_)
        | HomeItem::LocalMissing(_)
        | HomeItem::LocalExternal(_, _)
        | HomeItem::LocalTarget(_) => "LOCAL",
        HomeItem::GlobalInvalid
        | HomeItem::GlobalSetup
        | HomeItem::GlobalExternal(_)
        | HomeItem::GlobalOwned(_)
        | HomeItem::GlobalTarget(_) => "GLOBAL",
        HomeItem::Library => "LIBRARY",
    }
}

fn home_group_title(input: &OverviewInput<'_>, group: &str) -> String {
    match group {
        "CONTEXT" => format!("CONTEXT · {}", input.inspection.context.runtime.label()),
        "PROJECT" => format!(
            "PROJECT INSTRUCTIONS · {} · committed + shared",
            input
                .project_root
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("project")
        ),
        "LOCAL" => "LOCAL INSTRUCTIONS · this repository + this machine".into(),
        "GLOBAL" => match (&input.global, &input.global_active_profile) {
            (Some(_), Some(profile)) => {
                format!("GLOBAL INSTRUCTIONS · PROFILE {profile} (active)")
            }
            (Some(_), None) => "GLOBAL INSTRUCTIONS · no active Profile".into(),
            _ => "GLOBAL INSTRUCTIONS · this machine".into(),
        },
        "LIBRARY" => "LIBRARY".into(),
        _ => group.into(),
    }
}

/// The Home header's second row: a message, the getting-started prompt when no Global
/// manifest exists, or a blank row. `None` off Home.
pub(super) fn home_header_line(input: &OverviewInput<'_>) -> Option<Line<'static>> {
    if !input.is_home {
        return None;
    }
    if let Some((ok, text)) = &input.message {
        return Some(Line::styled(
            format!(
                "{} {}",
                if *ok { "●" } else { "!" },
                relative_message(input.project_root, text)
            ),
            Style::new().fg(if *ok {
                active_theme().success
            } else {
                active_theme().error
            }),
        ));
    }
    // Only a home without a Global manifest is told how to get started. A configured
    // home, or one whose manifest was refused (its GLOBAL row reports why), keeps the row
    // blank so the header, and a message shown in it, stay where they are.
    if input.global.is_some() || input.global_error.is_some() {
        return Some(Line::default());
    }
    Some(Line::from(vec![
        Span::styled(
            "Ask your coding agent to read ",
            Style::new().fg(active_theme().muted),
        ),
        Span::styled(
            "mdmanager docs start",
            Style::new()
                .fg(active_theme().secondary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" to get started.", Style::new().fg(active_theme().muted)),
    ]))
}

/// Home rows use the accepted inspection generation and remain read-only.
pub(super) fn render_home(
    frame: &mut Frame<'_>,
    input: &OverviewInput<'_>,
    document: &mut DocumentState,
    home_index: &mut usize,
    area: Rect,
) -> Option<Rect> {
    document.scroll = 0;
    document.max_scroll = 0;
    let items = input.inspection.home_items.clone();
    (*home_index) = (*home_index).min(items.len().saturating_sub(1));
    // Rows sit inside the border, after the two-column selection marker.
    let line_width = usize::from(area.width.saturating_sub(4));
    let mut rows = Vec::new();
    let mut selected_row = 0;
    let mut context_row = None;
    let mut previous_group = "";
    for (index, item) in items.iter().enumerate() {
        let group = home_group(item);
        if group != previous_group {
            if !rows.is_empty() {
                rows.push(ListItem::new(""));
            }
            if group != HOOKS_GROUP {
                let title = home_group_title(input, group);
                rows.push(ListItem::new(Line::styled(
                    title,
                    Style::new()
                        .fg(active_theme().secondary)
                        .add_modifier(Modifier::BOLD),
                )));
            }
            previous_group = group;
        }
        if index == (*home_index) {
            selected_row = rows.len();
        }
        if matches!(item, HomeItem::Context) {
            context_row = Some(rows.len());
        }
        rows.push(ListItem::new(home_line(input, item, line_width)));
    }
    let mut state = ListState::default().with_selected(Some(selected_row));
    let block = Block::default()
        .border_style(Style::new().fg(active_theme().dim))
        .style(Style::new().bg(active_theme().surface))
        .borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_stateful_widget(
        List::new(rows)
            .block(block)
            .highlight_style(active_theme().selected())
            .highlight_symbol("▸ "),
        area,
        &mut state,
    );
    let row = context_row?.checked_sub(state.offset())?;
    (row < usize::from(inner.height))
        .then(|| Rect::new(inner.x, inner.y + row as u16, inner.width, 1))
}

/// One Home row. `width` is the columns the row may use; Global paths shorten to keep
/// their status whole within it.
fn home_line(input: &OverviewInput<'_>, item: &HomeItem, width: usize) -> Line<'static> {
    match item {
        HomeItem::Context if input.context_resolving => Line::styled(
            "  checking instructions…",
            Style::new().fg(active_theme().muted),
        ),
        HomeItem::Context => {
            let startup = input
                .inspection
                .context
                .sources
                .iter()
                .filter(|source| loaded_at_startup(source))
                .count();
            let relevant = input
                .inspection
                .context
                .sources
                .iter()
                .filter(|source| {
                    matches!(
                        source.group,
                        SourceGroup::PathFiltered | SourceGroup::Nested
                    )
                })
                .count();
            let sources = if startup == 1 { "source" } else { "sources" };
            let mut text = format!("  {startup} {sources} at startup");
            if relevant > 0 {
                text.push_str(&format!(" · {relevant} load when relevant"));
            }
            let mut spans = vec![Span::raw(text)];
            let scan = match input.scan_status {
                ContextScanStatus::NotStarted => Some(" · open Context to check subfolders".into()),
                ContextScanStatus::Scanning => Some(input.scan_spinner.map_or_else(
                    || " · checking subfolders…".into(),
                    |spinner| format!(" · {spinner} checking subfolders…"),
                )),
                _ => None,
            };
            if let Some(scan) = scan {
                spans.push(Span::styled(scan, Style::new().fg(active_theme().muted)));
            }
            Line::from(spans)
        }
        HomeItem::Hooks => hooks_home_line(input),
        HomeItem::ProjectInvalid => Line::styled(
            "  project.toml is invalid · Enter details",
            Style::new().fg(active_theme().error),
        ),
        HomeItem::ProjectMissing(id) => home_status_line(
            project::target_filename(id).expect("validated Project target"),
            20,
            "not found",
            HomeSignal::Missing,
        ),
        HomeItem::ProjectTarget(id) => {
            let status = input
                .project
                .as_ref()
                .and_then(|_| {
                    managed_workspace(
                        &input.inspection.managed,
                        &ManagedRef::Project(id.to_owned()),
                    )
                    .ok()
                })
                .map_or("invalid".to_owned(), |view| match view.problem {
                    Some(_) => format!(
                        "{} · lists agents Sections · Enter details",
                        view.instruction_status.label()
                    ),
                    None => view.instruction_status.label().to_owned(),
                });
            home_status_line(
                project::target_filename(id).expect("validated Project target"),
                20,
                &format!("managed by mdmanager · {status}"),
                managed_home_signal(input, &ManagedRef::Project(id.clone())),
            )
        }
        HomeItem::ProjectExternal { path, .. } => {
            let file = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("instruction file");
            let status = symlink_info(input.inspection, path).map_or_else(
                || "existing · not managed by mdmanager".into(),
                |info| symlink_home_status(input, &info),
            );
            home_status_line(file, 20, &status, external_home_signal(input, path))
        }
        HomeItem::LocalDisable(runtime, status) => {
            let status = match status {
                local::DisableStatus::Owned => "excluded locally",
                local::DisableStatus::Modified => "exclusion changed outside mdmanager",
                local::DisableStatus::Missing => "owned exclusion file is missing",
                local::DisableStatus::None => "not configured",
            };
            Line::raw(format!("  {} {status}", pad_right(runtime.label(), 12)))
        }
        HomeItem::LocalInvalid(_) => Line::styled(
            "  Local Instructions unavailable · Enter details",
            Style::new().fg(active_theme().error),
        ),
        HomeItem::LocalMissing(target) => {
            home_status_line(target.filename(), 20, "not found", HomeSignal::Missing)
        }
        HomeItem::LocalExternal(target, path) => {
            let status = symlink_info(input.inspection, path).map_or_else(
                || "existing · not managed by mdmanager".into(),
                |info| symlink_home_status(input, &info),
            );
            home_status_line(
                target.filename(),
                20,
                &status,
                external_home_signal(input, path),
            )
        }
        HomeItem::LocalTarget(target) => {
            let status = input
                .local_repository
                .as_ref()
                .and_then(|_| {
                    managed_workspace(&input.inspection.managed, &ManagedRef::Local(*target)).ok()
                })
                .map_or_else(
                    || "invalid".into(),
                    |view| {
                        if view.instruction_status
                            == InstructionStatus::Local(local::LocalTargetStatus::External)
                        {
                            view.instruction_status.label().into()
                        } else {
                            format!("managed by mdmanager · {}", view.instruction_status.label())
                        }
                    },
                );
            home_status_line(
                target.filename(),
                20,
                &status,
                managed_home_signal(input, &ManagedRef::Local(*target)),
            )
        }
        HomeItem::GlobalInvalid => Line::styled(
            if input.global.is_some() {
                "  Deployment state needs attention · Enter details"
            } else {
                "  Global Instructions unavailable · Enter details"
            },
            Style::new().fg(active_theme().error),
        ),
        HomeItem::GlobalSetup => Line::styled(
            "  No global instruction files found · Enter details",
            Style::new().fg(active_theme().muted),
        ),
        HomeItem::GlobalExternal(index) => input.global_sources.get(*index).map_or_else(
            || Line::raw("  unknown global source"),
            |(runtime, source)| {
                global_file_line(
                    input,
                    &global_source_name(input, *runtime, source),
                    &source.display,
                    &global_source_status(input, source),
                    width,
                )
            },
        ),
        HomeItem::GlobalOwned(index) => {
            input.inspection.global_owned_files.get(*index).map_or_else(
                || Line::raw("  unknown owned global file"),
                |file| {
                    global_file_line(
                        input,
                        &file.name,
                        &owned_file_display(input, &file.path),
                        &file.home_status(),
                        width,
                    )
                },
            )
        }
        HomeItem::GlobalTarget(id) => {
            let status = input
                .global
                .as_ref()
                .and_then(|global| global.target_path(id).ok())
                .and_then(|path| {
                    symlink_info(input.inspection, &path)
                        .map(|info| global_symlink_home_status(input, id, &path, &info))
                })
                .unwrap_or_else(|| match (&input.global, &input.global_active_profile) {
                    (Some(_), Some(profile)) => managed_workspace(
                        &input.inspection.managed,
                        &ManagedRef::Global {
                            profile: profile.to_owned(),
                            target: id.to_owned(),
                        },
                    )
                    .map_or_else(
                        |_| "invalid".into(),
                        |view| {
                            if view.instruction_status
                                == InstructionStatus::Global(GlobalTargetStatus::Unmanaged)
                            {
                                view.instruction_status.label().into()
                            } else if view.problem.is_some() {
                                // The only Global problem: the Grok Build terminal app skips
                                // the rule; the details name the setting and the fix.
                                format!(
                                    "managed by mdmanager · {} · terminal app skips it · Enter details",
                                    view.instruction_status.label()
                                )
                            } else {
                                format!(
                                    "managed by mdmanager · {}",
                                    view.instruction_status.label()
                                )
                            }
                        },
                    ),
                    _ => "not applied yet".into(),
                });
            home_status_line(
                &target_display_name(id),
                12,
                &status,
                if input
                    .global
                    .as_ref()
                    .and_then(|global| global.target_path(id).ok())
                    .is_some_and(|path| symlink_info(input.inspection, &path).is_some())
                {
                    HomeSignal::Invalid
                } else {
                    input
                        .global_active_profile
                        .as_ref()
                        .map_or(HomeSignal::Missing, |profile| {
                            managed_home_signal(
                                input,
                                &ManagedRef::Global {
                                    profile: profile.clone(),
                                    target: id.clone(),
                                },
                            )
                        })
                },
            )
        }
        HomeItem::Library if input.global.is_none() && input.global_error.is_some() => {
            // The Global manifest was refused: only Project Sections can be browsed.
            let project = input
                .project
                .as_ref()
                .map_or(0, |project| project.manifest.sections.len());
            let mut detail = "  · Personal library unavailable".to_owned();
            if input.project.is_some() {
                detail.push_str(&format!(
                    " · {project} Project Section{}",
                    if project == 1 { "" } else { "s" }
                ));
            } else {
                detail.push_str(" · Enter details");
            }
            Line::from(vec![
                Span::raw("  Browse Profiles & Sections"),
                Span::styled(detail, Style::new().fg(active_theme().warning)),
            ])
        }
        HomeItem::Library => {
            let profiles = input
                .global
                .as_ref()
                .map_or(0, |global| global.profile_names().count());
            let personal = input
                .global
                .as_ref()
                .map_or(0, |global| global.manifest.sections.len());
            let project = input
                .project
                .as_ref()
                .map_or(0, |project| project.manifest.sections.len());
            let sections = personal + project;
            Line::from(vec![
                Span::raw("  Browse Profiles & Sections"),
                Span::styled(
                    format!(
                        "  · {profiles} Profile{} · {sections} Section{}",
                        if profiles == 1 { "" } else { "s" },
                        if sections == 1 { "" } else { "s" }
                    ),
                    Style::new().fg(active_theme().muted),
                ),
            ])
        }
    }
}

/// What Home says about a Global source mdmanager does not manage.
/// The Home HOOKS row: how many hooks any runtime has here and how many problems they have,
/// or `all run`; `checking hooks…` until the reload worker's first hook report arrives.
fn hooks_home_line(input: &OverviewInput<'_>) -> Line<'static> {
    let heading = Span::styled(
        format!("{HOOKS_GROUP} · "),
        Style::new()
            .fg(active_theme().secondary)
            .add_modifier(Modifier::BOLD),
    );
    let Some(report) = &input.inspection.hook_report else {
        return Line::from(vec![
            heading,
            Span::styled("checking hooks…", Style::new().fg(active_theme().muted)),
        ]);
    };
    let hooks = report.rows().len();
    if hooks == 0 {
        return Line::from(vec![
            heading,
            Span::styled("no hooks", Style::new().fg(active_theme().muted)),
        ]);
    }
    let problems = report.problems().len();
    Line::from(vec![
        heading,
        Span::raw(format!(
            "{hooks} hook{} · ",
            if hooks == 1 { "" } else { "s" }
        )),
        match problems {
            0 => Span::styled("all run", Style::new().fg(active_theme().success)),
            count => Span::styled(
                format!("{count} problem{}", if count == 1 { "" } else { "s" }),
                Style::new().fg(active_theme().warning),
            ),
        },
    ])
}

/// A Global source's Home name: the recorded target's name when deployment state owns the file,
/// so a file both Grok Build apps load carries the name `mdmanager status` gives its target,
/// else the first runtime that loads it.
fn global_source_name(
    input: &OverviewInput<'_>,
    runtime: ContextRuntime,
    source: &ContextSource,
) -> String {
    input
        .inspection
        .owned_global_file(&source.path)
        .map_or_else(|| runtime.label().to_owned(), |owned| owned.name.clone())
}

/// A Global source's Home status: its ownership record when deployment state has one, else
/// its symlink status or `existing · not managed by mdmanager`.
fn global_source_status(input: &OverviewInput<'_>, source: &ContextSource) -> String {
    if let Some(owned) = input.inspection.owned_global_file(&source.path) {
        return owned.home_status();
    }
    symlink_info(input.inspection, &source.path).map_or_else(
        || "existing · not managed by mdmanager".into(),
        |info| symlink_home_status(input, &info),
    )
}

fn owned_file_display(input: &OverviewInput<'_>, path: &Path) -> String {
    display_path(path, input.paths, &input.inspection.context.directory)
}

/// One Global file row: a name column, the path, and its status. Names align on the longest
/// one any Global file row shows, such as `Grok Build`; paths align on the longest one, within
/// what the widest name and status leave of the row, and a longer path loses its start.
fn global_file_line(
    input: &OverviewInput<'_>,
    name: &str,
    display: &str,
    status: &str,
    width: usize,
) -> Line<'static> {
    let sources = input.global_sources.iter().map(|(runtime, source)| {
        (
            UnicodeWidthStr::width(global_source_name(input, *runtime, source).as_str()),
            UnicodeWidthStr::width(source.display.as_str()),
            UnicodeWidthStr::width(global_source_status(input, source).as_str()),
        )
    });
    let owned = input
        .inspection
        .home_items
        .iter()
        .filter_map(|item| match item {
            HomeItem::GlobalOwned(index) => input.inspection.global_owned_files.get(*index),
            _ => None,
        })
        .map(|file| {
            (
                UnicodeWidthStr::width(file.name.as_str()),
                UnicodeWidthStr::width(owned_file_display(input, &file.path).as_str()),
                UnicodeWidthStr::width(file.home_status().as_str()),
            )
        });
    let (longest_name, longest_path, longest_status) = sources.chain(owned).fold(
        (0, 0, 0),
        |(name, path, status), (row_name, row_path, row_status)| {
            (
                name.max(row_name),
                path.max(row_path),
                status.max(row_status),
            )
        },
    );
    // The indent and two separators take 4 columns beside the name column.
    let path_width = longest_path.min(width.saturating_sub(longest_status + longest_name + 4));
    Line::raw(format!(
        "  {} {} {status}",
        pad_right(name, longest_name),
        pad_right(&truncate_start(display, path_width), path_width),
    ))
}

fn managed_home_signal(input: &OverviewInput<'_>, reference: &ManagedRef) -> HomeSignal {
    managed_workspace(&input.inspection.managed, reference).map_or(HomeSignal::Invalid, |view| {
        if view.problem.is_some() {
            return HomeSignal::Changed;
        }
        match view.instruction_status {
            InstructionStatus::Project(project::ProjectTargetStatus::Current)
            | InstructionStatus::Local(local::LocalTargetStatus::Current)
            | InstructionStatus::Global(GlobalTargetStatus::Current) => HomeSignal::Current,
            InstructionStatus::Project(project::ProjectTargetStatus::OutOfSync)
            | InstructionStatus::Local(local::LocalTargetStatus::Stale)
            | InstructionStatus::Global(GlobalTargetStatus::Stale) => HomeSignal::Changed,
            InstructionStatus::Local(local::LocalTargetStatus::External)
            | InstructionStatus::Global(GlobalTargetStatus::Unmanaged) => HomeSignal::External,
            InstructionStatus::Project(project::ProjectTargetStatus::Missing)
            | InstructionStatus::Local(local::LocalTargetStatus::Missing)
            | InstructionStatus::Global(GlobalTargetStatus::Missing) => HomeSignal::Missing,
            _ => HomeSignal::Invalid,
        }
    })
}

fn external_home_signal(input: &OverviewInput<'_>, path: &Path) -> HomeSignal {
    if symlink_info(input.inspection, path).is_some() {
        HomeSignal::Invalid
    } else {
        HomeSignal::External
    }
}

fn home_status_line(label: &str, width: usize, status: &str, signal: HomeSignal) -> Line<'static> {
    let (signal, color) = match signal {
        HomeSignal::Current => ("●", active_theme().success),
        HomeSignal::Changed => ("◐", active_theme().warning),
        HomeSignal::External => ("◇", active_theme().secondary),
        HomeSignal::Missing => ("○", active_theme().muted),
        HomeSignal::Invalid => ("!", active_theme().error),
    };
    Line::from(vec![
        Span::raw(format!("  {}", pad_right(label, width))),
        Span::styled(format!("{signal} {status}"), Style::new().fg(color)),
    ])
}

fn symlink_home_status(input: &OverviewInput<'_>, info: &SymlinkInfo) -> String {
    let target = if info.target.is_absolute() {
        display_path(
            &info.target,
            input.paths,
            &input.inspection.context.directory,
        )
    } else {
        info.target.display().to_string()
    };
    match &info.resolution {
        SymlinkResolution::Resolved(resolved) => {
            if let Some(destination) = managed_destination(
                input
                    .global
                    .as_ref()
                    .zip(input.global_active_profile.as_deref()),
                input.inspection,
                input.local_repository,
                input.project,
                resolved,
            ) {
                format!(
                    "symlink → {target} · target managed · {}",
                    destination
                        .status
                        .map_or("invalid", InstructionStatus::label)
                )
            } else {
                format!("symlink → {target} · target not managed by mdmanager")
            }
        }
        SymlinkResolution::Missing => format!("broken symlink → {target}"),
        SymlinkResolution::Unresolved => format!("unresolved symlink → {target}"),
    }
}

pub(super) fn global_symlink_home_status(
    input: &OverviewInput<'_>,
    id: &str,
    path: &Path,
    info: &SymlinkInfo,
) -> String {
    let target = if info.target.is_absolute() {
        display_path(
            &info.target,
            input.paths,
            &input.inspection.context.directory,
        )
    } else {
        info.target.display().to_string()
    };
    let SymlinkResolution::Resolved(resolved) = &info.resolution else {
        return match &info.resolution {
            SymlinkResolution::Missing => format!("broken symlink → {target}"),
            SymlinkResolution::Unresolved => format!("unresolved symlink → {target}"),
            SymlinkResolution::Resolved(_) => unreachable!(),
        };
    };
    let destination = managed_destination(
        input
            .global
            .as_ref()
            .zip(input.global_active_profile.as_deref()),
        input.inspection,
        input.local_repository,
        input.project,
        resolved,
    )
    .map_or_else(
        || "target not managed by mdmanager".into(),
        |destination| {
            if destination
                .status
                .is_some_and(InstructionStatus::is_current)
            {
                "target managed".into()
            } else {
                format!(
                    "target managed · {}",
                    destination
                        .status
                        .map_or("invalid", InstructionStatus::label)
                )
            }
        },
    );
    let comparison = input
        .global
        .as_ref()
        .zip(input.global_active_profile.as_deref())
        .and_then(|(global, profile)| global.render(profile, id).ok())
        .zip(input.inspection.document(path).ok())
        .map_or("no active Profile", |(expected, deployed)| {
            if *expected == *deployed {
                "matches Profile"
            } else {
                "differs from Profile"
            }
        });
    format!("symlink → {target} · {destination} · {comparison}")
}

#[cfg(test)]
mod tests {
    use super::super::tests::{draw, draw_at, fixture, global_fixture};
    use super::super::*;
    use super::*;
    use crate::deploy;
    use std::fs;

    use super::super::inspection::{external_file_about, symlink_info};

    #[test]
    fn home_keeps_the_existing_groups() {
        let (_home, _repository, _paths, mut app) = fixture();
        let screen = draw(&mut app);
        assert!(screen.contains("CONTEXT"));
        assert!(screen.contains("CONTEXT · Claude"));
        assert!(screen.contains(" at startup"));
        assert!(!screen.contains("0 conditional"));
        assert!(!screen.contains("Enter inspect"));
        assert!(screen.contains("PROJECT INSTRUCTIONS"));
        assert!(screen.contains("LOCAL INSTRUCTIONS"));
        assert!(screen.contains("GLOBAL INSTRUCTIONS"));
        for (path, marker) in [
            ("AGENTS.md", "◇"),
            ("AGENTS.override.md", "○"),
            ("CLAUDE.local.md", "○"),
        ] {
            let row = screen.lines().find(|line| line.contains(path)).unwrap();
            assert!(row.contains(marker), "{row}");
        }
        assert!(!screen.contains("would replace"));
        assert!(!screen.contains("would load after"));
        assert!(screen.contains("mdmanager docs start"));
        let lines = screen.lines().collect::<Vec<_>>();
        let box_bottom = lines.iter().rposition(|line| line.contains('└')).unwrap();
        let guide = lines
            .iter()
            .position(|line| line.contains("mdmanager docs start"))
            .unwrap();
        let context = lines
            .iter()
            .position(|line| line.contains("CONTEXT"))
            .unwrap();
        let menu = lines
            .iter()
            .position(|line| line.contains("↑↓ select"))
            .unwrap();
        assert!(guide < context);
        assert_eq!(menu, box_bottom + 2);

        app.message = Some((true, "Updated from disk".into()));
        let screen = draw(&mut app);
        assert!(screen.contains("Updated from disk"));
    }

    #[test]
    fn home_getting_started_prompt_needs_a_missing_global_manifest() {
        let (_home, _repository, paths, mut app) = global_fixture();
        let configured = draw(&mut app);
        assert!(configured.contains("GLOBAL INSTRUCTIONS"));
        assert!(!configured.contains("mdmanager docs start"));

        fs::write(&paths.config, "not = [valid").unwrap();
        app.reload_from_disk();
        assert!(app.global.is_none() && app.global_error.is_some());
        app.view = View::Home;
        app.message = None;
        let refused = draw(&mut app);
        assert!(refused.contains("Global Instructions unavailable"));
        assert!(!refused.contains("mdmanager docs start"));
    }

    // Records `path` with `contents` in deployment state under target `id`, as an earlier
    // version or a removed target left it.
    fn record_owned_file(paths: &Paths, id: &str, path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        let state = deploy::state_path(paths);
        let mut source = fs::read_to_string(&state).unwrap();
        source.push_str(&format!(
            "\n[targets.{id}]\npath = \"{}\"\nhash = \"{}\"\n",
            path.display(),
            crate::config::sha256_hex(contents.as_bytes())
        ));
        fs::write(&state, source).unwrap();
    }

    // Applies Profile default, then records a Cursor rule as 0.5.x left it: an ownership record
    // for a target the catalog no longer has. Returns the rule's path.
    fn record_cursor_rule(home: &Path, paths: &Paths, app: &App) -> PathBuf {
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        deploy::apply(app.global.as_ref().unwrap(), "default", None, false, true).unwrap();
        let rule = home.join(".cursor/rules/mdmanager.mdc");
        record_owned_file(
            paths,
            "cursor",
            &rule,
            "---\nalwaysApply: true\n---\n\n# Global Cursor\n",
        );
        rule
    }

    fn home_row<'a>(screen: &'a str, path: &str) -> &'a str {
        screen
            .lines()
            .find(|line| line.contains(path))
            .unwrap_or_else(|| panic!("no Home row for {path}:\n{screen}"))
    }

    #[test]
    fn refused_global_manifest_labels_files_by_their_ownership_records() {
        let (home, _repository, paths, mut app) = global_fixture();
        record_cursor_rule(home.path(), &paths, &app);
        fs::write(&paths.config, "not = [valid").unwrap();
        app.reload_from_disk();
        assert!(app.global.is_none() && app.global_error.is_some());

        // The problem names its own fix, so the modal points at the manifest, not doctor.
        let View::Info { kind, text, .. } = &app.view else {
            panic!("expected the refused manifest diagnostic");
        };
        assert!(*kind == DiagnosticKind::Global);
        assert!(text.contains(app.global_error.as_deref().unwrap()));
        assert!(text.contains(&display_path(
            &paths.config,
            &paths,
            &app.inspection.context.directory
        )));
        assert!(!text.contains("mdmanager doctor"));

        assert!(app.back() == SessionAction::Continue);
        let screen = draw(&mut app);
        for path in ["~/.claude/CLAUDE.md", "~/.codex/AGENTS.md", "mdmanager.mdc"] {
            let row = home_row(&screen, path);
            assert!(row.contains("managed by mdmanager · unchanged"), "{row}");
            assert!(!row.contains("not managed"), "{row}");
        }
        // 0.5.x recorded the Grok Build rule as target `cursor`; the row carries the name
        // `mdmanager status` gives the renamed target, never a runtime's, also when Grok's Cursor
        // rules cell is off and the terminal app no longer loads it.
        fs::create_dir_all(home.path().join(".grok")).unwrap();
        fs::write(
            home.path().join(".grok/config.toml"),
            "[compat.cursor]\nrules = false\n",
        )
        .unwrap();
        app.reload_from_disk();
        let rule = home_row(&draw(&mut app), "mdmanager.mdc").to_owned();
        let words: Vec<&str> = rule
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .take(3)
            .collect();
        assert_eq!(
            words,
            ["Grok", "Build", "~/.cursor/rules/mdmanager.mdc"],
            "{rule}"
        );
        let library = home_row(&screen, "Browse Profiles & Sections");
        assert!(
            library.contains("Personal library unavailable"),
            "{library}"
        );
        assert!(!library.contains("0 Profiles"), "{library}");

        fs::write(home.path().join(".codex/AGENTS.md"), "# Edited by hand\n").unwrap();
        app.reload_from_disk();
        let screen = draw(&mut app);
        assert!(home_row(&screen, "~/.codex/AGENTS.md").contains("managed by mdmanager · changed"));

        // Without a Project there is nothing to browse, so Enter explains why.
        app.home_index = app
            .home_items()
            .iter()
            .position(|item| matches!(item, HomeItem::Library))
            .unwrap();
        enter_home(&mut app);
        assert!(matches!(
            &app.view,
            View::Info {
                kind: DiagnosticKind::Global,
                ..
            }
        ));
    }

    #[test]
    fn home_lists_retired_global_files_with_their_release_fix() {
        let (home, repository, paths, mut app) = global_fixture();
        // Grok Build loads the old rule, so its runtime row carries the record.
        record_cursor_rule(home.path(), &paths, &app);
        // No runtime loads this one, so it gets a row of its own.
        let legacy = home.path().join(".config/legacy/AGENTS.md");
        record_owned_file(&paths, "legacy", &legacy, "# Legacy\n");
        app.reload_from_disk();
        assert!(app.global_error.is_none());

        let screen = draw(&mut app);
        assert!(home_row(&screen, "mdmanager.mdc").contains("retired · unchanged"));
        assert!(home_row(&screen, "legacy/AGENTS.md").contains("retired · unchanged"));
        app.home_index = app
            .home_items()
            .iter()
            .position(|item| {
                matches!(item, HomeItem::GlobalOwned(index)
                    if app.inspection.global_owned_files[*index].path == legacy)
            })
            .unwrap();
        enter_home(&mut app);
        let View::File { path, about, .. } = app.view.clone() else {
            panic!("expected the retired file's details");
        };
        assert_eq!(path, legacy);
        let about = external_file_about(
            None,
            &app.inspection,
            &app.local_repository,
            &app.project,
            repository.path(),
            &about,
            &path,
        );
        assert!(
            about.contains(&format!("mdmanager release {}", legacy.display())),
            "{about}"
        );

        // A named pipe at the path is reported as changed; reading it would block the reload.
        fs::remove_file(&legacy).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&legacy)
                .status()
                .unwrap()
                .success()
        );
        app.reload_from_disk();
        app.view = View::Home;
        assert!(home_row(&draw(&mut app), "legacy/AGENTS.md").contains("retired · changed"));

        fs::remove_file(&legacy).unwrap();
        app.reload_from_disk();
        assert!(home_row(&draw(&mut app), "legacy/AGENTS.md").contains("retired · missing"));
    }

    #[test]
    fn home_flags_a_grok_build_rule_the_terminal_app_skips() {
        let (home, _repository, paths, mut app) = global_fixture();
        let manifest = fs::read_to_string(&paths.config).unwrap().replace(
            "[profiles.default]\n",
            "[targets.grok]\npath = \"~/.cursor/rules/mdmanager.mdc\"\ntitle = \"Global Grok Build\"\n\n[profiles.default]\ngrok = [\"common\"]\n",
        );
        fs::write(&paths.config, manifest).unwrap();
        app.reload_from_disk();
        deploy::apply(app.global.as_ref().unwrap(), "default", None, false, true).unwrap();
        app.reload_from_disk();
        assert!(!home_row(&draw(&mut app), "Grok Build").contains("skips"));

        let config = home.path().join(".grok/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "[compat.cursor]\nrules = false\n").unwrap();
        app.reload_from_disk();
        let row = home_row(&draw(&mut app), "Grok Build").to_owned();
        assert!(row.contains("◐ managed by mdmanager · current"), "{row}");
        assert!(row.contains("terminal app skips it"), "{row}");

        // The details name the setting and its fix.
        app.home_index = app
            .home_items()
            .iter()
            .position(|item| matches!(item, HomeItem::GlobalTarget(id) if id == "grok"))
            .unwrap();
        enter_home(&mut app);
        let View::Managed(reference) = app.view.clone() else {
            panic!("expected the Grok Build target's details");
        };
        let problem = managed_workspace(&app.inspection.managed, &reference)
            .unwrap()
            .problem
            .clone()
            .unwrap();
        assert!(problem.contains("[compat.cursor]"), "{problem}");
        assert!(problem.contains("~/.grok/config.toml"), "{problem}");
    }

    #[test]
    fn global_discovery_classifies_an_ordinary_file_without_configuration() {
        let (home, _repository, _paths, mut app) = fixture();
        let path = home.path().join(".claude/CLAUDE.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "# Global\n").unwrap();

        app.reload_from_disk();
        assert!(app.global.is_none());
        let index = app
            .global_sources
            .iter()
            .position(|(runtime, source)| *runtime == ContextRuntime::Claude && source.path == path)
            .unwrap();
        assert!(
            app.home_items()
                .iter()
                .any(|item| matches!(item, HomeItem::GlobalExternal(found) if *found == index))
        );
        assert!(symlink_info(&app.inspection, &path).is_none());
        app.home_index = app
            .home_items()
            .iter()
            .position(|item| matches!(item, HomeItem::GlobalExternal(found) if *found == index))
            .unwrap();
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(&app.view, View::File { path: selected, .. } if selected == &path));
        assert_eq!(&*app.searchable_text().unwrap(), "# Global\n");

        // At 80 columns a long rule path shortens visibly, and every status stays whole.
        let rules = home.path().join(".grok/rules");
        fs::create_dir_all(&rules).unwrap();
        fs::write(rules.join("style.md"), "# Style\n").unwrap();
        fs::write(
            rules.join("backend-engineering-conventions.md"),
            "# Backend\n",
        )
        .unwrap();
        app.reload_from_disk();
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Home));
        let screen = draw_at(&mut app, 80, 24);
        let global_rows = screen
            .lines()
            .skip_while(|row| !row.contains("GLOBAL INSTRUCTIONS"))
            .skip(1)
            .take_while(|row| !row.contains('└'))
            .collect::<Vec<_>>();
        assert_eq!(global_rows.len(), 3, "{screen}");
        for row in &global_rows {
            assert!(
                row.trim_matches('"')
                    .trim_end_matches('│')
                    .trim_end()
                    .ends_with("mdmanager"),
                "{screen}"
            );
        }
        assert!(screen.contains("…"), "{screen}");
    }

    #[test]
    fn home_shows_the_global_summary_and_no_active_profile() {
        let (_home, _repository, _paths, mut app) = global_fixture();
        let screen = draw(&mut app);
        assert!(screen.contains("GLOBAL INSTRUCTIONS · no active Profile"));
        assert!(screen.contains("2 Profiles · 3 Sections"));
        assert!(screen.contains("not applied yet"));
        assert!(!screen.contains("not activated"));
        assert!(!screen.contains("out of sync"));

        app.home_index = app
            .home_items()
            .iter()
            .position(|item| home_item_key(item) == "global:claude")
            .unwrap();
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let View::Info { kind, title, text } = &app.view else {
            panic!("expected unapplied target information");
        };
        assert!(*kind == DiagnosticKind::General);
        assert_eq!(
            title,
            &format!("{} · not applied yet", target_display_name("claude"))
        );
        assert_eq!(text, &no_active_profile_text());
    }

    #[test]
    fn configured_global_symlink_compares_destination_with_the_active_profile() {
        use std::os::unix::fs::symlink;

        let (home, repository, paths, _app) = global_fixture();
        fs::create_dir_all(home.path().join(".claude")).unwrap();
        fs::create_dir_all(home.path().join(".codex")).unwrap();
        let global = GlobalConfig::load(&paths).unwrap();
        deploy::apply(&global, "default", None, false, true).unwrap();
        let claude = home.path().join(".claude/CLAUDE.md");
        fs::remove_file(&claude).unwrap();
        symlink(home.path().join(".codex/AGENTS.md"), &claude).unwrap();
        let app = App::new_at(paths, Some(global), repository.path().to_owned()).unwrap();
        let info = symlink_info(&app.inspection, &claude).unwrap();

        let status = global_symlink_home_status(
            &OverviewInput {
                global: &app.global,
                global_active_profile: &app.global_active_profile,
                global_error: &app.global_error,
                global_sources: &app.global_sources,
                inspection: &app.inspection,
                is_home: matches!(app.view, View::Home),
                local_repository: &app.local_repository,
                message: &app.message,
                paths: &app.paths,
                project: &app.project,
                project_root: &app.project_root,
                scan_spinner: app.context.scan_spinner(),
                scan_status: &app.context.scan_status,
                context_resolving: app.context.resolving,
            },
            "claude",
            &claude,
            &info,
        );
        assert!(status.contains("target managed"));
        assert!(status.contains("differs from Profile"));
    }
}
