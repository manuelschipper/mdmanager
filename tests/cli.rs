use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/pty.rs"]
mod pty;

// Capture all fixture files, including manifests, ownership, backups and Git exclusions.
fn files(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            (
                entry.path().strip_prefix(root).unwrap().to_path_buf(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn assert_pipe_refuses(home: &Path, repository: &Path, arguments: &[&str]) {
    let before = (files(home), files(repository));
    let output = mdmanager_in(home, repository, arguments);
    assert!(!output.status.success(), "{arguments:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires --yes"),
        "{arguments:?}: {output:?}"
    );
    assert_eq!((files(home), files(repository)), before, "{arguments:?}");
}

fn setup() -> TempDir {
    let temp = TempDir::new().unwrap();
    let config = temp.path().join(".mdmanager");
    fs::create_dir_all(config.join("sections")).unwrap();
    fs::write(
        config.join("mdmanager.toml"),
        include_str!("fixtures/home/.mdmanager/mdmanager.toml"),
    )
    .unwrap();
    for (name, content) in [
        (
            "common.md",
            include_str!("fixtures/home/.mdmanager/sections/common.md"),
        ),
        (
            "claude.md",
            include_str!("fixtures/home/.mdmanager/sections/claude.md"),
        ),
        (
            "web.md",
            include_str!("fixtures/home/.mdmanager/sections/web.md"),
        ),
    ] {
        fs::write(config.join("sections").join(name), content).unwrap();
    }
    temp
}

/// The `mdmanager hooks --json` row labeled `label`. Rows are found by label because this
/// machine's `/etc/codex` may add managed Codex hooks.
fn grid_row<'a>(grid: &'a serde_json::Value, label: &str) -> &'a serde_json::Value {
    grid["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["label"] == label)
        .unwrap_or_else(|| panic!("no {label} row: {grid}"))
}

fn mdmanager(home: &Path, arguments: &[&str]) -> Output {
    mdmanager_command(home, arguments).output().unwrap()
}

/// `mdmanager ARGUMENTS` with only `home`'s configuration: runtime directory overrides from
/// the test environment are removed.
fn mdmanager_command(home: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mdmanager"));
    command
        .args(arguments)
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("GROK_CLAUDE_AGENTS_ENABLED")
        .env_remove("GROK_CURSOR_RULES_ENABLED")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("PI_CODING_AGENT_DIR");
    command
}

#[cfg(unix)]
fn runtime_path() -> TempDir {
    let bin = TempDir::new().unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    std::os::unix::fs::symlink(git, bin.path().join("git")).unwrap();
    bin
}

fn mdmanager_in(home: &Path, directory: &Path, arguments: &[&str]) -> Output {
    #[cfg(unix)]
    let bin = runtime_path();
    let mut command = Command::new(env!("CARGO_BIN_EXE_mdmanager"));
    #[cfg(unix)]
    command.env("PATH", bin.path());
    command
        .args(arguments)
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("GROK_CLAUDE_AGENTS_ENABLED")
        .env_remove("GROK_CURSOR_RULES_ENABLED")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("PI_CODING_AGENT_DIR")
        .current_dir(directory)
        .output()
        .unwrap()
}

fn mdmanager_data_dir(home: &Path) -> std::path::PathBuf {
    home.join(".mdmanager")
}

fn add_personal_section(home: &Path, id: &str, name: &str, content: &str) {
    let root = mdmanager_data_dir(home);
    let path = format!("sections/{id}.md");
    let mut manifest = fs::read_to_string(root.join("mdmanager.toml")).unwrap();
    manifest.push_str(&format!(
        "\n[[sections]]\nid = \"{id}\"\nname = \"{name}\"\npath = \"{path}\"\n"
    ));
    fs::write(root.join("mdmanager.toml"), manifest).unwrap();
    fs::write(root.join(path), content).unwrap();
}

#[test]
fn bare_mdmanager_and_tui_are_the_same_command() {
    let home = TempDir::new().unwrap();
    let bare = mdmanager(home.path(), &[]);
    let explicit = mdmanager(home.path(), &["tui"]);
    assert!(!bare.status.success());
    assert_eq!(bare.status, explicit.status);
    assert_eq!(bare.stderr, explicit.stderr);
    assert!(
        String::from_utf8(bare.stderr)
            .unwrap()
            .contains("interactive terminal")
    );

    for command in ["tui1", "tui2"] {
        let removed = mdmanager(home.path(), &[command]);
        assert!(!removed.status.success());
        assert!(
            String::from_utf8(removed.stderr)
                .unwrap()
                .contains("unrecognized subcommand")
        );
    }
}

#[test]
fn init_without_targets_creates_only_the_personal_library() {
    let home = TempDir::new().unwrap();
    let output = mdmanager(home.path(), &["init"]);
    assert!(output.status.success());
    let config = home.path().join(".mdmanager/mdmanager.toml");
    let common = home.path().join(".mdmanager/sections/common.md");
    assert!(config.exists());
    assert!(common.exists());
    let manifest = fs::read_to_string(&config).unwrap();
    assert!(!manifest.contains("[targets."));
    assert!(!manifest.contains("[profiles."));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("no Global targets")
    );
    assert!(!home.path().join(".claude/CLAUDE.md").exists());
    assert!(!home.path().join(".codex/AGENTS.md").exists());
    assert!(!home.path().join(".pi/agent/AGENTS.md").exists());

    let status = mdmanager(home.path(), &["status"]);
    assert!(status.status.success());
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(status.contains("Global targets: none configured"));
    assert!(status.contains("Personal Section library: ready"));

    let doctor = mdmanager(home.path(), &["doctor"]);
    assert!(doctor.status.success());
    let doctor = String::from_utf8(doctor.stdout).unwrap();
    assert!(doctor.contains("Global targets: none configured"));

    let data = mdmanager_data_dir(home.path());
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&data)
            .status()
            .unwrap()
            .success()
    );
    for (path, exit) in [
        ("projects/local.toml", 0),
        ("state/default.json", 0),
        ("backups/claude.bak", 0),
        ("mdmanager.toml", 1),
        ("sections/common.md", 1),
    ] {
        let status = Command::new("git")
            .args([
                "-c",
                "core.excludesFile=/dev/null",
                "check-ignore",
                "-q",
                "--",
                path,
            ])
            .current_dir(&data)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(exit), "{path}");
    }

    let repeated = mdmanager(home.path(), &["init"]);
    assert!(!repeated.status.success());
    assert!(
        String::from_utf8(repeated.stderr)
            .unwrap()
            .contains("refusing to overwrite")
    );
}

#[test]
fn init_creates_exactly_the_selected_global_targets() {
    let home = TempDir::new().unwrap();
    let output = mdmanager(home.path(), &["init", "claude", "codex"]);
    assert!(output.status.success());
    let manifest = fs::read_to_string(home.path().join(".mdmanager/mdmanager.toml")).unwrap();

    assert!(manifest.contains("[targets.claude]"));
    assert!(manifest.contains("[targets.codex]"));
    assert!(!manifest.contains("[targets.pi]"));
    assert!(manifest.contains("[profiles.default]"));
    assert!(manifest.contains("claude = [\"common\"]"));
    assert!(manifest.contains("codex = [\"common\"]"));
    assert!(!home.path().join(".claude/CLAUDE.md").exists());
    assert!(!home.path().join(".codex/AGENTS.md").exists());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("claude, codex")
    );
}

#[test]
fn init_targets_follow_runtime_directory_overrides() {
    let home = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let init = |targets: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_mdmanager"))
            .arg("init")
            .args(targets)
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", home.path().join(".config/claude"))
            .env("CODEX_HOME", outside.path())
            .env_remove("PI_CODING_AGENT_DIR")
            .output()
            .unwrap()
    };

    // An override outside HOME cannot be a Global target, so nothing is written.
    let rejected = init(&["claude", "codex"]);
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8(rejected.stderr)
            .unwrap()
            .contains("CODEX_HOME")
    );
    assert!(!home.path().join(".mdmanager").exists());

    assert!(init(&["claude", "pi"]).status.success());
    let manifest = fs::read_to_string(home.path().join(".mdmanager/mdmanager.toml")).unwrap();
    assert!(manifest.contains("path = \"~/.config/claude/CLAUDE.md\""));
    assert!(manifest.contains("path = \"~/.pi/agent/AGENTS.md\""));
}

#[test]
fn antigravity_global_rule_deploys_with_a_trigger_and_warns_past_the_size_limit() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    assert!(mdmanager(&home, &["init", "antigravity"]).status.success());
    let common = home.join(".mdmanager/sections/common.md");
    fs::write(&common, "### Common\n\nShared rule.\n").unwrap();
    assert!(
        mdmanager(&home, &["apply", "default", "--yes"])
            .status
            .success()
    );
    // Antigravity drops a rule whose frontmatter sets no trigger.
    let rule = home.join(".gemini/config/rules/mdmanager.md");
    assert_eq!(
        fs::read_to_string(&rule).unwrap(),
        "---\ntrigger: always_on\n---\n\n# Global Antigravity\n\n### Common\n\nShared rule.\n"
    );

    // agy truncates a rule file past 24,000 bytes, so apply and status warn about the target.
    let names_rule = |stdout: &[u8]| {
        String::from_utf8_lossy(stdout)
            .lines()
            .any(|line| line.starts_with("Warning:") && line.contains(rule.to_str().unwrap()))
    };
    assert!(!names_rule(&mdmanager(&home, &["status"]).stdout));
    fs::write(&common, format!("### Common\n\n{}\n", "x".repeat(24_000))).unwrap();
    let apply = mdmanager(&home, &["apply", "default", "--yes"]);
    assert!(apply.status.success());
    assert!(names_rule(&apply.stdout));
    let status = mdmanager(&home, &["status"]);
    assert!(status.status.success());
    assert!(names_rule(&status.stdout));
}

#[test]
fn grok_build_rule_hidden_by_the_cursor_rules_cell_warns_with_the_fix() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    assert!(mdmanager(&home, &["init", "grok"]).status.success());
    fs::write(
        home.join(".mdmanager/sections/common.md"),
        "### Common\n\nShared rule.\n",
    )
    .unwrap();
    let config = home.join(".grok/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[compat.cursor]\nrules = false\n").unwrap();

    // The first apply writes the rule the cell hides, so it warns once the file exists.
    let first = mdmanager(&home, &["apply", "default", "--yes"]);
    assert!(first.status.success());
    assert!(
        String::from_utf8(first.stdout)
            .unwrap()
            .lines()
            .any(|line| line.starts_with("Warning:")
                && line.contains("~/.cursor/rules/mdmanager.mdc")),
    );
    fs::remove_file(&config).unwrap();

    // The hidden-target warning each command prints for the Grok Build rule, if any. Status and
    // apply keep succeeding: the cell is Grok's setting, not drift mdmanager repairs.
    let hidden = |cell_env: Option<&str>| {
        let run = |arguments: &[&str]| {
            let mut command = mdmanager_command(&home, arguments);
            command.current_dir(&home);
            if let Some(value) = cell_env {
                command.env("GROK_CURSOR_RULES_ENABLED", value);
            }
            let output = command.output().unwrap();
            assert!(output.status.success(), "{arguments:?}: {output:?}");
            output
        };
        let warning = |text: &str| {
            text.split("Warning: ")
                .find(|warning| {
                    warning.contains("~/.cursor/rules/mdmanager.mdc")
                        && warning.contains("terminal app")
                })
                .map(|warning| warning.lines().next().unwrap().to_owned())
        };
        let status = warning(&String::from_utf8(run(&["status"]).stdout).unwrap());
        let apply = warning(&String::from_utf8(run(&["apply", "--yes"]).stdout).unwrap());
        let context: serde_json::Value =
            serde_json::from_slice(&run(&["context", "--runtime", "grok", "--json"]).stdout)
                .unwrap();
        let in_context = warning(context["summary"].as_str().unwrap());
        assert_eq!(status, apply);
        assert_eq!(status.is_some(), in_context.is_some(), "{context:#}");
        status
    };

    // The cell is on by default.
    assert_eq!(hidden(None), None);

    // Off in config.toml: the fix turns the key back on there.
    fs::write(&config, "[compat.cursor]\nrules = false\n").unwrap();
    let warning = hidden(None).expect("config.toml turns the cell off");
    assert!(warning.contains("rules = true under [compat.cursor] in ~/.grok/config.toml"));
    assert!(!warning.contains("GROK_CURSOR_RULES_ENABLED"), "{warning}");

    // The variable beats the file both ways; unsetting it alone would leave the file's false.
    assert_eq!(hidden(Some("1")), None);
    let warning = hidden(Some("0")).expect("the variable turns the cell off");
    assert!(warning.contains("unset GROK_CURSOR_RULES_ENABLED and set rules = true"));

    // A config Grok cannot read turns every cell off, whatever it says; the fix is access,
    // not its syntax.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(&config, "[compat.cursor]\nrules = true\n").unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o000)).unwrap();
        let warning = hidden(None).expect("an unreadable config turns the cell off");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(warning.contains("cannot be read"), "{warning}");
        assert!(!warning.contains("valid TOML"), "{warning}");
        assert_eq!(hidden(None), None);
    }

    // Off only through the variable: the fix is to unset it.
    fs::remove_file(&config).unwrap();
    let warning = hidden(Some("0")).expect("the variable turns the cell off");
    assert!(
        warning.contains("unset GROK_CURSOR_RULES_ENABLED"),
        "{warning}"
    );
    assert!(!warning.contains("config.toml"), "{warning}");
}

