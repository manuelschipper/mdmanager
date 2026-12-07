//! Antigravity's startup text for the duplicate-instruction check (`duplicate_instructions.rs`):
//! every file `resolve_antigravity` lists as loading at startup, with its `@[label](path)`
//! includes expanded one level and the result cut at 24,000 bytes, as agy 1.5.25 sends it. Each
//! include is kept as a part of its file, named after the line that includes it and the included
//! file's owner, such as Claude's user instructions. `model_decision` rules contribute the
//! description the prompt lists, not their body.
//!
//! Plugin rules name their plugin and, for a plugin in `~/.gemini/config/plugins/`, where its text
//! came from: the `source` that `agy plugin import` recorded in
//! `~/.gemini/config/import_manifest.json` for that folder, or the `migrate-agent-settings` copy a
//! rule such as `rules/claude.md` usually is. Only such a plugin gets `agy plugin disable` as a
//! fix: the command takes the folder name and finds no other plugin.
//!
//! Antigravity loads each listed row separately: the resolver already merged the paths agy reads
//! once (two paths to one file within a dedupe set), so the rest load once per row, including hard
//! links and a `user_global` file that a rule links to.
//!
//! Unsupported: glob, manual and invalid-trigger rules and plugin root Markdown, which never load
//! at startup; and the origin of a plugin rule that only the plugin's `rules.json` lists.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::antigravity::{
    AntigravityTrigger, antigravity_clean_path, antigravity_home, antigravity_inline_bytes,
    antigravity_plugin_manifest, antigravity_rule_trigger, is_antigravity_instruction_file,
};
use super::duplicate_instructions::{
    FileIdentity, IncludedText, LoadedInstructions, rule_without_frontmatter,
};
use super::grok::grok_home;
use super::{
    Audit, ContextSource, SourceState, claude_config_dir, claude_filename_matches, codex_home,
    display_path, pi_agent_dir,
};
use crate::config::{GlobalConfig, Paths};

/// Each startup file of an Antigravity audit with the text it sends after include expansion and
/// the 24,000-byte cut, then each `model_decision` rule's description. A missing include target
/// stays literal, as in agy, and is kept as an empty part so that it is watched.
pub(super) fn antigravity_loaded_instructions(
    audit: &Audit,
    paths: &Paths,
    global: Option<&GlobalConfig>,
) -> Vec<LoadedInstructions> {
    let imports = antigravity_plugin_imports(paths);
    let mut loaded = Vec::new();
    let mut descriptions = Vec::new();
    for source in &audit.sources {
        let content = &*source.content;
        if matches!(source.state, SourceState::Relevant(_))
            && let Ok((AntigravityTrigger::ModelDecision(description), _)) =
                antigravity_rule_trigger(content)
        {
            descriptions.push(LoadedInstructions {
                path: source.path.clone(),
                display: format!("{} (model_decision description)", source.display),
                identity: FileIdentity::Separate(0),
                text: description,
                fix: Some(format!("change the description of {}", source.display)),
                parts: Vec::new(),
            });
            continue;
        }
        if !matches!(
            source.state,
            SourceState::Startup | SourceState::Truncated { .. }
        ) {
            continue;
        }
        // AGENTS.md and GEMINI.md send their frontmatter; a rule sends the text after it.
        let body = if is_antigravity_instruction_file(&source.path) {
            content
        } else {
            antigravity_rule_trigger(content).map_or(content, |(_, body)| body)
        };
        let offset = content.len() - body.len();
        let mut text = String::new();
        let mut parts = Vec::new();
        let mut copied = 0;
        for include in antigravity_includes(body, &source.path, paths) {
            let line = content[..offset + include.start].matches('\n').count() + 1;
            let owners = antigravity_include_owners(&include.target, paths, global);
            let shown = display_path(&include.target, paths, &audit.directory);
            let display = if owners.is_empty() {
                shown
            } else {
                format!("{shown} ({})", owners.join(", "))
            };
            text.push_str(&body[copied..include.start]);
            let start = text.len();
            match &include.text {
                // agy drops the included file's final line break in place of the directive.
                Some(included) => text.push_str(included.trim_end_matches(['\n', '\r'])),
                None => text.push_str(&body[include.start..include.end]),
            }
            copied = include.end;
            parts.push(IncludedText {
                range: if include.text.is_some() {
                    start..text.len()
                } else {
                    text.len()..text.len()
                },
                path: include.target,
                display,
                line,
                fix: format!(
                    "drop the include {} at {}:{line}",
                    include.directive, source.display
                ),
            });
        }
        text.push_str(&body[copied..]);
        // agy cuts the expanded text, so an include can push later text out.
        text.truncate(antigravity_inline_bytes(&text));
        for part in &mut parts {
            part.range = part.range.start.min(text.len())..part.range.end.min(text.len());
        }

        let (display, fix) = antigravity_plugin_label(source, &imports, paths);
        loaded.push(LoadedInstructions {
            path: source.path.clone(),
            display,
            identity: FileIdentity::Separate(loaded.len()),
            text,
            fix,
            parts,
        });
    }
    for mut description in descriptions {
        description.identity = FileIdentity::Separate(loaded.len());
        loaded.push(description);
    }
    loaded
}

