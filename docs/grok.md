# Grok context

`mdmanager context --runtime grok` reports the instruction Markdown Grok Build loads. The model
follows Grok Build 2.0.9: its bundled guides plus observed `grok inspect --json` rows and captured
prompts. Context reads the files itself and never runs `grok`. A later Grok release can change
this behavior.

```sh
mdmanager context --runtime grok
```

## What loads

Grok loads every instruction file it finds. It never picks one file per directory.

Home sources load in this order:

1. `$GROK_HOME` (default `~/.grok`), then `~/.claude`, then `~/.cursor`. From each root, Grok
   loads the named files (`AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`, `AGENT.md`, and the
   `Agents.md` and `Claude.md` spellings), then `.claude/CLAUDE.md` and `.claude/CLAUDE.local.md`,
   then `rules/*.md`.
2. Every entry in `[paths] extra_rule_dirs` in `$GROK_HOME/config.toml`, which must be absolute or
   start with `~/`. Grok loads the top-level `*.md` files in each one, regardless of folder trust,
   `.gitignore`, or compatibility cells, even when the directory is inside a repository.

Project sources come from each directory between the Git root and the launch directory. Outside a
repository, or when the Git root is your home folder, only the launch directory counts. Each
directory contributes, in order: `.cursorrules` (at the root only), the named files,
`.claude/CLAUDE*.md`, and then the `*.md` files directly inside `.grok/rules`, `.claude/rules` and
`.cursor/rules`.

- Grok reads only top-level `*.md` rule files. It never reads `.mdc` files or subdirectories.
- Grok ignores rule frontmatter, so it always applies every rule. A Claude rule limited by
  `paths:` or a Cursor rule limited by `globs:` loads in every session.
- Grok has no size cap and does not expand `@` imports. It does not read `AGENTS.override.md`.
- A file reached by two paths, through a symlink or a case-insensitive alias, loads once. Context
  lists the second path as excluded because it is the same file. Identical text under two names
  loads twice.
- Grok does not load instruction files below the launch directory at startup, and Context does not
  scan for them.

## Prompt order

Grok sends all instructions in one rules block. Every project file comes first, labeled with its
path as an always-applied workspace rule. Every home source follows, without a path, as a user rule
the model follows if appropriate. Context lists sources in this prompt order. Grok's own
`grok inspect` and guides list home sources first. That discovery order does not reach the prompt.

## Gating

- **Folder trust.** Project files load only when `$GROK_HOME/trusted_folders.toml` trusts the
  workspace root. Trusting a main checkout also trusts its linked worktrees. Trusting a parent
  folder does not trust a repository inside it. Your home folder and the filesystem root count as
  trusted. `GROK_FOLDER_TRUST=0` or `[folder_trust] enabled = false` turns the gate off. Home
  sources load in every folder. Context lists the project files of an untrusted folder as excluded.
- **`.gitignore`.** Grok skips project files that the repository's root `.gitignore` ignores.
  It does not honour `.gitignore` files in subdirectories, `.git/info/exclude`, or
  `core.excludesFile`, so a `CLAUDE.local.md` hidden only through `.git/info/exclude` still
  reaches Grok. Grok matches each spelling it searches for on its own. On a case-insensitive disk a
  pattern for `Agents.md` alone does not skip `AGENTS.md`, because the later `AGENTS.md` spelling
  still finds it; only a pattern that matches every spelling skips the file.
- **Symlinks.** Grok skips a project symlink whose target is outside the workspace root. It follows
  home symlinks to any location.
- **Home routes.** A file that a gate keeps out as a project file still loads when a home source
  also reaches it, such as an `extra_rule_dirs` entry inside the repository or a `GROK_HOME` there.
- **Invalid `config.toml`.** While `$GROK_HOME/config.toml` cannot be parsed, Grok turns every
  compatibility cell off unless its environment variable turns it on, and ignores
  `extra_rule_dirs`. Context reports the parse error and lists the removed files with that
  reason.

## Turn off another runtime's files

Compatibility cells in `$GROK_HOME/config.toml` decide which Claude and Cursor files Grok reads.
Every cell is on by default. An environment variable overrides the TOML value: `0`, `false`, `no`
or `off` turns the cell off, and `1`, `true`, `yes` or `on` turns it on. Context lists each file a
cell removes as excluded and names the cell.

| Cell | Environment variable | Files it removes |
| --- | --- | --- |
| `[compat.claude] agents = false` | `GROK_CLAUDE_AGENTS_ENABLED=0` | `~/.claude` named files and `.claude/CLAUDE*.md` in home roots and projects |
| `[compat.claude] rules = false` | `GROK_CLAUDE_RULES_ENABLED=0` | `~/.claude/rules` and project `.claude/rules` |
| `[compat.cursor] agents = false` | `GROK_CURSOR_AGENTS_ENABLED=0` | `~/.cursor` named files and `~/.cursor/.claude/CLAUDE*.md` |
| `[compat.cursor] rules = false` | `GROK_CURSOR_RULES_ENABLED=0` | `~/.cursor/rules`, project `.cursor/rules`, and `.cursorrules` |

No cell removes a project's root `CLAUDE.md`, `CLAUDE.local.md` or `AGENTS.md`, or the named files
in `$GROK_HOME`. mdmanager never edits Grok configuration. Ask your coding agent to set a cell,
then confirm the result with `mdmanager context --runtime grok`.

## Duplicate instructions

Context warns when the same instructions reach Grok twice, with one warning per group of files.
It names the files that have identical text, that contain the same Personal Sections from your
Global catalog or Project Sections from the repository, or that share a paragraph. It compares the
text Grok sends, so rule frontmatter does not count. Two common causes:

- The Claude Global target `~/.claude/CLAUDE.md` loads alongside a Grok home file that carries the
  same Sections. Turn off `[compat.claude] agents`, or keep Grok from getting a second copy.
- A project's root `AGENTS.md` and root `CLAUDE.md` both load. Keep only Claude-specific Sections
  in `CLAUDE.md`, plus an `@AGENTS.md` line. Grok sends that line as plain text and loads
  `AGENTS.md` once.

## Managed files

- mdmanager has no Grok Global target. While `compat.claude.agents` is on, Grok reads the Claude
  Global target `~/.claude/CLAUDE.md`. It reads neither `~/.codex/AGENTS.md` nor the Cursor rule
  `~/.cursor/rules/mdmanager.mdc`.
- Grok loads both Project Instruction files, root `AGENTS.md` and root `CLAUDE.md`.
- The Local file `CLAUDE.local.md` reaches Grok as well as Claude. Grok has nothing like
  `AGENTS.override.md`.

Context does not read a project's `.grok/config.toml`, managed Grok configuration, or
`requirements.toml`. Hooks, skills, text passed with `--rules`, and system prompts are outside its
scope.