#[test]
fn grok_global_targets_deploy_and_name_the_claude_compat_fix() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    assert!(
        mdmanager(&home, &["init", "claude", "grok"])
            .status
            .success()
    );
    fs::write(
        home.join(".mdmanager/sections/common.md"),
        "### Common\n\nShared rule.\n",
    )
    .unwrap();
    assert!(
        mdmanager(&home, &["apply", "default", "--yes"])
            .status
            .success()
    );
    // `init grok` writes the Grok Build rule, the one home rule both Grok Build apps load.
    let mdc = home.join(".cursor/rules/mdmanager.mdc");
    assert_eq!(
        fs::read_to_string(&mdc).unwrap(),
        "---\nalwaysApply: true\n---\n\n# Global Grok Build\n\n### Common\n\nShared rule.\n"
    );
    assert!(!home.join(".grok/rules").exists());

    // A `~/.grok/rules` target, which only the terminal app loads, renders plain Markdown.
    fs::remove_file(&mdc).unwrap();
    let manifest = home.join(".mdmanager/mdmanager.toml");
    let source = fs::read_to_string(&manifest)
        .unwrap()
        .replace(
            "~/.cursor/rules/mdmanager.mdc",
            "~/.grok/rules/mdmanager.md",
        )
        .replace("Global Grok Build", "Global Grok");
    fs::write(&manifest, source).unwrap();
    assert!(
        mdmanager(&home, &["apply", "default", "--yes"])
            .status
            .success()
    );
    let rule = home.join(".grok/rules/mdmanager.md");
    assert_eq!(
        fs::read_to_string(&rule).unwrap(),
        "# Global Grok\n\n### Common\n\nShared rule.\n"
    );

    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    let output = mdmanager_in(
        &home,
        &repository,
        &["context", "--runtime", "grok", "--json"],
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let source = json["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["path"] == rule.to_str().unwrap())
        .unwrap();
    assert_eq!(source["status"], "at startup");
    assert_eq!(source["managed"]["target"], "grok");

    // Context and status name the compat fix exactly while Grok loads both the Grok rule and the
    // Claude Global file, whichever Profile is active.
    let compat_fix_named = |grok_home: Option<&Path>| {
        let run = |directory: &Path, arguments: &[&str]| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_mdmanager"));
            command
                .args(arguments)
                .env("HOME", &home)
                .env_remove("CODEX_HOME")
                .env_remove("GROK_HOME")
                .env_remove("GROK_CLAUDE_AGENTS_ENABLED")
                .env_remove("GROK_CURSOR_RULES_ENABLED")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("PI_CODING_AGENT_DIR")
                .current_dir(directory);
            if let Some(grok_home) = grok_home {
                command.env("GROK_HOME", grok_home);
            }
            command.output().unwrap()
        };
        let context = run(&repository, &["context", "--runtime", "grok", "--json"]);
        assert!(context.status.success());
        let json: serde_json::Value = serde_json::from_slice(&context.stdout).unwrap();
        let in_context = json["summary"]
            .as_str()
            .unwrap()
            .contains("GROK_CLAUDE_AGENTS_ENABLED=0");
        let in_status = String::from_utf8(run(&repository, &["status"]).stdout)
            .unwrap()
            .lines()
            .any(|line| {
                line.starts_with("Warning:") && line.contains("[compat.claude] agents = false")
            });
        assert_eq!(in_context, in_status, "{json:#}");
        in_context
    };
    assert!(compat_fix_named(None));

    // A Cursor rule no target names still loads in Grok after the Claude cell is off, so the
    // warning names it and its own fix too.
    let leftover = home.join(".cursor/rules/copy.mdc");
    fs::create_dir_all(leftover.parent().unwrap()).unwrap();
    fs::write(
        &leftover,
        "---\nalwaysApply: true\n---\n\n# Copy\n\n### Common\n\nShared rule.\n",
    )
    .unwrap();
    let context = mdmanager_in(&home, &repository, &["context", "--runtime", "grok"]);
    let names_leftover = String::from_utf8(context.stdout)
        .unwrap()
        .lines()
        .any(|line| {
            line.contains("GROK_CLAUDE_AGENTS_ENABLED=0")
                && line.contains("~/.cursor/rules/copy.mdc")
                && line.contains("GROK_CURSOR_RULES_ENABLED=0")
        });
    assert!(names_leftover);
    // A Cursor rule that also holds its own instructions keeps them: the warning asks to remove
    // only the repeated Sections, and neither deleting it nor the Cursor cell is offered.
    fs::write(
        &leftover,
        "---\nalwaysApply: true\n---\n\n### Common\n\nShared rule.\n\nOnly Cursor says this.\n",
    )
    .unwrap();
    let context = mdmanager_in(&home, &repository, &["context", "--runtime", "grok"]);
    let compat_line = String::from_utf8(context.stdout)
        .unwrap()
        .lines()
        .find(|line| line.contains("GROK_CLAUDE_AGENTS_ENABLED=0"))
        .map(str::to_owned)
        .unwrap();
    assert!(
        compat_line.contains("remove Sections common from ~/.cursor/rules/copy.mdc")
            && !compat_line.contains("delete")
            && !compat_line.contains("GROK_CURSOR_RULES_ENABLED"),
        "{compat_line}"
    );
    fs::remove_file(&leftover).unwrap();

    let mut source = fs::read_to_string(&manifest).unwrap();
    source.push_str("\n[profiles.claude-only]\nclaude = [\"common\"]\n");
    fs::write(&manifest, source).unwrap();
    assert!(
        mdmanager(&home, &["apply", "claude-only", "--yes"])
            .status
            .success()
    );
    assert!(compat_fix_named(None));

    let elsewhere = home.join("other-grok");
    fs::create_dir_all(&elsewhere).unwrap();
    assert!(!compat_fix_named(Some(&elsewhere)));

    let aside = home.join("mdmanager.md.aside");
    fs::rename(&rule, &aside).unwrap();
    assert!(!compat_fix_named(None));
    fs::rename(&aside, &rule).unwrap();

    fs::write(
        home.join(".grok/config.toml"),
        "[compat.claude]\nagents = false\n",
    )
    .unwrap();
    assert!(!compat_fix_named(None));
    fs::remove_file(home.join(".grok/config.toml")).unwrap();

    // The Grok Build rule is the managed target, never a copy: once the target moves back to it,
    // the old `~/.grok/rules/mdmanager.md` is the copy to delete, and the Cursor rules cell, which
    // would drop the target too, is offered nowhere.
    let source = fs::read_to_string(&manifest)
        .unwrap()
        .replace(
            "~/.grok/rules/mdmanager.md",
            "~/.cursor/rules/mdmanager.mdc",
        )
        .replace("\"Global Grok\"", "\"Global Grok Build\"");
    fs::write(&manifest, source).unwrap();
    assert!(
        mdmanager(&home, &["apply", "default", "--yes"])
            .status
            .success()
    );
    let context = mdmanager_in(&home, &repository, &["context", "--runtime", "grok"]);
    let context = String::from_utf8(context.stdout).unwrap();
    let compat_line = context
        .lines()
        .find(|line| line.contains("GROK_CLAUDE_AGENTS_ENABLED=0"))
        .unwrap();
    assert!(
        compat_line.contains("(~/.cursor/rules/mdmanager.mdc)")
            && compat_line.contains("delete ~/.grok/rules/mdmanager.md"),
        "{compat_line}"
    );
    let status = String::from_utf8(mdmanager_in(&home, &repository, &["status"]).stdout).unwrap();
    assert!(status.lines().any(|line| {
        line.starts_with("Warning: Duplicate instructions:")
            && line.contains("~/.grok/rules/mdmanager.md")
            && line.contains("~/.cursor/rules/mdmanager.mdc")
    }));
    assert!(
        !context.contains("GROK_CURSOR_RULES_ENABLED")
            && !status.contains("GROK_CURSOR_RULES_ENABLED")
    );
}