/// A plugin rule's display, naming its plugin and where its text came from, and the
/// `agy plugin disable` fix when that command reaches the plugin. Other rules keep their display.
fn antigravity_plugin_label(
    source: &ContextSource,
    imports: &HashMap<String, String>,
    paths: &Paths,
) -> (String, Option<String>) {
    let Some(name) = source.scope.strip_prefix("plugin ") else {
        return (source.display.clone(), None);
    };
    // The folder holding `rules/<file>`; a rule only the plugin's rules.json lists is not placed.
    let folder = source
        .path
        .parent()
        .filter(|rules| rules.file_name().is_some_and(|name| name == "rules"))
        .and_then(Path::parent)
        .filter(|folder| antigravity_plugin_manifest(folder).is_some());
    // agy plugin import and migrate-agent-settings write to ~/.gemini/config/plugins/<folder>,
    // and agy plugin disable <folder> finds only plugins there.
    let home_folder = folder
        .filter(|folder| folder.parent() == Some(&antigravity_home(paths).join("config/plugins")))
        .and_then(|folder| folder.file_name()?.to_str());
    let origin = home_folder.and_then(|folder| {
        if let Some(source) = imports.get(folder) {
            return Some(format!("imported from {source} by agy plugin import"));
        }
        let migrated = match source.path.file_name()?.to_str()? {
            "claude.md" => "~/.claude/CLAUDE.md",
            "codex.md" => "~/.codex/AGENTS.md",
            "gemini.md" => "~/.gemini/GEMINI.md",
            _ => return None,
        };
        Some(format!(
            "likely migrated from {migrated} by migrate-agent-settings"
        ))
    });
    let display = match origin {
        Some(origin) => format!("{} (plugin {name}, {origin})", source.display),
        None => format!("{} (plugin {name})", source.display),
    };
    (
        display,
        home_folder.map(|folder| format!("run agy plugin disable {folder}")),
    )
}

/// One `@[label](path)` include in a file's sent text.
struct AntigravityInclude {
    /// Byte range of the directive in the text.
    start: usize,
    end: usize,
    directive: String,
    target: PathBuf,
    /// The target's text without its frontmatter, or `None` when agy cannot read it and leaves
    /// the directive as written.
    text: Option<String>,
}

/// The `@[label](path)` includes in `text`, which agy replaces with the target's text: `path` is
/// absolute, starts with `~/` for the home folder, or is relative to the including file's folder.
/// The inlined text is not searched again, so includes go one level deep. A bare `@path` is not an
/// include; agy only rewrites it to an absolute path.
fn antigravity_includes(text: &str, includer: &Path, paths: &Paths) -> Vec<AntigravityInclude> {
    let folder = includer.parent().unwrap_or(Path::new("."));
    let mut includes = Vec::new();
    let mut searched = 0;
    while let Some(found) = text[searched..].find("@[") {
        let start = searched + found;
        searched = start + 2;
        let rest = &text[searched..];
        let Some(label_end) = rest.find([']', '\n']) else {
            break;
        };
        let Some(target) = rest[label_end..].strip_prefix("](") else {
            continue;
        };
        let Some(target_end) = target.find([')', '\n']) else {
            break;
        };
        if target.as_bytes()[target_end] != b')' || target_end == 0 {
            continue;
        }
        let raw = &target[..target_end];
        let end = searched + label_end + 2 + target_end + 1;
        let target = match raw.strip_prefix("~/") {
            Some(home) => paths.home.join(home),
            None => folder.join(raw),
        };
        let target = antigravity_clean_path(&target);
        let inlined = fs::read_to_string(&target)
            .ok()
            .map(|inlined| rule_without_frontmatter(&inlined).to_owned());
        includes.push(AntigravityInclude {
            start,
            end,
            directive: text[start..end].to_owned(),
            target,
            text: inlined,
        });
        searched = end;
    }
    includes
}

