//! Antigravity's startup text for the duplicate-instruction check (`duplicate_instructions.rs`):
//! every file `resolve_antigravity` lists as loading at startup, with its `@[label](path)`
//! includes expanded one level the way agy 1.5.25 does, and each include compared as its own copy
//! named after its includer and its owner, such as Claude's user instructions. Plugin rules name
//! their plugin and where its text came from: the `source` that `agy plugin import` recorded in
//! `~/.gemini/config/import_manifest.json`, or the `migrate-agent-settings` copy a rule such as
//! `rules/claude.md` usually is.
//!
//! Antigravity loads each listed row and each include separately: the resolver already merged the
//! paths agy reads once (two paths to one file within a dedupe set), so the rest load once per
//! row, including hard links and a `user_global` file that a rule links to.
//!
//! Unsupported: `model_decision` descriptions, which reach the prompt but are not compared, and
//! glob, manual and invalid-trigger rules and plugin root Markdown, which never load at startup.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::antigravity::{
    antigravity_clean_path, antigravity_home, antigravity_rule_trigger,
    is_antigravity_instruction_file,
};
use super::duplicate_instructions::{FileIdentity, LoadedInstructions, rule_without_frontmatter};
use super::grok::grok_home;
use super::{
    Audit, SourceState, claude_config_dir, claude_filename_matches, codex_home, display_path,
    pi_agent_dir,
};
use crate::config::{GlobalConfig, Paths};