#[test]
fn grok_context_lists_project_files_before_home_files_hooks_last_and_refuses_cursor_runtimes() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repository)
            .status()
            .unwrap()
            .success()
    );
    fs::write(repository.join("AGENTS.md"), "# Project\n").unwrap();
    fs::create_dir_all(home.join(".grok/rules")).unwrap();
    fs::write(home.join(".grok/rules/team.md"), "# Team\n").unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude/settings.json"),
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"swarmr ping"}]}]}}"#,
    )
    .unwrap();
    fs::write(
        home.join(".grok/trusted_folders.toml"),
        format!(
            "[folders.{:?}]\ntrusted = true\n",
            repository.display().to_string()
        ),
    )
    .unwrap();

    let output = mdmanager_in(
        &home,
        &repository,
        &["context", "--runtime", "grok", "--json"],
    );
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["runtime"], "grok");
    let loaded = json["sources"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|source| source["status"] == "at startup")
        .map(|source| source["display"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(loaded, ["./AGENTS.md", "~/.grok/rules/team.md"]);
    // Hooks are grouped by hook; each copy names its file, and Grok runs Claude's as foreign.
    let hook = &json["hooks"][0];
    assert_eq!(hook["name"], "swarmr");
    assert_eq!(hook["status"], "runs_foreign");
    let copy = &hook["copies"][0];
    assert_eq!(copy["display"], "~/.claude/settings.json");
    assert_eq!(copy["origin"], "Claude");
    assert_eq!(copy["event"], "SessionStart");
    assert_eq!(copy["command"], "swarmr ping");
    // With GROK_HOME elsewhere, Grok reads trust from there, and so does the fix. A script
    // installed for Claude and in that Grok home is one hook: Grok runs both copies in one cell.
    fs::write(
        home.join(".claude/settings.json"),
        format!(
            r#"{{"hooks":{{"SessionStart":[{{"hooks":[{{"type":"command","command":"swarmr ping"}},{{"type":"command","command":"bash '{}' session"}}]}}]}}}}"#,
            home.join(".claude/hooks/unified.sh").display()
        ),
    )
    .unwrap();
    fs::create_dir_all(home.join("custom-grok/hooks")).unwrap();
    fs::write(
        home.join("custom-grok/hooks/unified.json"),
        format!(
            r#"{{"hooks":{{"SessionStart":[{{"hooks":[{{"type":"command","command":"sh '{}' session"}}]}}]}}}}"#,
            home.join("custom-grok/hooks/unified.sh").display()
        ),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_mdmanager"));
    let custom_home = command
        .args(["hooks", "--json"])
        .env("HOME", &home)
        .env("GROK_HOME", home.join("custom-grok"))
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .current_dir(&repository)
        .output()
        .unwrap();
    assert!(custom_home.status.success(), "{custom_home:?}");
    let custom_home: serde_json::Value = serde_json::from_slice(&custom_home.stdout).unwrap();
    let held_back = &grid_row(&custom_home, "swarmr")["runtimes"]["grok"];
    assert_eq!(held_back["status"], "held_back");
    assert!(
        held_back["problems"][0]["fix"]
            .as_str()
            .unwrap()
            .contains("~/custom-grok/trusted_folders.toml"),
        "{held_back}"
    );
    let labels = custom_home["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["label"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        labels
            .iter()
            .filter(|label| label.starts_with("unified"))
            .copied()
            .collect::<Vec<_>>(),
        ["unified"]
    );
    let unified = &grid_row(&custom_home, "unified")["runtimes"];
    assert_eq!(unified["grok"]["copies"].as_array().unwrap().len(), 2);
    assert_eq!(unified["grok"]["status"], "held_back");
    assert_eq!(unified["claude"]["status"], "held_back");
    // Claude reports the same user settings hook as its own; until the folder is trusted, an
    // interactive Claude holds it back.
    let claude = mdmanager_in(
        &home,
        &repository,
        &["context", "--runtime", "claude", "--json"],
    );
    let claude: serde_json::Value = serde_json::from_slice(&claude.stdout).unwrap();
    let hook = grid_row(&claude, "swarmr");
    assert_eq!(hook["status"], "held_back");
    assert_eq!(hook["copies"][0]["origin"], "user");
    assert_eq!(hook["problems"][0]["interactive_only"], true);
    assert_eq!(
        grid_row(&custom_home, "swarmr")["runtimes"]["claude"]["status"],
        "held_back"
    );

    // Neither the cursor-agent CLI nor the Cursor editor is a runtime any more.
    for runtime in ["cursor-agent", "cursor"] {
        let refused = mdmanager_in(&home, &repository, &["context", "--runtime", runtime]);
        assert!(!refused.status.success(), "{runtime}");
        assert!(
            String::from_utf8(refused.stderr)
                .unwrap()
                .contains(&format!("unknown runtime {runtime};")),
            "{runtime}"
        );
    }
}

#[test]
fn codex_hooks_report_approval_in_context_the_grid_and_status_without_writing() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    let hooks = home.join(".codex/hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    fs::write(
        &hooks,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"swarmr ping"}]}]}}"#,
    )
    .unwrap();
    let before = files(&home.join(".codex"));

    // Codex runs a hook only once `[hooks.state]` approves it.
    let context = mdmanager_in(
        &home,
        &repository,
        &["context", "--runtime", "codex", "--json"],
    );
    assert!(context.status.success(), "{context:?}");
    let context: serde_json::Value = serde_json::from_slice(&context.stdout).unwrap();
    let hook = context["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hook| hook["name"] == "swarmr")
        .unwrap();
    assert_eq!(hook["status"], "not_approved");
    assert_eq!(hook["copies"][0]["display"], "~/.codex/hooks.json");
    let grid = mdmanager_in(&home, &repository, &["hooks", "--json"]);
    let grid: serde_json::Value = serde_json::from_slice(&grid.stdout).unwrap();
    let problem = &grid_row(&grid, "swarmr")["runtimes"]["codex"]["problems"][0];
    let sentence = problem["sentence"].as_str().unwrap();
    assert!(
        sentence.starts_with("swarmr doesn't run in Codex here: "),
        "{sentence}"
    );
    assert!(mdmanager(&home, &["init"]).status.success());
    let status = mdmanager_in(&home, &repository, &["status"]);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains(&format!("Hook problem: {sentence}"))
    );
    // Context, the grid and status read hooks and never approve or write beside them.
    assert_eq!(files(&home.join(".codex")), before);

    // Approved with the hash Codex stores (checked against Codex 0.172.0), it runs; an edit
    // since makes it `changed`.
    let approval = format!(
        "[hooks.state.\"{}:session_start:0:0\"]\ntrusted_hash = \"sha256:8f8f3a7ed91819c0fc3b01bac6d1d2683f34bf5ff59eac537c05166db7ab4b87\"\n",
        hooks.display()
    );
    fs::write(home.join(".codex/config.toml"), &approval).unwrap();
    let grid = mdmanager_in(&home, &repository, &["hooks", "--json"]);
    let grid: serde_json::Value = serde_json::from_slice(&grid.stdout).unwrap();
    assert_eq!(
        grid_row(&grid, "swarmr")["runtimes"]["codex"]["status"],
        "runs"
    );
    // Codex canonicalizes an explicit CODEX_HOME, so approvals keyed by the real folder still
    // apply through a symlink to it.
    #[cfg(unix)]
    {
        let link = home.join("codex-link");
        std::os::unix::fs::symlink(home.join(".codex"), &link).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
            .args(["hooks", "--json"])
            .env("HOME", &home)
            .env("CODEX_HOME", &link)
            .current_dir(&repository)
            .output()
            .unwrap();
        let grid: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            grid_row(&grid, "swarmr")["runtimes"]["codex"]["status"],
            "runs"
        );
    }
    fs::write(
        &hooks,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"swarmr ping --quiet"}]}]}}"#,
    )
    .unwrap();
    let text = mdmanager_in(&home, &repository, &["context", "--runtime", "codex"]);
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("changed"), "{text}");
}

#[test]
fn antigravity_hooks_report_by_hook_in_context_the_grid_and_status_without_writing() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repository)
            .status()
            .unwrap()
            .success()
    );
    let config = home.join(".gemini/config");
    fs::create_dir_all(config.join("plugins/team")).unwrap();
    fs::write(config.join(".migrated"), "").unwrap();
    fs::write(
        config.join("hooks.json"),
        r#"{"zz-user": {"PreInvocation": [{"command": "swarmr ping"}]}}"#,
    )
    .unwrap();
    fs::write(
        config.join("plugins/team/plugin.json"),
        r#"{"name": "team"}"#,
    )
    .unwrap();
    fs::write(
        config.join("plugins/team/hooks.json"),
        r#"{"aa-team": {"PreInvocation": [{"command": "swarmr ping"}]}}"#,
    )
    .unwrap();
    // A trusted folder, so managed Claude hooks on the test machine add no problem.
    fs::write(
        home.join(".claude.json"),
        serde_json::json!({"projects": {repository.display().to_string(): {"hasTrustDialogAccepted": true}}})
            .to_string(),
    )
    .unwrap();
    let before = files(&home);

    let output = mdmanager_in(
        &home,
        &repository,
        &["context", "--runtime", "antigravity", "--json"],
    );
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // Hooks are grouped by name, and agy never merges copies of one command, so each hook
    // runs the command a second time.
    let names = json["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hook| hook["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["aa-team", "zz-user"]);
    let hook = &json["hooks"][1];
    assert_eq!(hook["status"], "runs_times");
    assert_eq!(hook["copies"][0]["display"], "~/.gemini/config/hooks.json");
    assert_eq!(hook["copies"][0]["origin"], "user");
    assert!(
        hook["copies"][0]["note"]
            .as_str()
            .unwrap()
            .starts_with("runs 2 of 2 on PreInvocation")
    );
    assert_eq!(hook["problems"][0]["outcome"], "runs_times");
    assert_eq!(hook["problems"][0]["hooks"], serde_json::json!(["zz-user"]));
    // Hook problems stay with the hooks, out of the instruction warnings.
    assert!(!json["summary"].as_str().unwrap().contains("swarmr ping"));
    let plugin = &json["plugins"][0];
    assert_eq!(plugin["name"], "team");
    assert_eq!(plugin["status"], "on");
    assert_eq!(
        plugin["hooks"][0],
        serde_json::json!({"label": "aa-team", "name": "aa-team"})
    );

    let text = mdmanager_in(&home, &repository, &["context", "--runtime", "antigravity"]);
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("HOOKS · 2 hooks · 1 problem"), "{text}");
    assert!(text.contains("PLUGINS · 1 on"), "{text}");

    // The hook grid lines runtimes up by hook; a runtime without hooks says `none`. Claude's
    // column depends on the test machine's managed settings, so rows skip it.
    let grid = mdmanager_in(&home, &repository, &["hooks"]);
    assert!(grid.status.success(), "{grid:?}");
    let grid = String::from_utf8(grid.stdout).unwrap();
    let row = |label: &str| {
        grid.lines()
            .find(|line| line.starts_with(&format!("{label} ")))
            .unwrap_or_else(|| panic!("{label}\n{grid}"))
            .split_whitespace()
            .skip(2)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let header = grid
        .lines()
        .nth(1)
        .unwrap()
        .split("  ")
        .map(str::trim)
        .filter(|heading| !heading.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        header,
        ["Claude", "Codex", "Grok Build", "Antigravity"],
        "{grid}"
    );
    // The Codex cell depends on this machine's /etc/codex managed hooks: `none` or `—`.
    assert!(row("zz-user").ends_with(" none runs 2×"), "{grid}");
    assert!(grid.contains("⚠ 1 problem\n"), "{grid}");
    let grid_json = mdmanager_in(&home, &repository, &["hooks", "--json"]);
    let grid_json: serde_json::Value = serde_json::from_slice(&grid_json.stdout).unwrap();
    assert_eq!(
        grid_json["runtimes"],
        serde_json::json!(["claude", "codex", "grok", "antigravity"])
    );
    let zz_user = grid_row(&grid_json, "zz-user");
    assert_eq!(
        zz_user["runtimes"]["antigravity"]["copies"][0]["command"],
        "swarmr ping"
    );
    assert!(zz_user["runtimes"].get("grok").is_none());
    let sentence = grid_json["problems"][0]["sentence"].as_str().unwrap();
    assert!(
        sentence.starts_with("aa-team and zz-user run 2 times per event in Antigravity here: "),
        "{sentence}"
    );

    // Context and the hook grid read hooks and plugins and never write beside them.
    assert_eq!(files(&home), before);

    // `status` prints each hook problem for a launch here and keeps its exit code.
    assert!(mdmanager(&home, &["init"]).status.success());
    let status = mdmanager_in(&home, &repository, &["status"]);
    assert!(status.status.success(), "{status:?}");
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains(&format!("Hook problem: {sentence}"))
    );
}

#[test]
fn hook_labels_agree_between_the_grid_and_each_runtime_context() {
    let temp = TempDir::new().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repository = home.join("repo");
    fs::create_dir_all(&repository).unwrap();
    // Codex runs two different `guard` programs, which splits the grid's `guard` rows by path
    // for every runtime, Grok included, though Grok alone sees only one of them.
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/hooks.json"),
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/one/guard"},{"type":"command","command":"/two/guard"}]}]}}"#,
    )
    .unwrap();
    // Grok runs Claude's settings as foreign hooks.
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude/settings.json"),
        format!(
            r#"{{"hooks":{{"SessionStart":[{{"hooks":[{{"type":"command","command":"/one/guard"}},{{"type":"command","command":"/opt/audit-shuttle"}},{{"type":"command","command":"bash '{}' session"}}]}}]}}}}"#,
            home.join(".claude/hooks/herdr-agent-state.sh").display()
        ),
    )
    .unwrap();
    // Antigravity names its copy of the script `herdr`; it joins Claude's script's row. A
    // plugin likewise declares `plugin-local` for the `audit-shuttle` Claude runs.
    let config = home.join(".gemini/config");
    fs::create_dir_all(config.join("plugins/checkteam")).unwrap();
    fs::write(
        config.join("plugins/checkteam/plugin.json"),
        r#"{"name": "checkteam"}"#,
    )
    .unwrap();
    fs::write(
        config.join("plugins/checkteam/hooks.json"),
        r#"{"plugin-local": {"Stop": [{"command": "/opt/audit-shuttle"}]}}"#,
    )
    .unwrap();
    fs::write(config.join(".migrated"), "").unwrap();
    fs::write(
        config.join("hooks.json"),
        serde_json::json!({"herdr": {"Stop": [{"command": format!(
            "bash '{}' session",
            home.join(".gemini/hooks/herdr-agent-state.sh").display()
        )}]}})
        .to_string(),
    )
    .unwrap();

    let grid = mdmanager_in(&home, &repository, &["hooks", "--json"]);
    assert!(grid.status.success(), "{grid:?}");
    let grid: serde_json::Value = serde_json::from_slice(&grid.stdout).unwrap();
    // Every runtime's Context names each of its hooks by the grid row it sits in. Managed
    // hooks on the test machine appear on both sides alike.
    for runtime in ["claude", "codex", "grok", "antigravity"] {
        let grid_labels = grid["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["runtimes"].get(runtime).is_some())
            .map(|row| row["label"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let context = mdmanager_in(
            &home,
            &repository,
            &["context", "--runtime", runtime, "--json"],
        );
        assert!(context.status.success(), "{context:?}");
        let context: serde_json::Value = serde_json::from_slice(&context.stdout).unwrap();
        let context_labels = context["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hook| hook["label"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(context_labels, grid_labels, "{runtime}");
    }
    assert!(
        grid_row(&grid, "guard (/one/guard)")["runtimes"]
            .get("grok")
            .is_some()
    );
    let herdr = &grid_row(&grid, "herdr-agent-state")["runtimes"];
    assert_eq!(herdr["antigravity"]["copies"][0]["name"], "herdr");
    // The plugin inventory names its declared hook by the same grid row.
    grid_row(&grid, "audit-shuttle");
    let context = mdmanager_in(
        &home,
        &repository,
        &["context", "--runtime", "antigravity", "--json"],
    );
    let context: serde_json::Value = serde_json::from_slice(&context.stdout).unwrap();
    assert_eq!(
        context["plugins"][0]["hooks"],
        serde_json::json!([{"label": "audit-shuttle", "name": "plugin-local"}])
    );
    // The text list and the plugin inventory add the runtime's own name where it differs from
    // the row's.
    let text = mdmanager_in(&home, &repository, &["context", "--runtime", "antigravity"]);
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains(" herdr-agent-state (Antigravity: herdr)\n"),
        "{text}"
    );
    assert!(
        text.contains(" audit-shuttle (Antigravity: plugin-local)\n"),
        "{text}"
    );
}

#[test]
fn init_rejects_unknown_and_duplicate_global_targets_before_writing() {
    let unknown_home = TempDir::new().unwrap();
    let unknown = mdmanager(unknown_home.path(), &["init", "other"]);
    assert!(!unknown.status.success());
    assert!(
        String::from_utf8(unknown.stderr)
            .unwrap()
            .contains("target other")
    );
    assert!(!unknown_home.path().join(".mdmanager").exists());

    let duplicate_home = TempDir::new().unwrap();
    let duplicate = mdmanager(duplicate_home.path(), &["init", "codex", "codex"]);
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8(duplicate.stderr)
            .unwrap()
            .contains("codex")
    );
    assert!(!duplicate_home.path().join(".mdmanager").exists());
}

#[test]
fn doctor_missing_configuration_offers_recovery_without_writing() {
    let home = TempDir::new().unwrap();
    let before = files(home.path());
    let output = mdmanager(home.path(), &["doctor"]);

    assert!(!output.status.success());
    assert_eq!(files(home.path()), before);
    assert!(!mdmanager_data_dir(home.path()).exists());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("mdmanager init"));
}

