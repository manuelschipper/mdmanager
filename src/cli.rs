use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::config::{
    GlobalConfig, Paths, antigravity_rule_size_warning, refused_manifest_guide, target_display_name,
};
use crate::context::grok::grok_hidden_target_warning;
use crate::context::hook_report::{
    HOOK_RUNTIMES, HookProblem, HookReport, RuntimeHooks, hook_report_json, resolve_hook_report,
    runtime_hook_json,
};
use crate::context::{Audit, ContextRuntime, SourceGroup, SourceState, display_path};
use crate::deploy::{self, GlobalTargetStatus, RetiredTarget, RetiredTargetStatus, TargetView};
use crate::git_worktree::Topology;
use crate::local;
use crate::project;
use crate::scaffold;

/// Prints one line of command output through `write_stdout`, so a reader that closes the
/// pipe early (`head`, `awk '{exit}'`) ends the output without a panic. Use it in place of
/// `println!`, which panics on a closed pipe; it returns early on other write errors.
macro_rules! stdout_line {
    () => {
        write_stdout("\n")?
    };
    ($($argument:tt)*) => {
        write_stdout(&format!("{}\n", format_args!($($argument)*)))?
    };
}

const TUI_HELP: &str = "Documentation:\n  Run `mdmanager docs` to list the bundled guides.\n  Run `mdmanager docs start` for the agent-driven workflow or `mdmanager docs migrate` for migration.\n\nTUI:\n  Run `mdmanager` or `mdmanager tui` to browse files, Context, status, and differences.\n  Up/Down           select or scroll one line\n  Shift+Up/Down     scroll the visible document by a page\n  Enter             inspect the selection\n  r                 search and choose a Context runtime\n  t                 search, preview, and save the UI theme\n  Left/Right        choose the previous/next Context runtime\n  /                 search an open document\n  g                 go to a source line\n  d                 toggle a meaningful managed-target difference\n  m                 switch a document between rendered and raw Markdown\n  Esc               go back; from the overview, quit\n  ?                 contextual help\n  q or Ctrl+C       quit\n\nCoding agents edit instruction sources and manifests. The TUI only writes its theme and Markdown rendering preferences; management and deployment operations use the CLI while it auto-reloads.";

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Manage and audit CLAUDE.md and AGENTS.md instructions"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Read bundled documentation.
    Docs {
        /// Exact documentation topic name.
        topic: Option<String>,
    },
    /// Create the Personal Section library and selected Global targets without deploying.
    #[command(
        long_about = "Create the Personal Section library and selected Global targets without deploying.\n\nAvailable Global targets: antigravity, claude, codex, grok, pi. Pass none to create only the Personal Section library. antigravity writes the always-on rule ~/.gemini/config/rules/mdmanager.md, which agy loads in every folder; the Antigravity IDE and App document the same location. grok writes the always-applied Cursor rule ~/.cursor/rules/mdmanager.mdc, the one home rule both Grok Build apps load: the terminal app (grok) in every folder, and the desktop app (formerly Cursor) as an always-applied rule for every workspace inside your home folder."
    )]
    Init {
        /// Global targets to configure: antigravity, claude, codex, grok, pi.
        #[arg(value_name = "GLOBAL_TARGET")]
        targets: Vec<String>,
    },
    /// Open the terminal interface (also the default with no command).
    #[command(after_long_help = TUI_HELP)]
    Tui,
    /// Show the Markdown instruction files a runtime would load.
    Context {
        /// Runtime to inspect: claude, codex, grok (the Grok Build terminal app), grok-desktop (the
        /// Grok Build desktop app), pi, or antigravity.
        #[arg(long, default_value = "claude")]
        runtime: String,
        /// Emit stable machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Show whether each hook runs here, in every runtime whose hooks mdmanager models.
    #[command(
        long_about = "Show whether each hook runs here, in every runtime whose hooks mdmanager models.\n\nPrints one row per hook and one column per runtime (Claude, Codex, Grok, Antigravity), then one sentence per problem with its fix, for a launch in the current directory. Read-only: mdmanager never edits, approves, trusts or disables hooks. Run `mdmanager docs hooks` for the status words."
    )]
    Hooks {
        /// Emit stable machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Manage committed project instruction files.
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Manage machine-local instruction files and disables.
    Local {
        #[command(subcommand)]
        command: LocalCommand,
    },
    /// Validate configuration and report deployment status.
    Status,
    /// Diagnose Global problems and repair invalid generated deployment state.
    Doctor,
    /// Render one profile and target to stdout.
    Render {
        /// Profile ID from mdmanager.toml.
        profile: String,
        /// Target ID from mdmanager.toml.
        target: String,
    },
    /// Show the difference for one global profile and target.
    Diff {
        /// Profile ID from mdmanager.toml.
        profile: String,
        /// Target ID from mdmanager.toml.
        target: String,
    },
    /// Deploy a Profile to its targets.
    Apply {
        /// Profile ID; defaults to the active Profile.
        profile: Option<String>,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Replace and back up targets changed on disk or not managed.
        #[arg(long)]
        force: bool,
    },
    /// Stop recording a retired Global file and leave the file in place.
    #[command(
        long_about = "Stop recording a retired Global file and leave the file in place.\n\nA retired record is a file mdmanager wrote whose target left the catalog or the active Profile, or moved; `mdmanager status` lists its path as unchanged, changed, missing or unreadable. Release it to keep the file as your own, or after deleting the file yourself (the next apply also clears the record of a missing file). mdmanager never deletes the file."
    )]
    Release {
        /// Path of the retired file, as `mdmanager status` lists it.
        path: std::path::PathBuf,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Clone, Debug, Subcommand)]