/// Who else owns an included file: another runtime that loads it from its home folder, or a
/// project `CLAUDE.md`, and the Global target that writes it.
fn antigravity_include_owners(
    target: &Path,
    paths: &Paths,
    global: Option<&GlobalConfig>,
) -> Vec<String> {
    let same = |path: &Path| {
        path == target
            || fs::canonicalize(path)
                .is_ok_and(|path| fs::canonicalize(target).is_ok_and(|target| path == target))
    };
    let runtime_files = [
        (
            claude_config_dir(paths).join("CLAUDE.md"),
            "Claude's user instructions",
        ),
        (
            codex_home(paths).join("AGENTS.md"),
            "Codex's global instructions",
        ),
        (
            grok_home(paths).join("AGENTS.md"),
            "Grok's global instructions",
        ),
        (
            pi_agent_dir(paths).join("AGENTS.md"),
            "Pi's global instructions",
        ),
    ];
    let mut owners = runtime_files
        .iter()
        .find(|(path, _)| same(path))
        .map(|(_, owner)| (*owner).to_owned())
        .into_iter()
        .collect::<Vec<_>>();
    if owners.is_empty()
        && (claude_filename_matches(target, "CLAUDE.md")
            || claude_filename_matches(target, "CLAUDE.local.md"))
    {
        owners.push("Claude's project instructions".to_owned());
    }
    if let Some(global) = global {
        owners.extend(
            global
                .target_names()
                .filter(|id| global.target_path(id).is_ok_and(|path| same(&path)))
                .map(|id| format!("Global target {id}")),
        );
    }
    owners
}