#[test]
fn help_exposes_commands_targets_and_navigation_keys() {
    let output = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for command in ["init", "doctor"] {
        assert!(help.lines().any(|line| {
            let mut fields = line.split_whitespace();
            fields.next() == Some(command) && fields.next().is_some()
        }));
    }

    let output = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .args(["init", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Usage: mdmanager init [GLOBAL_TARGET]..."));
    assert!(help.contains("claude, codex, grok, pi"));

    let output = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .args(["tui", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("mdmanager tui"));
    assert!(help.contains("mdmanager docs migrate"));
    for key in ["Shift+Up/Down", "r", "Esc"] {
        assert!(help.lines().any(|line| {
            let mut fields = line.split_whitespace();
            fields.next() == Some(key) && fields.next().is_some()
        }));
    }
}

#[test]
fn bundled_docs_work_without_configuration() {
    let home = TempDir::new().unwrap();
    let index = mdmanager(home.path(), &["docs"]);
    assert!(index.status.success());
    let index = String::from_utf8(index.stdout).unwrap();
    let names = index
        .lines()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect::<Vec<_>>();
    let unique = names.iter().collect::<std::collections::HashSet<_>>();
    assert_eq!(unique.len(), names.len());

    for (topic, source) in [
        ("context", include_str!("../docs/context.md")),
        ("hooks", include_str!("../docs/hooks.md")),
        ("claude", include_str!("../docs/claude-code.md")),
        ("codex", include_str!("../docs/codex.md")),
        ("grok", include_str!("../docs/grok.md")),
        ("grok-desktop", include_str!("../docs/grok-desktop.md")),
        ("pi", include_str!("../docs/pi.md")),
        ("concepts", include_str!("../docs/concepts.md")),
        ("configuration", include_str!("../docs/configuration.md")),
        ("cli", include_str!("../docs/cli.md")),
        ("antigravity", include_str!("../docs/antigravity.md")),
        ("migrate", include_str!("../docs/migrate.md")),
        ("start", include_str!("../docs/start.md")),
        ("tui", include_str!("../docs/tui.md")),
    ] {
        assert!(names.contains(&topic), "{topic}");
        let output = mdmanager(home.path(), &["docs", topic]);
        assert!(output.status.success(), "{topic}");
        assert_eq!(output.stdout, source.as_bytes(), "{topic}");
    }
    assert!(!home.path().join(".mdmanager").exists());

    let missing = mdmanager(home.path(), &["docs", "missing"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .contains("run `mdmanager docs`")
    );
}

#[test]
fn context_reports_rules_imports_exclusions_and_json() {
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
    fs::create_dir_all(repository.path().join(".claude/rules")).unwrap();
    fs::create_dir_all(repository.path().join("docs")).unwrap();
    fs::create_dir_all(repository.path().join(".pi")).unwrap();
    fs::write(
        repository.path().join("CLAUDE.md"),
        "# Project\n\nSee @./docs/testing.md but not `@docs/ignored.md`.\n",
    )
    .unwrap();
    fs::write(repository.path().join("docs/testing.md"), "# Testing\n").unwrap();
    let rule = repository.path().join(".claude/rules/tests.md");
    fs::write(&rule, "---\npaths: ['tests/**']\n---\n# Test rules\n").unwrap();
    fs::write(
        repository.path().join(".claude/settings.local.json"),
        format!(
            "{{\"claudeMdExcludes\":[{}]}}",
            serde_json::to_string(&rule.display().to_string()).unwrap()
        ),
    )
    .unwrap();
    fs::write(repository.path().join(".pi/SYSTEM.md"), "# Out of scope\n").unwrap();

    fs::write(
        repository.path().join(".claude/rules/incomplete.md"),
        "---\nalwaysApply: true\npaths: ['tests/**']\n",
    )
    .unwrap();

    let output = mdmanager_in(
        home.path(),
        repository.path(),
        &["context", "--runtime", "claude"],
    );
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("CLAUDE.md"));
    assert!(output.contains(".claude/rules/tests.md"));
    assert!(output.contains("excluded"));
    assert!(output.contains("imports ./docs/testing.md"));
    assert!(!output.contains("ignored.md"));

    let json = mdmanager_in(
        home.path(),
        repository.path(),
        &["context", "--runtime", "claude", "--json"],
    );
    assert!(json.status.success());
    let json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(json["sources"].as_array().unwrap().iter().any(|source| {
        source["display"] == "./.claude/rules/incomplete.md"
            && source["status"] == "uncertain"
            && source["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty())
    }));
    assert_eq!(json["runtime"], "claude");
    assert!(json["summary"].as_str().is_some());
    assert!(json["sources"].as_array().is_some_and(|sources| {
        sources
            .iter()
            .any(|source| source["display"] == "./.claude/rules/tests.md")
    }));

    let pi = mdmanager_in(
        home.path(),
        repository.path(),
        &["context", "--runtime", "pi"],
    );
    assert!(pi.status.success());
    assert!(!String::from_utf8(pi.stdout).unwrap().contains("SYSTEM.md"));
}

#[test]
fn context_remains_available_when_the_global_manifest_is_invalid() {
    let home = setup();
    fs::write(home.path().join(".mdmanager/mdmanager.toml"), "[").unwrap();

    let output = mdmanager_in(home.path(), home.path(), &["context", "--runtime", "codex"]);

    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout).unwrap().contains("Codex"));
}

#[test]
fn context_honors_claude_and_pi_user_directories() {
    let home = TempDir::new().unwrap();
    let repository = TempDir::new().unwrap();
    let claude_dir = home.path().join("claude-config");
    let pi_dir = home.path().join("pi-config");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::create_dir_all(&pi_dir).unwrap();
    fs::write(claude_dir.join("CLAUDE.md"), "custom Claude").unwrap();
    fs::write(pi_dir.join("AGENTS.md"), "custom Pi").unwrap();

    let claude = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .args(["context", "--runtime", "claude", "--json"])
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", &claude_dir)
        .current_dir(repository.path())
        .output()
        .unwrap();
    assert!(claude.status.success());
    let claude: serde_json::Value = serde_json::from_slice(&claude.stdout).unwrap();
    assert!(claude["sources"].as_array().is_some_and(|sources| {
        sources.iter().any(|source| {
            source["path"].as_str() == Some(claude_dir.join("CLAUDE.md").to_str().unwrap())
        })
    }));

    // Set explicitly, even to the default folder, CLAUDE_CONFIG_DIR also moves the trust file
    // into that folder.
    let default_dir = home.path().join(".claude");
    let launch = fs::canonicalize(repository.path()).unwrap();
    fs::create_dir_all(&default_dir).unwrap();
    fs::write(
        default_dir.join("settings.json"),
        r#"{"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": "/fx/trusted"}]}]}}"#,
    )
    .unwrap();
    fs::write(
        default_dir.join(".claude.json"),
        serde_json::json!({"projects": {launch.to_str().unwrap(): {"hasTrustDialogAccepted": true}}})
            .to_string(),
    )
    .unwrap();
    let claude = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .args(["context", "--runtime", "claude", "--json"])
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", &default_dir)
        .current_dir(&launch)
        .output()
        .unwrap();
    let claude: serde_json::Value = serde_json::from_slice(&claude.stdout).unwrap();
    assert_eq!(claude["hooks"][0]["status"], "runs", "{claude}");

    let pi = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .args(["context", "--runtime", "pi", "--json"])
        .env("HOME", home.path())
        .env("PI_CODING_AGENT_DIR", &pi_dir)
        .current_dir(repository.path())
        .output()
        .unwrap();
    assert!(pi.status.success());
    let pi: serde_json::Value = serde_json::from_slice(&pi.stdout).unwrap();
    assert!(pi["sources"].as_array().is_some_and(|sources| {
        sources.iter().any(|source| {
            source["path"].as_str() == Some(pi_dir.join("AGENTS.md").to_str().unwrap())
        })
    }));
}

#[test]
fn codex_context_honors_custom_home_root_candidates_and_shared_budget() {
    let home = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let codex = home.path().join("custom-codex");
    let root = workspace.path().join("root");
    let child = root.join("child");
    let cwd = child.join("deep");
    fs::create_dir_all(&codex).unwrap();
    fs::create_dir_all(cwd.join(".git")).unwrap();
    fs::write(root.join(".instructions-root"), "").unwrap();
    fs::write(workspace.path().join("AGENTS.md"), "above root").unwrap();
    fs::write(codex.join("config.toml"),
        "project_root_markers = ['.instructions-root']\nproject_doc_fallback_filenames = ['FIRST.md', 'SECOND.md']\nproject_doc_max_bytes = 5\n").unwrap();
    fs::write(
        codex.join("AGENTS.md"),
        "home is outside the project budget",
    )
    .unwrap();
    for (path, content) in [
        (root.join("AGENTS.override.md"), ""),
        (root.join("AGENTS.md"), "123"),
        (root.join("FIRST.md"), "shadowed"),
        (child.join("FIRST.md"), "4567"),
        (child.join("SECOND.md"), "shadowed"),
        (cwd.join("AGENTS.override.md"), "override"),
        (cwd.join("AGENTS.md"), "shadowed"),
    ] {
        fs::write(path, content).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
        .args(["context", "--runtime", "codex", "--json"])
        .env("HOME", home.path())
        .env("CODEX_HOME", &codex)
        .env("PATH", home.path())
        .current_dir(&cwd)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let sources = json["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 8);
    for (path, status) in [
        (codex.join("AGENTS.md"), "at startup"),
        (root.join("AGENTS.override.md"), "empty"),
        (root.join("AGENTS.md"), "not selected"),
        (root.join("FIRST.md"), "not selected"),
        (child.join("FIRST.md"), "at startup"),
        (child.join("SECOND.md"), "not selected"),
        (cwd.join("AGENTS.override.md"), "partial"),
        (cwd.join("AGENTS.md"), "not selected"),
    ] {
        let source = sources
            .iter()
            .find(|source| {
                fs::canonicalize(source["path"].as_str().unwrap()).unwrap()
                    == fs::canonicalize(&path).unwrap()
            })
            .unwrap();
        assert_eq!(source["status"], status, "{path:?}");
    }
}

#[test]
fn codex_context_reports_invalid_configuration_in_human_and_json_output() {
    let home = TempDir::new().unwrap();
    let repository = TempDir::new().unwrap();
    fs::create_dir_all(home.path().join(".codex")).unwrap();
    fs::write(home.path().join(".codex/config.toml"), "invalid = [").unwrap();

    let human = mdmanager_in(
        home.path(),
        repository.path(),
        &["context", "--runtime", "codex"],
    );
    assert!(human.status.success());
    assert!(
        String::from_utf8(human.stdout)
            .unwrap()
            .contains("Warning: invalid")
    );

    let json = mdmanager_in(
        home.path(),
        repository.path(),
        &["context", "--runtime", "codex", "--json"],
    );
    assert!(json.status.success());
    let json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(json.get("warnings").is_none());
    assert!(
        json["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("Warning: invalid"))
    );
}

#[test]
fn render_apply_status_and_modified_recovery() {
    let home = setup();
    let rendered = mdmanager(home.path(), &["render", "default", "claude"]);
    assert!(rendered.status.success());
    assert_eq!(
        String::from_utf8(rendered.stdout).unwrap(),
        "# Global Claude\n\n### Focused Changes\n\nTouch only what the task requires.\n\n### Claude\n\nUse ordinary chat text for questions.\n"
    );

    let initial = mdmanager(home.path(), &["status"]);
    assert!(!initial.status.success());
    assert!(
        String::from_utf8(initial.stderr)
            .unwrap()
            .contains("no active profile")
    );

    let before_refusal = files(home.path());
    let needs_yes = mdmanager(home.path(), &["apply", "default"]);
    assert!(!needs_yes.status.success());
    let plan = String::from_utf8(needs_yes.stdout).unwrap();
    assert!(plan.contains("Profile: default"));
    assert!(plan.contains("not found"));
    assert!(plan.contains("+++ expected: default/claude"));
    assert_eq!(files(home.path()), before_refusal);
    assert!(
        String::from_utf8(needs_yes.stderr)
            .unwrap()
            .contains("requires --yes")
    );

    let applied = mdmanager(home.path(), &["apply", "default", "--yes"]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let current = mdmanager(home.path(), &["status"]);
    assert!(current.status.success());
    assert!(
        String::from_utf8(current.stdout)
            .unwrap()
            .contains("current")
    );

    // Launched in home, Claude also loads a copy of the Global file at ~/.claude/AGENTS.md;
    // status and Context both warn. A canonical home keeps one spelling of the user file.
    let canonical_home = fs::canonicalize(home.path()).unwrap();
    let copy = canonical_home.join(".claude/AGENTS.md");
    fs::copy(canonical_home.join(".claude/CLAUDE.md"), &copy).unwrap();
    let duplicate_warned = |arguments: &[&str]| {
        let output = mdmanager_in(&canonical_home, &canonical_home, arguments);
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .any(|line| {
                line.contains("Warning: Duplicate instructions:")
                    && line.contains("CLAUDE.md")
                    && line.contains("AGENTS.md")
            })
    };
    assert!(duplicate_warned(&["status"]));
    assert!(duplicate_warned(&["context", "--runtime", "claude"]));
    fs::remove_file(&copy).unwrap();
    assert!(!duplicate_warned(&["status"]));
    let no_op = mdmanager(home.path(), &["apply", "--yes"]);
    assert!(no_op.status.success());
    let no_op = String::from_utf8(no_op.stdout).unwrap();
    assert_eq!(no_op.matches("Agents").count(), 1);
    assert_eq!(no_op.matches("Claude").count(), 1);

    fs::write(
        home.path().join(".mdmanager/sections/common.md"),
        "### Common\n\nChanged source.\n",
    )
    .unwrap();
    let difference = mdmanager(home.path(), &["diff", "default", "claude"]);
    assert!(difference.status.success());
    let difference = String::from_utf8(difference.stdout).unwrap();
    assert!(difference.contains("---"));
    assert!(difference.contains("+++"));
    let out_of_sync = mdmanager(home.path(), &["status"]);
    assert!(!out_of_sync.status.success());
    let out_of_sync = String::from_utf8(out_of_sync.stdout).unwrap();
    assert!(out_of_sync.contains("out of sync"));
    assert!(out_of_sync.contains("run `mdmanager apply`"));
    assert!(mdmanager(home.path(), &["apply", "--yes"]).status.success());

    let target = home.path().join(".claude/CLAUDE.md");
    fs::write(&target, "manual edit\n").unwrap();
    let refused = mdmanager(home.path(), &["apply", "--yes"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8(refused.stderr)
            .unwrap()
            .contains("--force")
    );
    let forced = mdmanager(home.path(), &["apply", "--yes", "--force"]);
    assert!(forced.status.success());
    assert_eq!(
        fs::read_to_string(mdmanager_data_dir(home.path()).join("backups/claude.bak")).unwrap(),
        "manual edit\n"
    );
    assert!(mdmanager(home.path(), &["status"]).status.success());
}

// `mdmanager status | awk '{exit}'`: a reader that stops early closes the pipe, and the
// command must still finish with its own exit status instead of panicking.
#[test]
fn a_closed_stdout_pipe_is_successful() {
    let home = setup();
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );
    for arguments in [&["render", "default", "claude"][..], &["status"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        // The reader is gone before mdmanager starts, so every write meets a closed pipe.
        drop(reader);
        let output = mdmanager_command(home.path(), arguments)
            .stdout(writer)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty(), "{arguments:?}: {output:?}");
    }
}

#[test]
fn doctor_reports_a_removed_active_profile_and_the_repair_command() {
    let home = setup();
    let applied = mdmanager(home.path(), &["apply", "default", "--yes"]);
    assert!(applied.status.success());

    let manifest_path = home.path().join(".mdmanager/mdmanager.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    fs::write(
        &manifest_path,
        manifest.replace("[profiles.default]", "[profiles.repos]"),
    )
    .unwrap();

    let output = mdmanager(home.path(), &["doctor"]);
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("Global manifest: valid"));
    assert!(output.contains("`default`"));
    assert!(output.contains("Available Profiles: repos, work"));
    assert!(output.contains("Detected Profile: repos"));
    assert!(output.contains("mdmanager apply repos"));

    let status = mdmanager(home.path(), &["status"]);
    assert!(!status.status.success());
    assert!(
        String::from_utf8(status.stderr)
            .unwrap()
            .contains("run `mdmanager doctor`")
    );

    let repaired = mdmanager(home.path(), &["apply", "repos"]);
    assert!(repaired.status.success());
    let healthy = mdmanager(home.path(), &["doctor"]);
    assert!(healthy.status.success());
}

#[test]
fn doctor_repairs_invalid_generated_state_without_changing_targets() {
    let home = setup();
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );
    let targets = [
        home.path().join(".claude/CLAUDE.md"),
        home.path().join(".codex/AGENTS.md"),
    ];
    let before = targets
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    let state = home.path().join(".mdmanager/state/state.toml");
    fs::write(&state, "active_profile = [").unwrap();

    let repaired = mdmanager(home.path(), &["doctor"]);
    assert!(repaired.status.success());
    let output = String::from_utf8(repaired.stdout).unwrap();
    assert!(output.contains("Deployment state: invalid"));
    let repaired_state: toml::Value = toml::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(repaired_state["active_profile"].as_str(), Some("default"));
    assert!(mdmanager(home.path(), &["doctor"]).status.success());
    for (path, expected) in targets.iter().zip(&before) {
        assert_eq!(&fs::read(path).unwrap(), expected);
    }
    let config = home.path().join(".mdmanager/mdmanager.toml");
    let source = fs::read_to_string(&config).unwrap();
    let mut manifest: toml::Value = toml::from_str(&source).unwrap();
    let duplicate = manifest["profiles"]["default"].clone();
    manifest["profiles"]
        .as_table_mut()
        .unwrap()
        .insert("identical".into(), duplicate);
    fs::write(&config, toml::to_string(&manifest).unwrap()).unwrap();
    fs::write(&state, "active_profile = [").unwrap();
    let ambiguous = mdmanager(home.path(), &["doctor"]);
    assert!(!ambiguous.status.success());
    let cleared: toml::Value = toml::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
    assert!(cleared.get("active_profile").is_none());
    assert!(cleared["targets"].as_table().unwrap().is_empty());
    let state_before = fs::read(&state).unwrap();
    assert!(
        !mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );
    assert_eq!(fs::read(&state).unwrap(), state_before);
    for (path, expected) in targets.iter().zip(&before) {
        assert_eq!(&fs::read(path).unwrap(), expected);
    }
}

#[test]
fn doctor_clears_invalid_state_when_no_profile_matches() {
    let home = setup();
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );
    fs::write(home.path().join(".codex/AGENTS.md"), "manual\n").unwrap();
    fs::write(
        home.path().join(".mdmanager/state/state.toml"),
        "active_profile = [",
    )
    .unwrap();

    let repaired = mdmanager(home.path(), &["doctor"]);
    assert!(!repaired.status.success());
    let output = String::from_utf8(repaired.stdout).unwrap();
    assert!(output.contains("Matching Profiles: none"));
    let state: toml::Value = toml::from_str(
        &fs::read_to_string(home.path().join(".mdmanager/state/state.toml")).unwrap(),
    )
    .unwrap();
    assert!(state.get("active_profile").is_none());
    assert!(state["targets"].as_table().unwrap().is_empty());
    assert!(output.contains("mdmanager apply PROFILE"));

    let review = mdmanager(home.path(), &["apply", "default"]);
    assert!(!review.status.success());
    assert!(
        String::from_utf8(review.stdout)
            .unwrap()
            .contains("existing · not managed by mdmanager")
    );
    assert_eq!(
        fs::read_to_string(home.path().join(".codex/AGENTS.md")).unwrap(),
        "manual\n"
    );
}

#[test]
fn doctor_gives_a_safe_action_for_a_directory_target() {
    let home = setup();
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );
    let target = home.path().join(".codex/AGENTS.md");
    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep.md"), "user content\n").unwrap();
    let before = files(home.path());

    let output = mdmanager(home.path(), &["doctor"]);
    assert_eq!(files(home.path()), before);
    assert!(!output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains(&target.display().to_string()));
    assert!(output.lines().any(|line| line.starts_with("Action: ")));
    assert!(
        !output
            .split_whitespace()
            .any(|word| matches!(word, "remove" | "delete"))
    );
    assert!(target.is_dir());
}

#[test]
fn project_adopt_render_check_and_apply() {
    for (id, filename, section_filename) in [
        ("agents", "AGENTS.md", "agents.md"),
        ("claude", "CLAUDE.md", "claude-code.md"),
    ] {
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
        let section_path = repository
            .path()
            .join(".mdmanager/sections")
            .join(section_filename);
        let original = "# Existing\n\nKeep these bytes.\n";
        fs::write(repository.path().join(filename), original).unwrap();
        fs::write(
            repository.path().join("CLAUDE.local.md"),
            "tracked local file\n",
        )
        .unwrap();
        assert!(
            Command::new("git")
                .args(["add", "CLAUDE.local.md"])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );

        assert_pipe_refuses(home.path(), repository.path(), &["project", "adopt", id]);

        let adopted = mdmanager_in(
            home.path(),
            repository.path(),
            &["project", "adopt", id, "--yes"],
        );
        assert!(
            adopted.status.success(),
            "{}",
            String::from_utf8_lossy(&adopted.stderr)
        );
        assert_eq!(
            fs::read_to_string(repository.path().join(filename)).unwrap(),
            original
        );
        assert_eq!(fs::read_to_string(&section_path).unwrap(), original);
        assert!(!repository.path().join(".gitignore").exists());

        let manifest_path = repository.path().join(".mdmanager/project.toml");
        let manifest_source = fs::read_to_string(&manifest_path).unwrap();
        let manifest: toml::Value = toml::from_str(&manifest_source).unwrap();
        assert_eq!(manifest["sections"][0]["id"].as_str(), Some(id));
        assert_eq!(
            manifest["sections"][0]["path"].as_str(),
            Some(format!("sections/{section_filename}").as_str())
        );

        let rendered = mdmanager_in(home.path(), repository.path(), &["project", "render", id]);
        assert!(rendered.status.success());
        assert_eq!(String::from_utf8(rendered.stdout).unwrap(), original);
        assert!(
            mdmanager_in(home.path(), repository.path(), &["project", "check"])
                .status
                .success()
        );

        fs::write(&section_path, "# Changed\n").unwrap();
        let difference = mdmanager_in(home.path(), repository.path(), &["project", "diff", id]);
        assert!(difference.status.success());
        let difference = String::from_utf8(difference.stdout).unwrap();
        assert!(difference.contains("---"));
        assert!(difference.contains("+++"));
        assert!(
            !mdmanager_in(home.path(), repository.path(), &["project", "check"])
                .status
                .success()
        );
        assert_pipe_refuses(home.path(), repository.path(), &["project", "apply", id]);

        assert!(
            mdmanager_in(
                home.path(),
                repository.path(),
                &["project", "apply", id, "--yes"],
            )
            .status
            .success()
        );
        assert_eq!(
            fs::read_to_string(repository.path().join(filename)).unwrap(),
            "# Changed\n"
        );
    }
}

#[test]
fn project_check_accepts_an_empty_manifest_without_writing() {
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
    fs::create_dir_all(repository.path().join(".mdmanager")).unwrap();
    fs::write(
        repository.path().join(".mdmanager/project.toml"),
        "format = 1\n",
    )
    .unwrap();

    let before = (files(home.path()), files(repository.path()));
    let output = mdmanager_in(home.path(), repository.path(), &["project", "check"]);

    assert!(output.status.success());
    assert_eq!((files(home.path()), files(repository.path())), before);
}

#[test]
fn local_status_refuses_non_git_directories_without_writing() {
    let home = TempDir::new().unwrap();
    let directory = TempDir::new().unwrap();

    let before = (files(home.path()), files(directory.path()));
    let output = mdmanager_in(home.path(), directory.path(), &["local", "status"]);
    assert_eq!((files(home.path()), files(directory.path())), before);
    assert!(!directory.path().join(".mdmanager").exists());
    assert!(!mdmanager_data_dir(home.path()).exists());

    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("Git worktree"));
}

#[test]
fn project_create_authors_management_then_applies_the_root_file() {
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
    let draft = repository.path().join("draft.md");
    fs::write(&draft, "# New project instructions\n").unwrap();

    assert_pipe_refuses(
        home.path(),
        repository.path(),
        &[
            "project",
            "create",
            "agents",
            "--from",
            draft.to_str().unwrap(),
        ],
    );

    let created = mdmanager_in(
        home.path(),
        repository.path(),
        // The target defaults to agents.
        &[
            "project",
            "create",
            "--from",
            draft.to_str().unwrap(),
            "--yes",
        ],
    );
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(!repository.path().join("AGENTS.md").exists());
    assert_eq!(
        fs::read_to_string(repository.path().join(".mdmanager/sections/agents.md")).unwrap(),
        "# New project instructions\n"
    );
    assert!(!repository.path().join(".gitignore").exists());

    let created = mdmanager_in(
        home.path(),
        repository.path(),
        &[
            "project",
            "create",
            "claude",
            "--from",
            draft.to_str().unwrap(),
            "--yes",
        ],
    );
    assert!(created.status.success());
    assert!(!repository.path().join("CLAUDE.md").exists());
    assert_eq!(
        fs::read_to_string(repository.path().join(".mdmanager/sections/claude-code.md")).unwrap(),
        "# New project instructions\n"
    );
    let agents = repository.path().canonicalize().unwrap().join("AGENTS.md");
    let manifest_path = repository.path().join(".mdmanager/project.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    let claude_section = repository.path().join(".mdmanager/sections/claude-code.md");
    fs::write(&claude_section, "# Claude\n").unwrap();
    let plan_warnings = |arguments: &[&str]| {
        let before = (files(home.path()), files(repository.path()));
        let plan = mdmanager_in(home.path(), repository.path(), arguments);
        assert!(!plan.status.success());
        assert!(String::from_utf8_lossy(&plan.stderr).contains("requires --yes"));
        assert_eq!((files(home.path()), files(repository.path())), before);
        String::from_utf8(plan.stdout)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("Warning:"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    // Beside the agents target, CLAUDE.md imports AGENTS.md and holds only Claude's Sections,
    // so Claude keeps AGENTS.md even before it exists and Grok gets each Section once.
    let rendered = mdmanager_in(
        home.path(),
        repository.path(),
        &["project", "render", "claude"],
    );
    assert_eq!(
        String::from_utf8(rendered.stdout).unwrap(),
        "@AGENTS.md\n\n# Claude\n"
    );
    assert!(plan_warnings(&["project", "apply"]).is_empty());

    // A claude target that also lists agents Sections renders without them, and the listing is
    // reported with the fix, never rewritten.
    let repeating = manifest.replace(
        "[targets.claude]\nsections = [\"claude\"]",
        "[targets.claude]\nsections = [\"claude\", \"agents\"]",
    );
    fs::write(&manifest_path, &repeating).unwrap();
    let rendered = mdmanager_in(
        home.path(),
        repository.path(),
        &["project", "render", "claude"],
    );
    assert_eq!(
        String::from_utf8(rendered.stdout).unwrap(),
        "@AGENTS.md\n\n# Claude\n"
    );
    let check = mdmanager_in(home.path(), repository.path(), &["project", "check"]);
    assert!(!check.status.success());
    let check = String::from_utf8(check.stdout).unwrap();
    assert!(
        check
            .lines()
            .any(|line| line.starts_with("Problem:") && line.contains("agents")),
        "{check}"
    );
    let warnings = plan_warnings(&["project", "apply", "claude"]);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("[targets.claude]"));
    assert_eq!(fs::read_to_string(&manifest_path).unwrap(), repeating);

    // An import-only CLAUDE.md is a valid composition beside the agents target.
    fs::write(
        &manifest_path,
        manifest.replace(
            "[targets.claude]\nsections = [\"claude\"]",
            "[targets.claude]\nsections = []",
        ),
    )
    .unwrap();
    let applied = mdmanager_in(
        home.path(),
        repository.path(),
        &["project", "apply", "--yes"],
    );
    assert!(applied.status.success());
    assert!(
        !String::from_utf8_lossy(&applied.stdout)
            .lines()
            .any(|line| line.starts_with("Warning:"))
    );
    assert_eq!(
        fs::read_to_string(repository.path().join("CLAUDE.md")).unwrap(),
        "@AGENTS.md\n"
    );
    assert_eq!(
        fs::read_to_string(&agents).unwrap(),
        "# New project instructions\n"
    );
    assert!(
        mdmanager_in(home.path(), repository.path(), &["project", "check"])
            .status
            .success()
    );

    // Without the agents target CLAUDE.md drops the import and loses the AGENTS.md it loaded.
    fs::write(
        &manifest_path,
        manifest.replace("[targets.agents]\nsections = [\"agents\"]", ""),
    )
    .unwrap();
    let applied = mdmanager_in(
        home.path(),
        repository.path(),
        &["project", "apply", "claude", "--yes"],
    );
    assert!(applied.status.success());
    let output = String::from_utf8(applied.stdout).unwrap();
    let warnings = output
        .lines()
        .filter(|line| line.starts_with("Warning:"))
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains(agents.to_str().unwrap()));
    assert_eq!(
        fs::read_to_string(repository.path().join("CLAUDE.md")).unwrap(),
        "# Claude\n"
    );
}

#[test]
fn project_create_allows_tracked_optional_local_override_paths() {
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
    fs::write(repository.path().join("AGENTS.override.md"), "external\n").unwrap();
    fs::write(repository.path().join(".gitignore"), "/target\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "AGENTS.override.md"])
            .current_dir(repository.path())
            .status()
            .unwrap()
            .success()
    );
    let draft = repository.path().join("draft.md");
    fs::write(&draft, "# Project instructions\n").unwrap();

    let output = mdmanager_in(
        home.path(),
        repository.path(),
        &[
            "project",
            "create",
            "agents",
            "--from",
            draft.to_str().unwrap(),
            "--yes",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(repository.path().join(".mdmanager/project.toml").is_file());
    assert_eq!(
        fs::read_to_string(repository.path().join("AGENTS.override.md")).unwrap(),
        "external\n"
    );
    assert_eq!(
        fs::read_to_string(repository.path().join(".gitignore")).unwrap(),
        "/target\n"
    );
}

#[test]
fn managed_local_override_is_machine_owned_and_hash_guarded() {
    let home = setup();
    let repository = TempDir::new().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repository.path())
            .status()
            .unwrap()
            .success()
    );
    fs::write(repository.path().join("AGENTS.md"), "# Shared\n").unwrap();
    add_personal_section(home.path(), "local", "Local instructions", "# Shared\n");
    assert!(
        mdmanager_in(
            home.path(),
            repository.path(),
            &["project", "adopt", "agents", "--yes"],
        )
        .status
        .success()
    );
    let exclude = repository.path().join(".git/info/exclude");
    let exclude_before = fs::read_to_string(&exclude).unwrap();

    let created = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "create", "agents", "local"],
    );
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(!repository.path().join("AGENTS.override.md").exists());
    assert_eq!(fs::read_to_string(&exclude).unwrap(), exclude_before);
    let difference = mdmanager_in(home.path(), repository.path(), &["local", "diff", "agents"]);
    assert!(difference.status.success());
    let difference = String::from_utf8(difference.stdout).unwrap();
    assert!(difference.contains("---"));
    assert!(difference.contains("+++"));
    let data_projects = mdmanager_data_dir(home.path()).join("projects");
    assert_eq!(fs::read_dir(&data_projects).unwrap().count(), 1);
    let status = mdmanager_in(home.path(), repository.path(), &["local", "status"]);
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(status.contains("Section local:"));
    assert!(status.contains("sections/local.md"));
    assert!(!status.contains("Identity:"));

    let repeated = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "create", "agents", "local"],
    );
    assert!(!repeated.status.success());
    assert!(
        String::from_utf8(repeated.stderr)
            .unwrap()
            .contains("agents")
    );

    assert_pipe_refuses(
        home.path(),
        repository.path(),
        &["local", "apply", "agents"],
    );

    let applied = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "apply", "agents", "--yes"],
    );
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_output = String::from_utf8(applied.stdout).unwrap();
    let exclusion_plan = format!(
        "  /AGENTS.override.md in {}",
        exclude.canonicalize().unwrap().display()
    );
    assert_eq!(
        applied_output
            .lines()
            .filter(|line| *line == exclusion_plan)
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(repository.path().join("AGENTS.override.md")).unwrap(),
        "# Shared\n"
    );
    assert!(
        Command::new("git")
            .args(["check-ignore", "-q", "AGENTS.override.md"])
            .current_dir(repository.path())
            .status()
            .unwrap()
            .success()
    );

    fs::write(repository.path().join("AGENTS.override.md"), "manual\n").unwrap();
    let refused = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "apply", "agents", "--yes"],
    );
    assert!(!refused.status.success());
    let error = String::from_utf8(refused.stderr).unwrap();
    assert!(error.contains("refusing to overwrite"));
    assert!(error.contains("sections/local.md"));

    #[cfg(unix)]
    {
        let output = repository.path().join("AGENTS.override.md");
        fs::remove_file(&output).unwrap();
        std::os::unix::fs::symlink("missing.md", &output).unwrap();
        let exclusion = fs::read(&exclude).unwrap();
        let refused = mdmanager_in(
            home.path(),
            repository.path(),
            &["local", "apply", "agents", "--yes"],
        );
        assert!(!refused.status.success());
        assert_eq!(
            fs::read_link(output).unwrap(),
            std::path::Path::new("missing.md")
        );
        assert_eq!(fs::read(&exclude).unwrap(), exclusion);
    }
}