enum ProjectCommand {
    /// Create a managed root instruction file from authored Markdown.
    Create {
        /// Project target: agents (AGENTS.md, the default) or claude (CLAUDE.md).
        #[arg(default_value = "agents")]
        target: String,
        /// Markdown file used for the initial project Section.
        #[arg(long, value_name = "FILE")]
        from: std::path::PathBuf,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Adopt an existing root AGENTS.md or CLAUDE.md byte-for-byte.
    Adopt {
        /// Project target: agents (AGENTS.md, the default) or claude (CLAUDE.md).
        #[arg(default_value = "agents")]
        target: String,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Render a project target to stdout.
    Render {
        /// Project target: agents or claude.
        target: String,
    },
    /// Show the difference for a project target.
    Diff {
        /// Project target: agents or claude.
        target: String,
    },
    /// Apply one project target, or every declared target.
    Apply {
        /// Project target: agents or claude.
        target: Option<String>,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Verify that committed project targets match their Sections.
    Check,
}

#[derive(Clone, Debug, Subcommand)]
enum LocalCommand {
    /// Report local disable and managed-override state.
    Status,
    /// Disable a project source for Claude or Pi.
    Disable {
        /// Runtime: claude or pi.
        runtime: String,
        /// Source path; defaults to the root runtime instruction file.
        source: Option<std::path::PathBuf>,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Restore an mdmanager-owned local disable.
    Restore {
        /// Runtime: claude or pi.
        runtime: String,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Create managed Local Instructions from a personal Section.
    Create {
        /// Local target: agents or claude.
        target: String,
        /// Personal Section ID from ~/.mdmanager/mdmanager.toml.
        section: String,
    },
    /// Adopt an existing local file matching a personal Section byte-for-byte.
    Adopt {
        /// Local target: agents or claude.
        target: String,
        /// Personal Section ID from ~/.mdmanager/mdmanager.toml.
        section: String,
    },
    /// Render managed Local Instructions to stdout.
    Render {
        /// Local target: agents or claude.
        target: String,
    },
    /// Show the difference for managed Local Instructions.
    Diff {
        /// Local target: agents or claude.
        target: String,
    },
    /// Apply managed Local Instructions.
    Apply {
        /// Local target: agents or claude.
        target: String,
        /// Proceed without an interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

pub fn run() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            let _ = io::stdout().flush();
            eprintln!("mdmanager: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute(cli: Cli) -> Result<ExitCode, String> {
    if let Some(Command::Docs { topic }) = &cli.command {
        return show_docs(topic.as_deref());
    }
    let paths = Paths::discover()?;
    if let Some(Command::Context { runtime, json }) = &cli.command {
        return context_command(&paths, runtime, *json);
    }
    if let Some(Command::Hooks { json }) = &cli.command {
        return hooks_command(&paths, *json);
    }
    if let Some(Command::Project { command }) = &cli.command {
        return project_command(&paths, command.clone());
    }
    if let Some(Command::Local { command }) = &cli.command {
        return local_command(&paths, command.clone());
    }
    if matches!(&cli.command, None | Some(Command::Tui)) {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("the TUI requires an interactive terminal".into());
        }
        let (global, global_error) = if paths.config.exists() {
            match GlobalConfig::load(&paths) {
                Ok(global) => (Some(global), None),
                Err(error) => (None, Some(error)),
            }
        } else {
            (None, None)
        };
        crate::tui::run_main(paths, global, global_error)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(Command::Init { targets }) = &cli.command {
        return init(&paths, targets);
    }
    if matches!(&cli.command, Some(Command::Doctor)) {
        return doctor(&paths);
    }
    let global = GlobalConfig::load(&paths)?;
    match cli.command {
        None => unreachable!("bare mdmanager is handled before loading global configuration"),
        Some(Command::Status) => status(&global),
        Some(Command::Doctor) => unreachable!("doctor is handled before loading the project"),
        Some(Command::Render { profile, target }) => render(&global, &profile, &target),
        Some(Command::Diff { profile, target }) => {
            let view = deploy::inspect_one(&global, &profile, &target)?;
            write_stdout(&view.diff)?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Apply {
            profile,
            yes,
            force,
        }) => apply(&global, profile.as_deref(), yes, force),
        Some(Command::Release { path, yes }) => release(&global, &path, yes),
        Some(Command::Docs { .. }) => {
            unreachable!("docs is handled before discovering configuration")
        }
        Some(Command::Project { .. }) => {
            unreachable!("project commands are handled before global configuration")
        }
        Some(Command::Local { .. }) => {
            unreachable!("local commands are handled before global configuration")
        }
        Some(Command::Tui) => unreachable!("tui is handled before global configuration"),
        Some(Command::Context { .. }) => {
            unreachable!("context is handled before loading global configuration")
        }
        Some(Command::Hooks { .. }) => {
            unreachable!("hooks is handled before loading global configuration")
        }
        Some(Command::Init { .. }) => unreachable!("init is handled before loading the project"),
    }
}

fn context_command(paths: &Paths, runtime: &str, json: bool) -> Result<ExitCode, String> {
    let runtime = ContextRuntime::parse(runtime)?;
    let directory = std::env::current_dir()
        .map_err(|error| format!("cannot determine launch directory: {error}"))?;
    let global = paths
        .config
        .exists()
        .then(|| GlobalConfig::load(paths).ok())
        .flatten();
    // One Topology for the whole scan: instructions, hooks and settings ask Git the same
    // worktree questions, and each Git process costs several milliseconds.
    let audit = Topology::default().scope(|| {
        let mut audit = Audit::resolve(runtime, &directory, paths, global.as_ref());
        if HOOK_RUNTIMES.contains(&runtime) {
            // Every modeled runtime's hooks, so this runtime's are grouped and labeled as the
            // `mdmanager hooks` grid labels them: a hook keeps one name in every view.
            audit.add_report_hooks(&resolve_hook_report(&directory, paths));
        }
        if runtime == ContextRuntime::Antigravity {
            audit.add_antigravity_plugins(paths);
        }
        if runtime == ContextRuntime::Claude {
            let seen = audit
                .sources
                .iter()
                .map(|source| source.path.clone())
                .collect();
            let scan = crate::context::scan_claude_descendants(&directory, paths, seen);
            // Unreadable descendants make subfolder discovery incomplete.
            audit.warnings.extend(
                scan.unreadable
                    .iter()
                    .map(|path| format!("cannot read {}", path.display())),
            );
            audit.add_claude_scan(scan, paths, global.as_ref());
        }
        audit
    });
    if json {
        stdout_line!("{}", context_json(&audit, paths)?);
    } else {
        print_context(&audit, paths)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn print_context(audit: &Audit, paths: &Paths) -> Result<(), String> {
    let relevant = audit
        .sources
        .iter()
        .filter(|source| {
            matches!(
                source.group,
                SourceGroup::PathFiltered | SourceGroup::Nested
            ) && matches!(
                source.state,
                SourceState::Conditional(_) | SourceState::Relevant(_) | SourceState::Nested(_)
            )
        })
        .count();
    stdout_line!(
        "{} · {}\n{} · {relevant} load when relevant",
        audit.runtime.label(),
        audit.directory.display(),
        audit.formatted_summary(),
    );
    for group in [
        SourceGroup::Startup,
        SourceGroup::PathFiltered,
        SourceGroup::Nested,
    ] {
        let sources = audit
            .sources
            .iter()
            .filter(|source| source.group == group)
            .collect::<Vec<_>>();
        if sources.is_empty() {
            continue;
        }
        stdout_line!("\n{}", group.label());
        for source in sources {
            stdout_line!(
                "  {:<14} {:<36} {}",
                source.state.label(),
                source.display,
                source.scope
            );
            if let Some(reason) = source.state.reason(paths, &audit.directory) {
                stdout_line!("                 {reason}");
            }
            for import in &source.imports {
                stdout_line!(
                    "                 imports {}",
                    crate::context::display_path(import, paths, &audit.directory)
                );
            }
        }
    }
    if let Some(hooks) = &audit.hooks {
        print_runtime_hooks(hooks)?;
    }
    print_antigravity_plugins(audit)?;
    Ok(())
}

/// The Context HOOKS block: each hook with its status word, then the problem sentences.
fn print_runtime_hooks(hooks: &RuntimeHooks) -> Result<(), String> {
    if hooks.hooks.is_empty() {
        return Ok(());
    }
    let problems = hooks.problems();
    stdout_line!(
        "\nHOOKS · {} · {}",
        counted(hooks.hooks.len(), "hook", "hooks"),
        problem_count(problems.len())
    );
    for hook in &hooks.hooks {
        stdout_line!(
            "  {:<14} {}",
            hook.status().label(),
            hook.label_with_runtime_names()
        );
    }
    for problem in problems {
        stdout_line!("  ⚠ {}", problem.sentence());
    }
    Ok(())
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn problem_count(count: usize) -> String {
    if count == 0 {
        "all run".into()
    } else {
        counted(count, "problem", "problems")
    }
}

/// Antigravity's plugin inventory: route, state and why, import origin, rules, skills and hooks.
fn print_antigravity_plugins(audit: &Audit) -> Result<(), String> {
    let Some(plugins) = audit
        .antigravity_plugins
        .as_ref()
        .filter(|plugins| !plugins.is_empty())
    else {
        return Ok(());
    };
    let on = plugins
        .iter()
        .filter(|plugin| plugin.excluded.is_none())
        .count();
    stdout_line!("\nPLUGINS · {on} on");
    for plugin in plugins {
        stdout_line!(
            "  {:<14} {:<36} {}",
            plugin.status(),
            plugin.display,
            plugin.name
        );
        for (label, value) in plugin.inventory_rows(audit.hooks.as_ref()) {
            stdout_line!("                 {label:<9}{value}");
        }
    }
    Ok(())
}

fn context_json(audit: &Audit, paths: &Paths) -> Result<String, String> {
    let sources = audit
        .sources
        .iter()
        .map(|source| {
            serde_json::json!({
                "path": source.path,
                "display": source.display,
                "scope": source.scope,
                "group": match source.group {
                    SourceGroup::Startup => "startup",
                    SourceGroup::PathFiltered => "conditional",
                    SourceGroup::Nested => "nested",
                },
                "status": source.state.label(),
                "reason": source.state.reason(paths, &audit.directory),
                "imports": source.imports,
                "managed": source.managed.as_ref().map(|managed| serde_json::json!({
                    "target": managed.target,
                    "profile": managed.profile,
                    "status": managed.status,
                })),
            })
        })
        .collect::<Vec<_>>();
    let mut context = serde_json::json!({
        "runtime": audit.runtime.id(),
        "directory": audit.directory,
        "summary": audit.formatted_summary(),
        "sources": sources,
    });
    // Only the hook report's runtimes are modeled; an empty list for another runtime would
    // claim it has none.
    if let Some(hooks) = &audit.hooks {
        context["hooks"] = hooks.hooks.iter().map(runtime_hook_json).collect();
    }
    if let Some(plugins) = &audit.antigravity_plugins {
        context["plugins"] = plugins
            .iter()
            .map(|plugin| {
                serde_json::json!({
                    "path": plugin.directory,
                    "display": plugin.display,
                    "name": plugin.name,
                    "route": plugin.route,
                    "status": plugin.status(),
                    "reason": plugin.excluded.as_ref().unwrap_or(&plugin.enabled_reason),
                    "import_source": plugin.import_source,
                    "rules": plugin.rules.iter().map(|rule| serde_json::json!({
                        "display": rule.display,
                        "trigger": rule.trigger,
                        "startup": rule.startup,
                    })).collect::<Vec<_>>(),
                    "skills": plugin.skills,
                    "hooks": plugin.declared_hooks(audit.hooks.as_ref()).iter().map(|hook| serde_json::json!({
                        "label": hook.label,
                        "name": hook.name,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
    }
    serde_json::to_string_pretty(&context)
        .map_err(|error| format!("cannot serialize Context: {error}"))
}

fn hooks_command(paths: &Paths, json: bool) -> Result<ExitCode, String> {
    let directory = std::env::current_dir()
        .map_err(|error| format!("cannot determine launch directory: {error}"))?;
    let report = Topology::default().scope(|| resolve_hook_report(&directory, paths));
    if json {
        let json = serde_json::to_string_pretty(&hook_report_json(&report))
            .map_err(|error| format!("cannot serialize hooks: {error}"))?;
        stdout_line!("{json}");
    } else {
        print_hook_report(&report, paths)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// The hook grid: one row per hook, one column per runtime, then the problem sentences. A
/// runtime with no hooks at all says `none` in its column; a hook a runtime lacks shows `—`.
fn print_hook_report(report: &HookReport, paths: &Paths) -> Result<(), String> {
    stdout_line!(
        "HOOKS · {}",
        display_path(&report.directory, paths, Path::new("/\0"))
    );
    let rows = report.rows();
    let mut table = vec![
        std::iter::once(String::new())
            .chain(
                report
                    .runtimes
                    .iter()
                    .map(|runtime| runtime.runtime.label().to_owned()),
            )
            .collect::<Vec<_>>(),
    ];
    for row in &rows {
        table.push(
            std::iter::once(row.label.clone())
                .chain(
                    row.cells
                        .iter()
                        .zip(&report.runtimes)
                        .map(|(cell, runtime)| match cell {
                            Some(hook) => hook.status().label(),
                            None if runtime.hooks.is_empty() => "none".into(),
                            None => "—".into(),
                        }),
                )
                .collect(),
        );
    }
    if rows.is_empty() {
        table.push(
            std::iter::once("(no hooks)".to_owned())
                .chain(report.runtimes.iter().map(|_| "none".to_owned()))
                .collect(),
        );
    }
    let widths = (0..table[0].len())
        .map(|column| {
            table
                .iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    for row in &table {
        let line = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell}{}", " ".repeat(width - cell.chars().count())))
            .collect::<Vec<_>>()
            .join("   ");
        stdout_line!("{}", line.trim_end());
    }
    let problems = report.problems();
    if problems.is_empty() {
        return Ok(());
    }
    stdout_line!("⚠ {}", counted(problems.len(), "problem", "problems"));
    for problem in problems {
        stdout_line!("  {}", problem.sentence());
    }
    Ok(())
}

fn local_command(paths: &Paths, command: LocalCommand) -> Result<ExitCode, String> {
    let directory = std::env::current_dir()
        .map_err(|error| format!("cannot determine launch directory: {error}"))?;
    let repository = local::LocalRepository::discover(&directory, paths)?;
    match command {
        LocalCommand::Status => {
            if let Some(error) = repository.local_manifest_error() {
                return Err(error);
            }
            stdout_line!("Repository: {}", repository.root.display());
            for runtime in [local::DisableRuntime::Claude, local::DisableRuntime::Pi] {
                let label = match runtime {
                    local::DisableRuntime::Claude => "Claude disable",
                    local::DisableRuntime::Pi => "Pi disable",
                };
                let status = repository.disable_status(runtime)?.label();
                stdout_line!("{label:<18} {status}");
            }
            for target in [local::ManagedTarget::Agents, local::ManagedTarget::Claude] {
                if repository.managed_exists(target) {
                    let view = repository.inspect_managed(target)?;
                    stdout_line!(
                        "{:<18} {:<10} {}",
                        target.filename(),
                        view.status.label(),
                        view.path.display()
                    );
                    for id in &view.ordered {
                        stdout_line!(
                            "  Section {id}: {}",
                            repository.managed_section_path_for(target, id)?.display()
                        );
                    }
                } else {
                    stdout_line!("{:<18} none", target.filename());
                }
            }
            for (path, pattern) in repository.unignored_outputs()? {
                stdout_line!(
                    "Warning: {} is not ignored by Git; add {pattern} to {}",
                    path.display(),
                    repository.common_git_dir.join("info/exclude").display()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Disable {
            runtime,
            source,
            yes,
        } => {
            let runtime = local::DisableRuntime::parse(&runtime)?;
            let source = source.unwrap_or_else(|| match runtime {
                local::DisableRuntime::Claude => repository.root.join("CLAUDE.md"),
                local::DisableRuntime::Pi => {
                    let agents = repository.root.join("AGENTS.md");
                    if agents.exists() {
                        agents
                    } else {
                        repository.root.join("CLAUDE.md")
                    }
                }
            });
            let plan = repository.disable_plan(runtime, &source)?;
            stdout_line!("{}", plan.text);
            if !confirm_or_require_yes("Create this local disable?", yes)? {
                stdout_line!("Cancelled.");
                return Ok(ExitCode::FAILURE);
            }
            repository.apply_disable(&plan)?;
            stdout_line!("Disabled {} locally", source.display());
            if runtime == local::DisableRuntime::Claude {
                stdout_line!("{}", local::CLAUDE_DISABLE_GROK_NOTE);
            }
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Restore { runtime, yes } => {
            let runtime = local::DisableRuntime::parse(&runtime)?;
            match repository.disable_status(runtime)? {
                local::DisableStatus::Owned => {}
                local::DisableStatus::None => {
                    return Err(format!("no mdmanager-owned {} disable", runtime.key()));
                }
                local::DisableStatus::Modified => {
                    return Err(format!(
                        "{} local disable changed after mdmanager wrote it; resolve the modified file first",
                        runtime.key()
                    ));
                }
                local::DisableStatus::Missing => {
                    return Err(format!(
                        "{} local disable file is missing; resolve the ownership record first",
                        runtime.key()
                    ));
                }
            }
            stdout_line!(
                "Restore the mdmanager-owned {} local disable. Unowned changes are preserved.",
                runtime.label()
            );
            if !confirm_or_require_yes("Restore this local disable?", yes)? {
                stdout_line!("Cancelled.");
                return Ok(ExitCode::FAILURE);
            }
            repository.restore_disable(runtime)?;
            stdout_line!("Restored local disable");
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Create { target, section } => {
            let target = local::ManagedTarget::parse(&target)?;
            repository.create_managed(target, &section)?;
            stdout_line!(
                "Created machine-local {} composition from personal Section {}\nSource: {}\nRun `mdmanager local apply {}` to deploy it.",
                target.filename(),
                section,
                repository
                    .managed_section_path_for(target, &section)?
                    .display(),
                target.id()
            );
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Adopt { target, section } => {
            let target = local::ManagedTarget::parse(&target)?;
            repository.adopt_managed(target, &section)?;
            stdout_line!(
                "Adopted {} using personal Section {}",
                target.filename(),
                section
            );
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Render { target } => {
            let target = local::ManagedTarget::parse(&target)?;
            write_stdout(&repository.render_managed(target)?)?;
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Diff { target } => {
            let target = local::ManagedTarget::parse(&target)?;
            let view = repository.inspect_managed(target)?;
            write_stdout(&view.diff)?;
            Ok(ExitCode::SUCCESS)
        }
        LocalCommand::Apply { target, yes } => {
            let target = local::ManagedTarget::parse(&target)?;
            let plan = repository.managed_plan(target)?;
            let view = &plan.view;
            stdout_line!(
                "{:<18} {:<10} {}",
                target.filename(),
                view.status.label(),
                view.path.display()
            );
            if matches!(
                view.status,
                local::LocalTargetStatus::External | local::LocalTargetStatus::Modified
            ) {
                let section = view
                    .ordered
                    .first()
                    .ok_or_else(|| "Local Instructions contain no Sections".to_owned())?;
                let section = repository.managed_section_path_for(target, section)?;
                return Err(format!(
                    "{} is {}; refusing to overwrite it. Review it against {} and move intended edits into that Section, or restore the deployed file to the rendered content",
                    view.path.display(),
                    view.status.label(),
                    section.display()
                ));
            }
            if view.status == local::LocalTargetStatus::Current && plan.exclusion_write().is_none()
            {
                stdout_line!("Managed local instructions are current.");
                return Ok(ExitCode::SUCCESS);
            }
            stdout_line!("{}", view.diff);
            if let Some((pattern, path)) = plan.exclusion_write() {
                stdout_line!("Git exclusion\n  {pattern} in {}", path.display());
            }
            stdout_line!(
                "{}",
                match target {
                    local::ManagedTarget::Agents => {
                        "AGENTS.override.md replaces AGENTS.md for Pi and Codex."
                    }
                    local::ManagedTarget::Claude => {
                        "CLAUDE.local.md adds instructions after CLAUDE.md for Claude. Grok loads it too unless a .gitignore rule ignores it: Grok does not honour .git/info/exclude."
                    }
                }
            );
            if target == local::ManagedTarget::Claude {
                warn_displaced_agents_md(&view.path, &view.rendered, paths)?;
            }
            if !confirm_or_require_yes("Apply these managed local instructions?", yes)? {
                stdout_line!("Cancelled.");
                return Ok(ExitCode::FAILURE);
            }
            let previous = repository.apply_managed(&plan)?;
            stdout_line!("Applied {} (was {})", target.filename(), previous.label());
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn warn_displaced_agents_md(
    claude_path: &std::path::Path,
    content: &str,
    paths: &Paths,
) -> Result<(), String> {
    for agents in crate::context::agents_md_displaced_by_claude(claude_path, content, paths) {
        stdout_line!(
            "Warning: Claude will not read {} after this apply. By default Claude reads AGENTS.md only when no unexcluded CLAUDE.md, .claude/CLAUDE.md or CLAUDE.local.md is on the launch path; add an @AGENTS.md import in the Claude file, or set Project instructions to claude-md-and-agents-md in /config to keep both.",
            agents.display()
        );
    }
    Ok(())
}

fn project_command(paths: &Paths, command: ProjectCommand) -> Result<ExitCode, String> {
    let directory = std::env::current_dir()
        .map_err(|error| format!("cannot determine launch directory: {error}"))?;
    match command {
        ProjectCommand::Create { target, from, yes } => {
            let root = crate::git_worktree::worktree_root(&directory)?;
            let content = fs::read_to_string(&from)
                .map_err(|error| format!("cannot read {}: {error}", from.display()))?;
            let plan = project::create_plan(&root, &target, &content)?;
            stdout_line!("Project root: {}", root.display());
            stdout_line!("{}", plan.manifest_diff());
            stdout_line!(
                "Create Section: {} ({} bytes)",
                plan.section_path.display(),
                plan.content.len()
            );
            stdout_line!("The root target is applied separately after creation.");
            if !confirm_or_require_yes("Create this managed project target?", yes)? {
                stdout_line!("Cancelled.");
                return Ok(ExitCode::FAILURE);
            }
            let workspace = plan.apply()?;
            stdout_line!("Created {}", workspace.manifest_path.display());
            stdout_line!("Created {}", plan.section_path.display());
            stdout_line!("Run `mdmanager project apply {target}` to create the root file.");
            Ok(ExitCode::SUCCESS)
        }
        ProjectCommand::Adopt { target, yes } => {
            let root = crate::git_worktree::worktree_root(&directory)?;
            let path = root.join(project::target_filename(&target)?);
            if project::Workspace::discover(&root)?
                .is_some_and(|workspace| workspace.manifest.targets.contains_key(&target))
            {
                return Err(format!("project already manages {target}"));
            }
            stdout_line!("Project root: {}", root.display());
            stdout_line!("Adopt: {}", path.display());
            stdout_line!("The existing target will not be rewritten.");
            if !confirm_or_require_yes("Adopt this file into project management?", yes)? {
                stdout_line!("Cancelled.");
                return Ok(ExitCode::FAILURE);
            }
            let workspace = project::adopt(&root, &target)?;
            stdout_line!("Adopted {}", workspace.target_path(&target)?.display());
            Ok(ExitCode::SUCCESS)
        }
        ProjectCommand::Render { target } => {
            let workspace = load_project(&directory)?;
            write_stdout(&workspace.render(&target)?)?;
            Ok(ExitCode::SUCCESS)
        }
        ProjectCommand::Diff { target } => {
            let workspace = load_project(&directory)?;
            let view = workspace.inspect(&target)?;
            write_stdout(&view.diff)?;
            Ok(ExitCode::SUCCESS)
        }
        ProjectCommand::Apply { target, yes } => {
            let workspace = load_project(&directory)?;
            let targets = target.map_or_else(
                || {
                    workspace
                        .target_names()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                },
                |target| vec![target],
            );
            if targets.is_empty() {
                return Err("project manifest declares no targets".into());
            }
            let views = targets
                .iter()
                .map(|target| workspace.inspect(target))
                .collect::<Result<Vec<_>, _>>()?;
            let mut changed = false;
            for view in &views {
                let target = &view.id;
                stdout_line!(
                    "{:<12} {:<12} {}",
                    target_display_name(target),
                    view.status.label(),
                    view.path.display()
                );
                if view.status != project::ProjectTargetStatus::Current {
                    changed = true;
                    stdout_line!("{}", view.diff);
                    if target == "claude" {
                        warn_displaced_agents_md(&view.path, &view.expected, paths)?;
                    }
                }
            }
            if views.iter().any(|view| view.id == "claude")
                && let Some(problem) = workspace.claude_repeats_agents_problem()
            {
                stdout_line!("Warning: {problem}");
            }
            if !changed {
                stdout_line!("All project targets are current.");
                return Ok(ExitCode::SUCCESS);
            }
            stdout_line!("Git is your recovery; mdmanager will not create project backups.");
            if !confirm_or_require_yes("Apply these project targets?", yes)? {
                stdout_line!("Cancelled.");
                return Ok(ExitCode::FAILURE);
            }
            for view in &views {
                let target = &view.id;
                let previous = workspace.apply(view)?;
                if previous != project::ProjectTargetStatus::Current {
                    stdout_line!(
                        "{}: applied (was {})",
                        target_display_name(target),
                        previous.label()
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        ProjectCommand::Check => {
            let workspace = load_project(&directory)?;
            let views = workspace.inspect_all()?;
            if views.is_empty() {
                stdout_line!("No project targets declared.");
                return Ok(ExitCode::SUCCESS);
            }
            for view in &views {
                stdout_line!(
                    "{:<12} {:<12} {}",
                    target_display_name(&view.id),
                    view.status.label(),
                    view.path.display()
                );
            }
            let problem = workspace.claude_repeats_agents_problem();
            if let Some(problem) = &problem {
                stdout_line!("Problem: {problem}");
            }
            if problem.is_none()
                && views
                    .iter()
                    .all(|view| view.status == project::ProjectTargetStatus::Current)
            {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
    }
}

fn load_project(directory: &std::path::Path) -> Result<project::Workspace, String> {
    project::Workspace::discover(directory)?.ok_or_else(|| {
        "no .mdmanager/project.toml found in the launch directory or its ancestors".to_owned()
    })
}

fn confirm_or_require_yes(prompt: &str, yes: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("non-interactive write requires --yes".into());
    }
    write_stdout(&format!("{prompt} [y/N] "))?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|error| format!("cannot read confirmation: {error}"))?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "YES"))
}

fn show_docs(topic: Option<&str>) -> Result<ExitCode, String> {
    let output = crate::docs::render(topic)?;
    write_stdout(&output)?;
    Ok(ExitCode::SUCCESS)
}

fn init(paths: &Paths, targets: &[String]) -> Result<ExitCode, String> {
    let global = scaffold::create(paths, targets)?;
    stdout_line!("Created {}", paths.config.display());
    stdout_line!("Created {}", scaffold::common_path(paths)?.display());
    let targets = global.target_names().collect::<Vec<_>>();
    if targets.is_empty() {
        stdout_line!("Created the Personal Section library with no Global targets.");
    } else {
        stdout_line!("Configured Global targets: {}.", targets.join(", "));
        stdout_line!("Edit the Common section, then render and apply the default Profile.");
    }
    Ok(ExitCode::SUCCESS)
}

fn render(global: &GlobalConfig, profile: &str, target: &str) -> Result<ExitCode, String> {
    let output = global.render(profile, target)?;
    write_stdout(&output)?;
    Ok(ExitCode::SUCCESS)
}

/// Writes command output to stdout, the one writer every command prints through. A closed
/// pipe is success: the reader (`head`, `awk '{exit}'`) took what it wanted, and the command
/// still finishes its work and exit status.
fn write_stdout(output: &str) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            Err(format!("cannot write output: {error}"))
        }
        _ => Ok(()),
    }
}

fn status(global: &GlobalConfig) -> Result<ExitCode, String> {
    if global.target_names().next().is_none() {
        stdout_line!("Manifest: valid");
        stdout_line!("Global targets: none configured");
        stdout_line!("Personal Section library: ready");
        let retired = deploy::inspect_retired(global, None)?;
        print_retired_targets(&retired, None)?;
        let problems = std::env::current_dir()
            .map(|directory| {
                Topology::default().scope(|| resolve_hook_report(&directory, &global.paths))
            })
            .map(|report| report.problems())
            .unwrap_or_default();
        print_hook_problems(&problems)?;
        if retired.is_empty() {
            return Ok(ExitCode::SUCCESS);
        }
        print_retired_action()?;
        return Ok(ExitCode::FAILURE);
    }
    let profile = match deploy::active_profile(global) {
        Ok(Some(profile)) => profile,
        result => {
            print_records_without_profile(global)?;
            return Err(result
                .err()
                .unwrap_or_else(|| "no active profile; run `mdmanager apply PROFILE`".to_owned()));
        }
    };
    let views = deploy::inspect(global, &profile)?;
    let retired = deploy::inspect_retired(global, Some(&profile))?;
    stdout_line!("Profile: {profile}");
    stdout_line!("Manifest: valid");
    for view in &views {
        stdout_line!(
            "{:<12} {:<10} {}",
            target_display_name(&view.id),
            view.status.label(),
            view.path.display()
        );
    }
    print_retired_targets(&retired, Some(&profile))?;
    for view in &views {
        print_runtime_target_warnings(view, &global.paths)?;
    }
    // Like Context, duplicate warnings and hook problems describe a launch in the current
    // directory; one Topology answers both checks' Git questions.
    let (warnings, problems) = std::env::current_dir()
        .map(|directory| {
            Topology::default().scope(|| {
                (
                    crate::context::status_duplicate_warnings(&directory, &global.paths, global),
                    resolve_hook_report(&directory, &global.paths).problems(),
                )
            })
        })
        .unwrap_or_default();
    for warning in warnings {
        stdout_line!("Warning: {warning}");
    }
    print_hook_problems(&problems)?;
    let current = views
        .iter()
        .all(|view| view.status == GlobalTargetStatus::Current);
    if !current {
        stdout_line!("\nAction: run `mdmanager apply` to review and repair drift.");
    }
    if !retired.is_empty() {
        print_retired_action()?;
    }
    Ok(if current && retired.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Warns about a Global target the runtime that reads it will not load whole: Antigravity cuts an
/// oversized rule, and the Grok Build terminal app skips the Grok Build rule while its
/// `[compat.cursor] rules` cell is off. These are runtime settings and limits mdmanager does not
/// own, so they warn without failing `status`, which fails only for drift and retired records
/// that `apply` and `release` settle.
fn print_runtime_target_warnings(view: &TargetView, paths: &Paths) -> Result<(), String> {
    let warnings = [
        antigravity_rule_size_warning(&view.path, paths, &view.expected),
        grok_hidden_target_warning(&view.id, &view.path, paths),
    ];
    for warning in warnings.into_iter().flatten() {
        stdout_line!("Warning: {warning}");
    }
    Ok(())
}

/// Lists retired ownership records under a heading; prints nothing when there are none.
fn print_retired_targets(retired: &[RetiredTarget], profile: Option<&str>) -> Result<(), String> {
    if retired.is_empty() {
        return Ok(());
    }
    stdout_line!("Retired (mdmanager wrote these files; no target writes them now):");
    for target in retired {
        print_retired_target(target, profile)?;
    }
    Ok(())
}

fn print_retired_target(target: &RetiredTarget, profile: Option<&str>) -> Result<(), String> {
    stdout_line!(
        "{:<12} {:<10} {} ({})",
        target.name,
        target.status.label(),
        target.path.display(),
        target.reason.phrase(profile)
    );
    Ok(())
}

// Without a valid active Profile no target writes anything, so every record is retired. A
// command that stops on the missing Profile lists them first, so they never drop out of view.
fn print_records_without_profile(global: &GlobalConfig) -> Result<(), String> {
    if let Ok(retired) = deploy::inspect_retired(global, None) {
        print_retired_targets(&retired, None)?;
    }
    Ok(())
}

// Apply's plan names the files this apply leaves unmanaged; their records stay until settled.
fn print_apply_retired_targets(
    retired: &[RetiredTarget],
    profile: Option<&str>,
) -> Result<(), String> {
    if retired.is_empty() {
        return Ok(());
    }
    match profile {
        Some(profile) => stdout_line!(
            "Not managed by Profile {profile} (mdmanager keeps each record and leaves the file):"
        ),
        None => {
            stdout_line!(
                "Not managed by any Profile (mdmanager keeps each record and leaves the file):"
            )
        }
    }
    for target in retired {
        print_retired_target(target, profile)?;
    }
    Ok(())
}

fn print_cleared_retired_targets(cleared: &[RetiredTarget]) -> Result<(), String> {
    for target in cleared {
        stdout_line!(
            "{}: cleared the retired record of {} (the file is gone)",
            target.name,
            target.path.display()
        );
    }
    Ok(())
}

// How the user settles a retired record. mdmanager never deletes the file itself.
fn print_retired_action() -> Result<(), String> {
    stdout_line!(
        "\nAction: for each retired file, delete it yourself if no runtime should load it, or keep it as your own; then run `mdmanager release PATH` to remove its record. The next `mdmanager apply` also clears the record of a file that is gone."
    );
    Ok(())
}

/// One `Hook problem:` line per hook problem. Hook problems never change `status`'s exit code.
fn print_hook_problems(problems: &[HookProblem]) -> Result<(), String> {
    for problem in problems {
        stdout_line!("Hook problem: {}", problem.sentence());
    }
    Ok(())
}

fn doctor(paths: &Paths) -> Result<ExitCode, String> {
    if !paths.config.exists() {
        stdout_line!("Global manifest: not configured");
        stdout_line!("Expected: {}", paths.config.display());
        stdout_line!("\nAction: run `mdmanager init GLOBAL_TARGET...` or `mdmanager docs start`.");
        return Ok(ExitCode::FAILURE);
    }
    let global = match GlobalConfig::load(paths) {
        Ok(global) => global,
        Err(error) => {
            stdout_line!("Global manifest: invalid\nProblem: {error}");
            match refused_manifest_guide(&error) {
                Some(guide) => stdout_line!(
                    "\nAction: follow {guide} to repair the manifest, then run `mdmanager doctor` again."
                ),
                None => {
                    stdout_line!("\nAction: run `mdmanager docs start` and repair the manifest.")
                }
            }
            return Ok(ExitCode::FAILURE);
        }
    };
    stdout_line!("Global manifest: valid ({})", paths.config.display());

    // A state file that cannot be read may still hold valid ownership records once its
    // permissions are fixed, so doctor never replaces it.
    if let Some(deploy::StateLoadError::Unreadable(error)) = deploy::state_load_error(&global) {
        stdout_line!("Deployment state: unreadable\nProblem: {error}");
        stdout_line!(
            "\nAction: fix the state file's permissions, then run `mdmanager doctor` again; doctor does not replace state it cannot read."
        );
        return Ok(ExitCode::FAILURE);
    }

    if global.target_names().next().is_none() {
        stdout_line!("Global targets: none configured");
        stdout_line!("Personal Section library: ready");
        // Records of files written before every target left the catalog are all retired.
        if let Err(error) = deploy::recorded_active_profile(&global) {
            stdout_line!("Deployment state: invalid\nProblem: {error}");
            deploy::clear_state(&global)?;
            stdout_line!("Repair: cleared invalid generated ownership state.");
        }
        let retired = match deploy::inspect_retired(&global, None) {
            Ok(retired) => retired,
            Err(error) => {
                stdout_line!("Problem: {error}");
                stdout_line!(
                    "\nAction: resolve the reported recorded path, then run `mdmanager doctor` again."
                );
                return Ok(ExitCode::FAILURE);
            }
        };
        if retired.is_empty() {
            stdout_line!("No problems found.");
            return Ok(ExitCode::SUCCESS);
        }
        print_retired_targets(&retired, None)?;
        print_retired_action()?;
        return Ok(ExitCode::FAILURE);
    }

    let profile = match deploy::recorded_active_profile(&global) {
        Ok(Some(profile)) if global.manifest.profiles.contains_key(&profile) => profile,
        Ok(Some(profile)) => {
            stdout_line!("Deployment state: invalid");
            stdout_line!("Problem: active Profile `{profile}` no longer exists in the manifest.");
            print_records_without_profile(&global)?;
            print_profile_repair(&global)?;
            return Ok(ExitCode::FAILURE);
        }
        Ok(None) => {
            stdout_line!("Deployment state: no active Profile");
            print_records_without_profile(&global)?;
            print_profile_repair(&global)?;
            return Ok(ExitCode::FAILURE);
        }
        Err(error) => {
            stdout_line!("Deployment state: invalid\nProblem: {error}");
            let mut matching = deploy::matching_profiles_on_disk(&global)?;
            if matching.len() == 1 {
                let profile = matching.remove(0);
                deploy::repair_state(&global, &profile)?;
                stdout_line!("Repair: rebuilt generated state for detected Profile {profile}.");
                profile
            } else {
                deploy::clear_state(&global)?;
                stdout_line!(
                    "Matching Profiles: {}",
                    if matching.is_empty() {
                        "none".to_owned()
                    } else {
                        matching.join(", ")
                    }
                );
                stdout_line!("Repair: cleared invalid generated ownership state.");
                stdout_line!(
                    "\nAction: choose the intended Profile, then run `mdmanager apply PROFILE` to review and activate it."
                );
                return Ok(ExitCode::FAILURE);
            }
        }
    };

    stdout_line!("Active Profile: {profile}");
    let views = match deploy::inspect(&global, &profile) {
        Ok(views) => views,
        Err(error) => {
            stdout_line!("Deployment state: invalid\nProblem: {error}");
            stdout_line!(
                "\nAction: resolve the reported target path, then run `mdmanager doctor` again."
            );
            return Ok(ExitCode::FAILURE);
        }
    };
    let retired = match deploy::inspect_retired(&global, Some(&profile)) {
        Ok(retired) => retired,
        Err(error) => {
            stdout_line!("Deployment state: invalid\nProblem: {error}");
            stdout_line!(
                "\nAction: resolve the reported recorded path, then run `mdmanager doctor` again."
            );
            return Ok(ExitCode::FAILURE);
        }
    };
    for view in &views {
        stdout_line!(
            "{:<12} {:<10} {}",
            target_display_name(&view.id),
            view.status.label(),
            view.path.display()
        );
    }
    print_retired_targets(&retired, Some(&profile))?;
    let current = views
        .iter()
        .all(|view| view.status == GlobalTargetStatus::Current);
    if current && retired.is_empty() {
        stdout_line!("No problems found.");
        return Ok(ExitCode::SUCCESS);
    }
    if !current {
        stdout_line!("\nAction: run `mdmanager apply` to review and repair deployment drift.");
    }
    if !retired.is_empty() {
        print_retired_action()?;
    }
    Ok(ExitCode::FAILURE)
}

fn print_profile_repair(global: &GlobalConfig) -> Result<(), String> {
    stdout_line!(
        "Available Profiles: {}",
        global.profile_names().collect::<Vec<_>>().join(", ")
    );
    let matching = global
        .profile_names()
        .filter(|profile| {
            deploy::inspect(global, profile).is_ok_and(|views| {
                views
                    .iter()
                    .all(|view| view.status == GlobalTargetStatus::Current)
            })
        })
        .collect::<Vec<_>>();
    if matching.len() == 1 {
        stdout_line!("Detected Profile: {} (all target files match)", matching[0]);
        stdout_line!(
            "\nAction: run `mdmanager apply {}` to repair deployment state without changing target files.",
            matching[0]
        );
    } else {
        stdout_line!(
            "\nAction: choose the intended Profile, then run `mdmanager apply PROFILE` to review and activate it."
        );
    }
    Ok(())
}

fn apply(
    global: &GlobalConfig,
    requested_profile: Option<&str>,
    yes: bool,
    force: bool,
) -> Result<ExitCode, String> {
    if requested_profile.is_none() && global.target_names().next().is_none() {
        return apply_without_targets(global);
    }
    let active_profile = if requested_profile.is_some() {
        deploy::recorded_active_profile(global)?
    } else {
        match deploy::active_profile(global) {
            Ok(Some(profile)) => Some(profile),
            result => {
                print_records_without_profile(global)?;
                return Err(result.err().unwrap_or_else(|| {
                    "no active profile; pass one to `mdmanager apply PROFILE`".to_owned()
                }));
            }
        }
    };
    let profile = match requested_profile {
        Some(profile) => profile.to_owned(),
        None => active_profile
            .clone()
            .expect("a plain apply resolved the active Profile above"),
    };
    let views = deploy::inspect(global, &profile)?;
    let retired = deploy::inspect_retired(global, Some(&profile))?;
    let has_changes = views
        .iter()
        .any(|view| view.status != GlobalTargetStatus::Current);
    let clears_records = retired
        .iter()
        .any(|target| target.status == RetiredTargetStatus::Missing);
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();

    stdout_line!("Profile: {profile}");
    for view in &views {
        stdout_line!(
            "{:<12} {:<10} {}",
            target_display_name(&view.id),
            view.status.label(),
            view.path.display()
        );
        if view.status != GlobalTargetStatus::Current {
            stdout_line!("{}", view.diff);
        }
        print_runtime_target_warnings(view, &global.paths)?;
    }

    print_apply_retired_targets(&retired, Some(&profile))?;

    if has_changes && !yes && !interactive {
        return Err("non-interactive apply requires --yes".into());
    }

    if !has_changes && !clears_records && active_profile.as_deref() == Some(&profile) {
        stdout_line!("All targets are current.");
        if !retired.is_empty() {
            print_retired_action()?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    let mut confirmed_interactively = false;
    if has_changes && !yes {
        write_stdout("Apply these changes? [y/N] ")?;
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|error| format!("cannot read confirmation: {error}"))?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            stdout_line!("Cancelled.");
            return Ok(ExitCode::FAILURE);
        }
        confirmed_interactively = true;
    }

    let outcome = if confirmed_interactively {
        deploy::apply_reviewed(global, &profile, &views, true)?
    } else {
        deploy::apply(global, &profile, None, force, true)?
    };
    let mut applied = 0;
    for report in outcome.targets {
        let name = target_display_name(&report.id);
        if let Some(retired) = &report.carried_from {
            stdout_line!(
                "{name}: took over the ownership record of retired target {retired} for the same path"
            );
        }
        if report.previous == GlobalTargetStatus::Current {
            continue;
        }
        applied += 1;
        stdout_line!("{name}: applied (was {})", report.previous.label());
        if let Some(backup) = report.backup {
            stdout_line!("  backup: {}", backup.display());
        }
    }
    // A target this apply created had no file when the review above checked it.
    for view in views
        .iter()
        .filter(|view| view.status == GlobalTargetStatus::Missing)
    {
        if let Some(warning) = grok_hidden_target_warning(&view.id, &view.path, &global.paths) {
            stdout_line!("Warning: {warning}");
        }
    }
    print_cleared_retired_targets(&outcome.cleared)?;
    if applied == 0 {
        stdout_line!("All targets are current.");
    }
    if retired
        .iter()
        .any(|target| target.status != RetiredTargetStatus::Missing)
    {
        print_retired_action()?;
    }
    Ok(ExitCode::SUCCESS)
}

// With no catalog targets there is no Profile to apply; apply still settles state: it lists
// the retired records and clears those whose files are gone.
fn apply_without_targets(global: &GlobalConfig) -> Result<ExitCode, String> {
    let retired = deploy::inspect_retired(global, None)?;
    stdout_line!("Global targets: none configured");
    print_apply_retired_targets(&retired, None)?;
    let cleared = deploy::settle_without_targets(global)?;
    print_cleared_retired_targets(&cleared)?;
    if retired
        .iter()
        .any(|target| target.status != RetiredTargetStatus::Missing)
    {
        print_retired_action()?;
    }
    Ok(ExitCode::SUCCESS)
}

fn release(global: &GlobalConfig, path: &std::path::Path, yes: bool) -> Result<ExitCode, String> {
    let path = std::path::absolute(path)
        .map_err(|error| format!("cannot resolve {}: {error}", path.display()))?;
    let profile = deploy::retirement_profile(global)?;
    let Some(retired) = deploy::inspect_retired(global, profile.as_deref())?
        .into_iter()
        .find(|retired| retired.path == path)
    else {
        return Err(format!(
            "no retired record for {}; `mdmanager status` lists retired records",
            path.display()
        ));
    };
    print_retired_target(&retired, profile.as_deref())?;
    stdout_line!(
        "mdmanager will stop recording that it wrote this file and leave the file in place."
    );
    if !confirm_or_require_yes("Release it?", yes)? {
        stdout_line!("Cancelled.");
        return Ok(ExitCode::FAILURE);
    }
    deploy::release_retired(global, &retired)?;
    stdout_line!("{}: released {}", retired.name, retired.path.display());
    Ok(ExitCode::SUCCESS)
}