/// Plugin folders `agy plugin import` created under `~/.gemini/config/plugins/`, by the name it
/// recorded in `~/.gemini/config/import_manifest.json`, with the runtime each came from, such as
/// `claude-code` or `gemini-cli`.
fn antigravity_plugin_imports(paths: &Paths) -> HashMap<String, String> {
    let manifest = antigravity_home(paths).join("config/import_manifest.json");
    let Some(value) = fs::read_to_string(manifest)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return HashMap::new();
    };
    value
        .get("imports")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|import| {
            Some((
                import.get("name")?.as_str()?.to_owned(),
                import.get("source")?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ContextRuntime;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn always_on(body: &str) -> String {
        format!("---\ntrigger: always_on\n---\n{body}")
    }

    /// A trusted Git repository `ws` and its fixture home.
    fn fixture(temp: &TempDir) -> (Paths, PathBuf) {
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let workspace = root.join("ws");
        fs::create_dir_all(&workspace).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success()
        );
        write(
            &home.join(".gemini/antigravity-cli/settings.json"),
            &serde_json::json!({ "trustedWorkspaces": [workspace] }).to_string(),
        );
        (Paths::for_home(&home), workspace)
    }

    fn duplicates(workspace: &Path, paths: &Paths) -> Vec<String> {
        let audit = Audit::resolve(ContextRuntime::Antigravity, workspace, paths, None);
        let mut warnings = audit
            .warnings
            .into_iter()
            .filter(|warning| warning.starts_with("Duplicate instructions:"))
            .collect::<Vec<_>>();
        warnings.sort();
        warnings
    }

    /// agy 1.5.25 sent each repeated text below twice and the symlinked rule and the
    /// `model_decision` body once (offline capture of the same tree).
    #[test]
    fn antigravity_warns_about_text_agy_sends_twice_but_not_files_it_merges() {
        let temp = TempDir::new().unwrap();
        let (paths, workspace) = fixture(&temp);
        let gemini = paths.home.join(".gemini");
        let line =
            |marker: &str| format!("{marker}: one instruction long enough to count twice.\n");

        // GEMINI.md and AGENTS.md with the same content.
        write(&workspace.join("AGENTS.md"), &line("SAME-WS"));
        write(&workspace.join("GEMINI.md"), &line("SAME-WS"));
        // A rule whose model_decision body repeats it sends only its description.
        write(
            &workspace.join(".agents/rules/decide.md"),
            &format!(
                "---\ntrigger: model_decision\ndescription: format\n---\n{}",
                line("SAME-WS")
            ),
        );
        // An include of Claude's user file repeating the Antigravity Global rule.
        write(&paths.home.join(".claude/CLAUDE.md"), &line("CLAUDE-HOME"));
        write(
            &gemini.join("config/rules/mdmanager.md"),
            &always_on(&line("CLAUDE-HOME")),
        );
        let include = "@[claude](~/.claude/CLAUDE.md)";
        write(
            &workspace.join(".agents/AGENTS.md"),
            &format!("{include}\n"),
        );
        // A migrate-agent-settings plugin rule repeating ~/.gemini/GEMINI.md.
        write(&gemini.join("GEMINI.md"), &line("HOME-GEMINI"));
        let plugin = gemini.join("config/plugins/migrated");
        write(&plugin.join("plugin.json"), r#"{"name": "migrated"}"#);
        write(
            &plugin.join("rules/gemini.md"),
            &always_on(&line("HOME-GEMINI")),
        );
        // A symlinked rule loads once; hard-linked home files load twice.
        write(
            &workspace.join(".agents/rules/real.md"),
            &always_on(&line("LINKED")),
        );
        symlink("real.md", workspace.join(".agents/rules/link.md")).unwrap();
        write(&gemini.join("config/GEMINI.md"), &line("HARD"));
        fs::hard_link(
            gemini.join("config/GEMINI.md"),
            gemini.join("config/AGENTS.md"),
        )
        .unwrap();

        let warnings = duplicates(&workspace, &paths);
        assert_eq!(warnings.len(), 4, "{warnings:#?}");
        let warning = |needle: &str| {
            warnings
                .iter()
                .find(|warning| warning.contains(needle))
                .unwrap_or_else(|| panic!("no warning names {needle}: {warnings:#?}"))
        };
        let pair = warning("./GEMINI.md");
        assert!(pair.contains("./AGENTS.md") && !pair.contains("decide.md"));
        let included = warning("~/.claude/CLAUDE.md");
        assert!(included.contains("~/.gemini/config/rules/mdmanager.md"));
        assert!(included.contains("./.agents/AGENTS.md:1"));
        assert!(included.contains(include));
        let migrated = warning("plugin migrated");
        assert!(migrated.contains("~/.gemini/GEMINI.md"));
        assert!(migrated.contains("agy plugin disable migrated"));
        assert!(warning("~/.gemini/config/AGENTS.md").contains("~/.gemini/config/GEMINI.md"));
        assert!(warnings.iter().all(|warning| !warning.contains("link.md")));

        // Different compositions sharing a Personal Section through the include: the warning
        // names the Section and the Global target that writes the included file.
        write(
            &paths.config,
            "[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n\n[targets.claude]\npath = \"~/.claude/CLAUDE.md\"\ntitle = \"Global Claude\"\n\n[targets.antigravity]\npath = \"~/.gemini/config/rules/mdmanager.md\"\ntitle = \"Global Antigravity\"\n\n[profiles.default]\nclaude = [\"common\"]\nantigravity = [\"common\"]\n",
        );
        let section = "### Common\n\nEvery agent keeps this shared rule in each profile.\n";
        write(
            &paths.config.parent().unwrap().join("sections/common.md"),
            section,
        );
        let global = GlobalConfig::load(&paths).unwrap();
        write(
            &paths.home.join(".claude/CLAUDE.md"),
            &format!("# Claude\n\n{section}"),
        );
        // agy cuts this oversized target, which still loads the Section.
        let filler = "filler line that pushes the target past its size limit\n".repeat(500);
        write(
            &gemini.join("config/rules/mdmanager.md"),
            &always_on(&format!("# Antigravity\n\n{section}\n{filler}")),
        );
        let audit = Audit::resolve(
            ContextRuntime::Antigravity,
            &workspace,
            &paths,
            Some(&global),
        );
        let shared = audit
            .warnings
            .iter()
            .find(|warning| warning.contains("Sections common"))
            .unwrap_or_else(|| panic!("{:#?}", audit.warnings));
        assert!(shared.contains("Global target claude") && shared.contains(include));
        let status = crate::context::status_duplicate_warnings(&workspace, &paths, &global);
        assert!(status.contains(shared), "{status:#?}");
    }

    /// agy 1.5.25 sent each repeated marker below exactly twice and the cut, shadowed and nested
    /// text once (offline capture of the same tree).
    #[test]
    fn antigravity_compares_expanded_text_and_names_includes_plugins_and_descriptions() {
        let temp = TempDir::new().unwrap();
        let (paths, workspace) = fixture(&temp);
        let gemini = paths.home.join(".gemini");
        let config = gemini.join("config");
        let rules = workspace.join(".agents/rules");
        let line =
            |marker: &str| format!("{marker}: one instruction long enough to count twice.\n");

        // A file whose text and include together equal another file, each part too short to count.
        write(
            &workspace.join("AGENTS.md"),
            "START: keep files tidy.\n@[details](docs/details.md)\n",
        );
        write(
            &workspace.join("docs/details.md"),
            "END: always check tests.\n",
        );
        write(
            &workspace.join("GEMINI.md"),
            "START: keep files tidy.\nEND: always check tests.\n",
        );
        // An include past the 24,000-byte cut sends nothing that repeats ~/.gemini/GEMINI.md.
        let filler = "filler line that pushes the include past the cut\n".repeat(600);
        write(
            &workspace.join("docs/big.md"),
            &format!("{filler}\n{}", line("LATE")),
        );
        write(&gemini.join("GEMINI.md"), &line("LATE"));
        write(
            &rules.join("big.md"),
            &always_on("@[big](../../docs/big.md)\n"),
        );
        // The same file included twice; its nested include stays literal.
        write(
            &workspace.join("docs/twice.md"),
            &format!("{}\n@[nested](nested.md)\n", line("TWICE")),
        );
        write(&workspace.join("docs/nested.md"), &line("NESTED"));
        write(&rules.join("nested.md"), &always_on(&line("NESTED")));
        write(
            &rules.join("twice.md"),
            &always_on("# Twice\n\n@[a](../../docs/twice.md)\n\n@[b](../../docs/twice.md)\n"),
        );
        // An imported home plugin p, shadowed by a workspace fork of that name whose rule repeats
        // ~/.gemini/AGENTS.md: the fork has no import origin and no disable command.
        write(&gemini.join("AGENTS.md"), &line("SHADOW"));
        let home_p = config.join("plugins/p");
        write(&home_p.join("plugin.json"), r#"{"name": "p"}"#);
        write(&home_p.join("rules/r.md"), &always_on(&line("HOME-P")));
        let fork = workspace.join(".agents/plugins/workspace-fork");
        write(&fork.join("plugin.json"), r#"{"name": "p"}"#);
        write(&fork.join("rules/r.md"), &always_on(&line("SHADOW")));
        // An imported plugin whose rule repeats a project rule only through an include.
        let cplug = config.join("plugins/cplug");
        write(&cplug.join("plugin.json"), r#"{"name": "cplug"}"#);
        write(
            &cplug.join("rules/team.md"),
            &always_on("@[team](~/team.md)\n"),
        );
        write(&cplug.join("AGENTS.md"), &line("TEAM"));
        write(&paths.home.join("team.md"), &line("TEAM"));
        write(&rules.join("team.md"), &always_on(&line("TEAM")));
        write(
            &config.join("import_manifest.json"),
            r#"{"imports": [{"name": "p", "source": "claude-code"}, {"name": "cplug", "source": "claude-code"}]}"#,
        );
        // Two model_decision rules list the same description; their bodies never load.
        for name in ["one", "two"] {
            write(
                &rules.join(format!("decide-{name}.md")),
                &format!(
                    "---\ntrigger: model_decision\ndescription: DESCRIPTION apply when diagnosing failures\n---\n{name}\n"
                ),
            );
        }

        let warnings = duplicates(&workspace, &paths);
        assert_eq!(warnings.len(), 5, "{warnings:#?}");
        let warning = |needle: &str| {
            warnings
                .iter()
                .find(|warning| warning.contains(needle))
                .unwrap_or_else(|| panic!("no warning names {needle}: {warnings:#?}"))
        };
        let composed = warning("./GEMINI.md");
        assert!(
            composed.contains("./AGENTS.md") && composed.contains("@[details](docs/details.md)")
        );
        let twice = warning("./.agents/rules/twice.md:6");
        assert!(twice.contains("./.agents/rules/twice.md:8"));
        let fork = warning("workspace-fork");
        assert!(fork.contains("~/.gemini/AGENTS.md"));
        assert!(!fork.contains("claude-code") && !fork.contains("agy plugin disable"));
        let imported = warning("plugin cplug");
        assert!(imported.contains("claude-code") && imported.contains("@[team](~/team.md)"));
        assert!(imported.contains("agy plugin disable cplug"));
        let described = warning("decide-one.md");
        assert!(described.contains("decide-two.md"));
        assert!(warnings.iter().all(|warning| !warning.contains("big.md")));
    }
}