#[test]
fn managed_claude_local_instructions_are_additive() {
    let home = setup();
    let repository = TempDir::new().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repository.path())
            .status()
            .unwrap()
            .success()
    );
    fs::write(repository.path().join("AGENTS.md"), "# Shared Claude\n").unwrap();
    add_personal_section(
        home.path(),
        "claude-local",
        "Local Claude instructions",
        "# Local Claude instructions\n",
    );

    let created = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "create", "claude", "claude-local"],
    );
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(
        String::from_utf8(created.stdout)
            .unwrap()
            .contains("personal Section claude-local")
    );
    assert!(!repository.path().join("CLAUDE.local.md").exists());

    let agents = repository.path().join("AGENTS.md").canonicalize().unwrap();
    for (content, warns) in [
        ("# Local Claude instructions\n", true),
        ("@AGENTS.md\n", false),
    ] {
        fs::write(
            home.path().join(".mdmanager/sections/claude-local.md"),
            content,
        )
        .unwrap();
        let before = (files(home.path()), files(repository.path()));
        let plan = mdmanager_in(
            home.path(),
            repository.path(),
            &["local", "apply", "claude"],
        );
        assert!(!plan.status.success());
        assert!(String::from_utf8_lossy(&plan.stderr).contains("requires --yes"));
        assert_eq!((files(home.path()), files(repository.path())), before);
        let output = String::from_utf8(plan.stdout).unwrap();
        let warnings = output
            .lines()
            .filter(|line| line.starts_with("Warning:"))
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), usize::from(warns));
        if warns {
            assert!(warnings[0].contains(agents.to_str().unwrap()));
        }
    }
    fs::write(repository.path().join("CLAUDE.md"), "# Shared Claude\n").unwrap();
    fs::write(
        home.path().join(".mdmanager/sections/claude-local.md"),
        "# Local Claude instructions\n",
    )
    .unwrap();

    let applied = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "apply", "claude", "--yes"],
    );
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert_eq!(
        fs::read_to_string(repository.path().join("CLAUDE.local.md")).unwrap(),
        "# Local Claude instructions\n"
    );
    assert!(!repository.path().join("AGENTS.override.md").exists());

    let context = mdmanager_in(
        home.path(),
        repository.path(),
        &["context", "--runtime", "claude"],
    );
    assert!(context.status.success());
    let context = String::from_utf8(context.stdout).unwrap();
    assert!(context.contains("CLAUDE.md"));
    assert!(context.contains("CLAUDE.local.md"));

    for (content, warns) in [
        ("@AGENTS.md\n", false),
        ("# Local Claude instructions\n", true),
    ] {
        fs::write(
            home.path().join(".mdmanager/sections/claude-local.md"),
            content,
        )
        .unwrap();
        let applied = mdmanager_in(
            home.path(),
            repository.path(),
            &["local", "apply", "claude", "--yes"],
        );
        assert!(applied.status.success());
        let output = String::from_utf8(applied.stdout).unwrap();
        let warnings = output
            .lines()
            .filter(|line| line.starts_with("Warning:"))
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), usize::from(warns));
        if warns {
            assert!(warnings[0].contains(agents.to_str().unwrap()));
        }
        assert_eq!(
            fs::read_to_string(repository.path().join("CLAUDE.local.md")).unwrap(),
            content
        );
    }
}