/// Each startup file of an Antigravity audit with the text it sends, followed by the files its
/// includes inline. A file's own text leaves out the include directives agy replaces; a missing
/// include target stays literal, as in agy, and compares as empty but is still watched.
pub(super) fn antigravity_loaded_instructions(
    audit: &Audit,
    paths: &Paths,
    global: Option<&GlobalConfig>,
) -> Vec<LoadedInstructions> {
    let imports = antigravity_plugin_imports(paths);
    let mut loaded = Vec::new();
    for source in &audit.sources {
        let sent = match source.state {
            SourceState::Startup => source.content.len(),
            SourceState::Truncated { included, .. } => included,
            _ => continue,
        };
        let content = &*source.content;
        // AGENTS.md and GEMINI.md send their frontmatter; a rule sends the text after it.
        let text = if is_antigravity_instruction_file(&source.path) {
            content
        } else {
            antigravity_rule_trigger(content).map_or(content, |(_, body)| body)
        };
        let offset = content.len() - text.len();
        let mut end = sent.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let text = &text[..end];

        let plugin = source.scope.strip_prefix("plugin ");
        let display = match plugin {
            Some(name) => match antigravity_plugin_origin(name, &source.path, &imports) {
                Some(origin) => format!("{} (plugin {name}, {origin})", source.display),
                None => format!("{} (plugin {name})", source.display),
            },
            None => source.display.clone(),
        };
        let includes = antigravity_includes(text, &source.path, paths);
        let mut own = String::new();
        let mut copied = 0;
        for include in includes.iter().filter(|include| include.text.is_some()) {
            own.push_str(&text[copied..include.start]);
            copied = include.end;
        }
        own.push_str(&text[copied..]);
        loaded.push(LoadedInstructions {
            path: source.path.clone(),
            display,
            identity: FileIdentity::Separate(loaded.len()),
            text: own,
            fix: plugin.map(|name| format!("run agy plugin disable {name}")),
        });

        for include in includes {
            let line = content[..offset + include.start].matches('\n').count() + 1;
            let at = format!("{}:{line}", source.display);
            let owners = antigravity_include_owners(&include.target, paths, global);
            let display = display_path(&include.target, paths, &audit.directory);
            loaded.push(LoadedInstructions {
                display: if owners.is_empty() {
                    format!("{display} (included at {at})")
                } else {
                    format!("{display} ({}, included at {at})", owners.join(", "))
                },
                identity: FileIdentity::Separate(loaded.len()),
                text: include.text.unwrap_or_default(),
                fix: Some(format!("drop the include {} at {at}", include.directive)),
                path: include.target,
            });
        }
    }
    loaded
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

/// Plugin names `agy plugin import` recorded in `~/.gemini/config/import_manifest.json`, with the
/// runtime each came from, such as `claude-code` or `gemini-cli`.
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

/// Where a plugin rule's text came from: the runtime `agy plugin import` copied the plugin from,
/// or the home file that Antigravity's `migrate-agent-settings` skill copies to a rule of this
/// name, edited and possibly partial.
fn antigravity_plugin_origin(
    plugin: &str,
    rule: &Path,
    imports: &HashMap<String, String>,
) -> Option<String> {
    if let Some(source) = imports.get(plugin) {
        return Some(format!("imported from {source} by agy plugin import"));
    }
    let migrated = match rule.file_name()?.to_str()? {
        "claude.md" => "~/.claude/CLAUDE.md",
        "codex.md" => "~/.codex/AGENTS.md",
        "gemini.md" => "~/.gemini/GEMINI.md",
        _ => return None,
    };
    Some(format!(
        "likely migrated from {migrated} by migrate-agent-settings"
    ))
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
            "[[sections]]\nid = \"common\"\nname = \"Common\"\npath = \"sections/common.md\"\n\n[targets.claude]\npath = \"~/.claude/CLAUDE.md\"\ntitle = \"Global Claude\"\n\n[profiles.default]\nclaude = [\"common\"]\n",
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
        write(
            &gemini.join("config/rules/mdmanager.md"),
            &always_on(&format!("# Antigravity\n\n{section}")),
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
    }

    /// agy 1.5.25 inlined `docs/shared.md` twice without its frontmatter, the discovered rule
    /// twice, left the nested and missing includes literal, and sent the imported plugin's
    /// `rules/AGENTS.md` but not its root `AGENTS.md` (offline capture of the same tree).
    #[test]
    fn antigravity_expands_includes_one_level_and_names_imported_plugins() {
        let temp = TempDir::new().unwrap();
        let (paths, workspace) = fixture(&temp);
        let config = paths.home.join(".gemini/config");
        let line =
            |marker: &str| format!("{marker}: one instruction long enough to count twice.\n");

        write(
            &config.join("rules/inc.md"),
            &always_on(&line("INC-GLOBAL")),
        );
        write(
            &workspace.join("docs/shared.md"),
            &format!(
                "---\ntitle: shared\n---\n{}\n@[nested](nested.md)\n",
                line("SHARED")
            ),
        );
        // Text only the nested include holds, also in a loaded rule: never inlined, no warning.
        write(&workspace.join("docs/nested.md"), &line("NESTED"));
        write(
            &workspace.join(".agents/rules/nested.md"),
            &always_on(&line("NESTED")),
        );
        // A bare @path is not an include either.
        write(&workspace.join("docs/bare.md"), &line("SAME-RULE"));
        write(
            &workspace.join(".agents/rules/bare.md"),
            &always_on(&line("SAME-RULE")),
        );
        write(
            &workspace.join("AGENTS.md"),
            "# Project\n\n@[g](~/.gemini/config/rules/inc.md)\n@[shared](docs/shared.md)\n@[again](docs/shared.md)\n@[missing](docs/none.md)\n@docs/bare.md\n",
        );
        let plugin = config.join("plugins/cplug");
        write(&plugin.join("plugin.json"), r#"{"name": "cplug"}"#);
        write(&plugin.join("rules/AGENTS.md"), &line("CPLUG"));
        write(&plugin.join("AGENTS.md"), &line("SHARED"));
        write(
            &config.join("import_manifest.json"),
            r#"{"imports": [{"name": "cplug", "source": "claude-code"}]}"#,
        );
        write(
            &workspace.join(".agents/rules/p.md"),
            &always_on(&line("CPLUG")),
        );

        let warnings = duplicates(&workspace, &paths);
        assert_eq!(warnings.len(), 3, "{warnings:#?}");
        let warning = |needle: &str| {
            warnings
                .iter()
                .find(|warning| warning.contains(needle))
                .unwrap_or_else(|| panic!("no warning names {needle}: {warnings:#?}"))
        };
        let discovered = warning("./AGENTS.md:3");
        assert!(discovered.contains("~/.gemini/config/rules/inc.md"));
        // Both copies come from includes, so dropping either is the fix.
        let twice = warning("./AGENTS.md:4");
        assert!(twice.contains("./AGENTS.md:5") && !twice.contains("remove the extra file"));
        let imported = warning("plugin cplug");
        assert!(imported.contains("claude-code") && imported.contains("./.agents/rules/p.md"));
        assert!(imported.contains("agy plugin disable cplug"));
    }
}