#[test]
fn managed_local_apply_preserves_a_preexisting_ignore_rule() {
    let home = setup();
    let repository = TempDir::new().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repository.path())
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        repository.path().join(".gitignore"),
        "/AGENTS.override.md\n",
    )
    .unwrap();
    add_personal_section(home.path(), "local", "Local instructions", "# Local\n");
    assert!(
        mdmanager_in(
            home.path(),
            repository.path(),
            &["local", "create", "agents", "local"],
        )
        .status
        .success()
    );
    let exclude = repository.path().join(".git/info/exclude");
    let before = fs::read_to_string(&exclude).unwrap();

    let applied = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "apply", "agents", "--yes"],
    );

    assert!(applied.status.success());
    assert_eq!(fs::read_to_string(exclude).unwrap(), before);
    assert_eq!(
        fs::read_to_string(repository.path().join(".gitignore")).unwrap(),
        "/AGENTS.override.md\n"
    );
}

#[test]
fn pi_disable_adds_and_restores_its_exclusion() {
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
    fs::write(repository.path().join("AGENTS.md"), "# Shared\n").unwrap();
    let exclude = repository.path().join(".git/info/exclude");

    assert_pipe_refuses(home.path(), repository.path(), &["local", "disable", "pi"]);

    let disabled = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "disable", "pi", "--yes"],
    );

    assert!(
        disabled.status.success(),
        "{}",
        String::from_utf8_lossy(&disabled.stderr)
    );
    let plan = String::from_utf8(disabled.stdout).unwrap();
    let exclusion_plan = format!(
        "  /AGENTS.override.md in {}",
        exclude.canonicalize().unwrap().display()
    );
    assert_eq!(
        plan.lines().filter(|line| *line == exclusion_plan).count(),
        1
    );
    assert!(
        fs::read_to_string(&exclude)
            .unwrap()
            .lines()
            .any(|line| line == "/AGENTS.override.md")
    );

    assert_pipe_refuses(home.path(), repository.path(), &["local", "restore", "pi"]);

    assert!(
        mdmanager_in(
            home.path(),
            repository.path(),
            &["local", "restore", "pi", "--yes"],
        )
        .status
        .success()
    );
    assert!(!repository.path().join("AGENTS.override.md").exists());
    assert!(
        !fs::read_to_string(exclude)
            .unwrap()
            .lines()
            .any(|line| line == "/AGENTS.override.md")
    );
}

#[test]
fn claude_disable_preserves_source_and_restores_owned_settings() {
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
    let source = "# Shared Claude\n";
    fs::write(repository.path().join("CLAUDE.md"), source).unwrap();
    assert!(
        mdmanager_in(
            home.path(),
            repository.path(),
            &["project", "adopt", "claude", "--yes"],
        )
        .status
        .success()
    );

    let disabled = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "disable", "claude", "--yes"],
    );
    assert!(
        disabled.status.success(),
        "{}",
        String::from_utf8_lossy(&disabled.stderr)
    );
    let disabled_output = String::from_utf8(disabled.stdout).unwrap();
    let exclude = repository.path().join(".git/info/exclude");
    let exclusion_plan = format!(
        "  /.claude/settings.local.json in {}",
        exclude.canonicalize().unwrap().display()
    );
    assert_eq!(
        disabled_output
            .lines()
            .filter(|line| *line == exclusion_plan)
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(repository.path().join("CLAUDE.md")).unwrap(),
        source
    );
    let settings =
        fs::read_to_string(repository.path().join(".claude/settings.local.json")).unwrap();
    assert!(settings.contains("claudeMdExcludes"));
    assert!(
        settings.contains(
            &repository
                .path()
                .join("CLAUDE.md")
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        )
    );

    let restored = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "restore", "claude", "--yes"],
    );
    assert!(restored.status.success());
    assert!(
        !repository
            .path()
            .join(".claude/settings.local.json")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(repository.path().join("CLAUDE.md")).unwrap(),
        source
    );
    assert!(
        !fs::read_to_string(exclude)
            .unwrap()
            .lines()
            .any(|line| line == "/.claude/settings.local.json")
    );
}

#[cfg(unix)]
#[test]
fn claude_disable_preserves_matching_logical_pwd_and_rejects_mismatches() {
    for matching in [true, false] {
        let home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let repository = workspace.path().join("physical");
        let other = workspace.path().join("other");
        let alias = workspace.path().join("logical");
        fs::create_dir(&repository).unwrap();
        fs::create_dir(&other).unwrap();
        let repository = repository.canonicalize().unwrap();
        std::os::unix::fs::symlink(if matching { &repository } else { &other }, &alias).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repository)
                .status()
                .unwrap()
                .success()
        );
        fs::write(repository.join("CLAUDE.md"), "shared").unwrap();
        fs::write(other.join("CLAUDE.md"), "other").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
            .args(["local", "disable", "claude", "--yes"])
            .env("HOME", home.path())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("PWD", &alias)
            .current_dir(&repository)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let expected = if matching { &alias } else { &repository }.join("CLAUDE.md");
        let settings: serde_json::Value = serde_json::from_slice(
            &fs::read(repository.join(".claude/settings.local.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(settings["claudeMdExcludes"], serde_json::json!([expected]));
        let owned = files(home.path())
            .into_iter()
            .find(|(path, _)| path.file_name().unwrap() == "overlays.toml")
            .unwrap()
            .1;
        let owned: toml::Value = toml::from_str(std::str::from_utf8(&owned).unwrap()).unwrap();
        assert_eq!(
            owned["disables"]["claude"]["disabled_source"].as_str(),
            expected.to_str()
        );
        let context = Command::new(env!("CARGO_BIN_EXE_mdmanager"))
            .args(["context", "--runtime", "claude", "--json"])
            .env("HOME", home.path())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("PWD", &alias)
            .current_dir(&repository)
            .output()
            .unwrap();
        assert!(context.status.success(), "{context:?}");
        let context: serde_json::Value = serde_json::from_slice(&context.stdout).unwrap();
        assert!(
            context["sources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|source| source["status"] == "excluded"
                    && source["path"] == repository.join("CLAUDE.md").to_str().unwrap())
        );
        assert!(!other.join(".claude").exists());
    }
}

#[cfg(unix)]
#[test]
fn claude_disable_refuses_a_claude_symlink_to_agents() {
    use std::os::unix::fs::symlink;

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
    fs::write(repository.path().join("AGENTS.md"), "# Shared\n").unwrap();
    symlink("AGENTS.md", repository.path().join("CLAUDE.md")).unwrap();

    let disabled = mdmanager_in(
        home.path(),
        repository.path(),
        &["local", "disable", "claude", "--yes"],
    );

    assert!(!disabled.status.success());
    let error = String::from_utf8(disabled.stderr).unwrap();
    assert!(error.contains("CLAUDE.md"));
    assert!(error.contains("symlinked source"));
    assert_eq!(
        fs::read_to_string(repository.path().join("AGENTS.md")).unwrap(),
        "# Shared\n"
    );
    assert!(
        !repository
            .path()
            .join(".claude/settings.local.json")
            .exists()
    );
}

// Pipe tests cannot catch writes on default/decline/EOF or broken affirmative dispatch.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn terminal_confirmation_guards_project_local_and_global_writes() {
    let home = setup();
    let repository = TempDir::new().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repository.path())
            .status()
            .unwrap()
            .success()
    );
    fs::write(repository.path().join("draft.md"), "# Project\n").unwrap();
    add_personal_section(home.path(), "local", "Local", "# Personal\n");
    let exclude = repository.path().join(".git/info/exclude");
    let original_exclude = fs::read(&exclude).unwrap();

    let commands: &[&[&str]] = &[
        &["project", "create", "agents", "--from", "draft.md"],
        &["project", "apply", "agents"],
        &["local", "disable", "pi"],
        &["local", "restore", "pi"],
        &["local", "apply", "agents"],
        &["apply", "default"],
    ];
    for arguments in commands {
        if *arguments == ["local", "apply", "agents"] {
            let created = mdmanager_in(
                home.path(),
                repository.path(),
                &["local", "create", "agents", "local"],
            );
            assert!(created.status.success(), "{created:?}");
        }
        if *arguments == ["apply", "default"] {
            // An external target would require force through pipes; review can authorize it.
            fs::create_dir_all(home.path().join(".claude")).unwrap();
            fs::write(home.path().join(".claude/CLAUDE.md"), "older external\n").unwrap();
            assert!(
                mdmanager(home.path(), &["apply", "default", "--yes", "--force"])
                    .status
                    .success()
            );
            fs::write(home.path().join(".claude/CLAUDE.md"), "external\n").unwrap();
        }
        let before = (files(home.path()), files(repository.path()));
        for answer in [b"\n".as_slice(), b"n\n", b"\x04"] {
            let mut terminal = pty::Pty::spawn(home.path(), repository.path(), arguments);
            terminal.wait_for_prompt();
            assert_eq!((files(home.path()), files(repository.path())), before);
            // Canonical terminal VEOF on an empty input line makes read_line return EOF.
            terminal.answer(answer);
            let (status, output) = terminal.finish();
            assert_eq!(status.code(), Some(1), "{arguments:?}: {output}");
            assert_eq!(
                (files(home.path()), files(repository.path())),
                before,
                "{arguments:?}, answer {answer:?}: {output}"
            );
        }
        let mut terminal = pty::Pty::spawn(home.path(), repository.path(), arguments);
        terminal.wait_for_prompt();
        terminal.answer(b"yes\n");
        let (status, output) = terminal.finish();
        assert!(status.success(), "{arguments:?}: {output}");
        assert_ne!((files(home.path()), files(repository.path())), before);
        match *arguments {
            ["project", "create", ..] => {
                assert_eq!(
                    fs::read(repository.path().join(".mdmanager/sections/agents.md")).unwrap(),
                    b"# Project\n"
                );
                assert!(repository.path().join(".mdmanager/project.toml").is_file());
                assert!(!repository.path().join("AGENTS.md").exists());
            }
            ["project", "apply", ..] => {
                assert_eq!(
                    fs::read(repository.path().join("AGENTS.md")).unwrap(),
                    b"# Project\n"
                );
            }
            ["local", "disable", ..] => {
                assert_eq!(
                    fs::read(repository.path().join("AGENTS.override.md")).unwrap(),
                    b""
                );
                assert!(
                    fs::read_to_string(&exclude)
                        .unwrap()
                        .contains("/AGENTS.override.md")
                );
            }
            ["local", "restore", ..] => {
                assert!(!repository.path().join("AGENTS.override.md").exists());
                assert_eq!(fs::read(&exclude).unwrap(), original_exclude);
            }
            ["local", "apply", ..] => {
                assert_eq!(
                    fs::read(repository.path().join("AGENTS.override.md")).unwrap(),
                    b"# Personal\n"
                );
                assert!(
                    fs::read_to_string(&exclude)
                        .unwrap()
                        .contains("/AGENTS.override.md")
                );
                let status = mdmanager_in(home.path(), repository.path(), &["local", "status"]);
                assert!(status.status.success(), "{status:?}");
            }
            ["apply", ..] => {
                assert_eq!(
                    fs::read(home.path().join(".mdmanager/backups/claude.bak")).unwrap(),
                    b"older external\n"
                );
                assert_eq!(
                    fs::read(home.path().join(".mdmanager/backups/claude.1.bak")).unwrap(),
                    b"external\n"
                );
                assert!(mdmanager(home.path(), &["status"]).status.success());
            }
            _ => unreachable!(),
        }
    }
}

// A helper-level reviewed apply test misses a CLI that re-inspects after approval.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn terminal_apply_rejects_edits_after_review_but_accepts_edits_before_review() {
    for project in [false, true] {
        let home = setup();
        let repository = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );
        let (target, arguments) = if project {
            fs::write(repository.path().join("AGENTS.md"), "# Original\n").unwrap();
            let adopted = mdmanager_in(
                home.path(),
                repository.path(),
                &["project", "adopt", "agents", "--yes"],
            );
            assert!(adopted.status.success(), "{adopted:?}");
            (
                repository.path().join("AGENTS.md"),
                vec!["project", "apply", "agents"],
            )
        } else {
            assert!(
                mdmanager(home.path(), &["apply", "default", "--yes"])
                    .status
                    .success()
            );
            (
                home.path().join(".claude/CLAUDE.md"),
                vec!["apply", "default"],
            )
        };
        let expected = fs::read(&target).unwrap();
        fs::write(&target, "edit before review\n").unwrap();
        let before_prompt = (files(home.path()), files(repository.path()));
        let mut terminal = pty::Pty::spawn(home.path(), repository.path(), &arguments);
        terminal.wait_for_prompt();
        assert_eq!(
            (files(home.path()), files(repository.path())),
            before_prompt
        );
        fs::write(&target, "edit during review\n").unwrap();
        let after_edit = (files(home.path()), files(repository.path()));
        terminal.answer(b"y\n");
        let (status, output) = terminal.finish();
        assert!(!status.success(), "{output}");
        assert!(output.contains("changed after review"), "{output}");
        assert_eq!((files(home.path()), files(repository.path())), after_edit);

        // The same edit is acceptable when it is part of the displayed review.
        let mut terminal = pty::Pty::spawn(home.path(), repository.path(), &arguments);
        terminal.wait_for_prompt();
        terminal.answer(b"y\n");
        let (status, output) = terminal.finish();
        assert!(status.success(), "{output}");
        assert_eq!(fs::read(&target).unwrap(), expected);
        if project {
            assert!(!repository.path().join(".mdmanager/backups").exists());
        } else {
            assert_eq!(
                fs::read(home.path().join(".mdmanager/backups/claude.bak")).unwrap(),
                b"edit during review\n"
            );
            assert!(mdmanager(home.path(), &["status"]).status.success());
        }
    }
}

// A Global file mdmanager wrote stays reported after its target leaves the catalog or the
// active Profile, until the user deletes it or releases its record; mdmanager deletes nothing.
#[test]
fn retired_global_files_are_reported_until_released_or_deleted() {
    let home = setup();
    let codex = home.path().join(".codex/AGENTS.md");
    let state = home.path().join(".mdmanager/state/state.toml");
    let manifest_path = home.path().join(".mdmanager/mdmanager.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    let stdout = |output: &Output| String::from_utf8_lossy(&output.stdout).into_owned();
    let retired_line = |output: &str, status: &str| {
        output.lines().any(|line| {
            line.starts_with("Agents")
                && line.contains(status)
                && line.contains(&codex.display().to_string())
        })
    };
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );
    let written = fs::read(&codex).unwrap();

    // The agents target leaves the catalog while a Section edit makes the apply write state.
    let without_agents = manifest
        .replace(
            "[targets.agents]\npath = \"~/.codex/AGENTS.md\"\ntitle = \"Global Agents\"\n",
            "",
        )
        .replace("agents = [\"common\"]\n", "")
        .replace("agents = [\"common\", \"web\"]\n", "");
    fs::write(&manifest_path, &without_agents).unwrap();
    fs::write(
        home.path().join(".mdmanager/sections/common.md"),
        "### Common\n\nEdited\n",
    )
    .unwrap();
    let applied = mdmanager(home.path(), &["apply", "--yes"]);
    assert!(applied.status.success(), "{applied:?}");
    assert!(retired_line(&stdout(&applied), "unchanged"));
    assert_eq!(fs::read(&codex).unwrap(), written);

    for command in ["status", "doctor"] {
        let output = mdmanager(home.path(), &[command]);
        assert!(!output.status.success(), "{command}");
        assert!(retired_line(&stdout(&output), "unchanged"), "{command}");
        assert!(
            stdout(&output).contains("mdmanager release PATH"),
            "{command}"
        );
    }

    fs::write(&codex, "user edit\n").unwrap();
    assert!(retired_line(
        &stdout(&mdmanager(home.path(), &["status"])),
        "changed"
    ));
    let codex_arg = codex.display().to_string();
    let refused = mdmanager(home.path(), &["release", &codex_arg]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires --yes"));
    let claude_arg = home.path().join(".claude/CLAUDE.md").display().to_string();
    assert!(
        !mdmanager(home.path(), &["release", &claude_arg, "--yes"])
            .status
            .success()
    );
    let released = mdmanager(home.path(), &["release", &codex_arg, "--yes"]);
    assert!(released.status.success(), "{released:?}");
    assert!(mdmanager(home.path(), &["status"]).status.success());
    assert_eq!(fs::read_to_string(&codex).unwrap(), "user edit\n");

    // Activating a Profile without the target keeps its record; a deleted file clears it.
    fs::write(
        &manifest_path,
        format!("{manifest}\n[profiles.solo]\nclaude = [\"common\"]\n"),
    )
    .unwrap();
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes", "--force"])
            .status
            .success()
    );
    let switched = mdmanager(home.path(), &["apply", "solo", "--yes"]);
    assert!(switched.status.success(), "{switched:?}");
    assert!(retired_line(&stdout(&switched), "unchanged"));
    assert!(
        fs::read_to_string(&state)
            .unwrap()
            .contains("[targets.agents]")
    );
    fs::remove_file(&codex).unwrap();
    assert!(retired_line(
        &stdout(&mdmanager(home.path(), &["status"])),
        "missing"
    ));
    let cleared = mdmanager(home.path(), &["apply"]);
    assert!(cleared.status.success(), "{cleared:?}");
    assert!(stdout(&cleared).contains("file is gone"));
    assert!(
        !fs::read_to_string(&state)
            .unwrap()
            .contains("[targets.agents]")
    );
    assert!(mdmanager(home.path(), &["status"]).status.success());
}

// Reusing a target ID for another path, removing the active Profile or removing every target
// keeps each recorded file in view; doctor never replaces state it cannot read.
#[test]
fn retired_global_files_survive_target_reuse_and_removed_profiles() {
    let home = setup();
    let old_codex = home.path().join(".codex/AGENTS.md");
    let new_codex = home.path().join(".config/codex/AGENTS.md");
    let claude = home.path().join(".claude/CLAUDE.md");
    let state = home.path().join(".mdmanager/state/state.toml");
    let manifest_path = home.path().join(".mdmanager/mdmanager.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    let sections = &manifest[..manifest.find("[targets.claude]").unwrap()];
    let stdout = |output: &Output| String::from_utf8_lossy(&output.stdout).into_owned();
    let lists = |output: &str, path: &Path, status: &str| {
        output
            .lines()
            .any(|line| line.contains(&path.display().to_string()) && line.contains(status))
    };
    assert!(
        mdmanager(home.path(), &["apply", "default", "--yes"])
            .status
            .success()
    );

    // agents leaves the catalog, then its ID returns for another path.
    let claude_only = format!(
        "{sections}[targets.claude]\npath = \"~/.claude/CLAUDE.md\"\ntitle = \"Global Claude\"\n\n[profiles.default]\nclaude = [\"common\"]\n\n[profiles.work]\nclaude = [\"common\"]\n"
    );
    fs::write(&manifest_path, &claude_only).unwrap();
    assert!(mdmanager(home.path(), &["apply", "--yes"]).status.success());
    fs::write(
        &manifest_path,
        manifest.replace("~/.codex/AGENTS.md", "~/.config/codex/AGENTS.md"),
    )
    .unwrap();
    let reused = mdmanager(home.path(), &["apply", "--yes"]);
    assert!(reused.status.success(), "{reused:?}");
    let status = mdmanager(home.path(), &["status"]);
    assert!(!status.status.success());
    assert!(
        lists(&stdout(&status), &old_codex, "unchanged"),
        "{status:?}"
    );

    // The active Profile and the agents target are removed; work remains.
    fs::write(
        &manifest_path,
        format!(
            "{sections}[targets.claude]\npath = \"~/.claude/CLAUDE.md\"\ntitle = \"Global Claude\"\n\n[profiles.work]\nclaude = [\"common\"]\n"
        ),
    )
    .unwrap();
    for arguments in [&["status"][..], &["doctor"], &["apply"]] {
        let output = mdmanager(home.path(), arguments);
        assert!(!output.status.success(), "{arguments:?}");
        let output = stdout(&output);
        assert!(
            lists(&output, &old_codex, "unchanged"),
            "{arguments:?}: {output}"
        );
        assert!(
            lists(&output, &new_codex, "unchanged"),
            "{arguments:?}: {output}"
        );
    }
    let old_arg = old_codex.display().to_string();
    let released = mdmanager(home.path(), &["release", &old_arg, "--yes"]);
    assert!(released.status.success(), "{released:?}");
    assert!(old_codex.exists());

    // Every target and Profile is removed: apply still settles the record of a deleted file.
    fs::write(&manifest_path, sections).unwrap();
    for command in ["status", "doctor"] {
        let output = mdmanager(home.path(), &[command]);
        assert!(!output.status.success(), "{command}");
        assert!(
            lists(&stdout(&output), &new_codex, "unchanged"),
            "{command}"
        );
    }
    fs::remove_file(&new_codex).unwrap();
    let settled = mdmanager(home.path(), &["apply"]);
    assert!(settled.status.success(), "{settled:?}");
    assert!(stdout(&settled).contains("file is gone"));
    let status = mdmanager(home.path(), &["status"]);
    assert!(!lists(&stdout(&status), &new_codex, ""));
    assert!(lists(&stdout(&status), &claude, "unchanged"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let before = fs::read(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o000)).unwrap();
        let doctor = mdmanager(home.path(), &["doctor"]);
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!doctor.status.success());
        assert!(stdout(&doctor).contains("unreadable"), "{doctor:?}");
        assert_eq!(fs::read(&state).unwrap(), before);
    }
}
