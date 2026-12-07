# Antigravity context

`mdmanager context --runtime antigravity` reports the instruction Markdown that an Antigravity
session loads. The model follows the prompt that the Antigravity CLI `agy` 1.5.25 sent in offline
captures. Context reads the files itself and never runs `agy`. The Antigravity IDE and the
Antigravity 2.0 App are documented to read the same files, but their behavior was not observed;
statements about them below are marked as documented. A later release can change any of this.

```sh
mdmanager context --runtime antigravity
```

## What loads

Antigravity sends its rules in one `<user_rules>` block. Context lists the sources in that order:

1. **`user_global` files**: `~/.gemini/AGENTS.md`, `~/.gemini/GEMINI.md`,
   `~/.gemini/config/AGENTS.md` and `~/.gemini/config/GEMINI.md`, in that order. The IDE's rules
   page omits the two `config/` files while another page lists them for every surface
   (documented, contradictory).
2. **Plugin rules** from every enabled plugin, home and workspace mixed, sorted by path.
3. **Every other rule**, sorted by folder depth, then path. Home rules in `~/.gemini/config/rules`
   sort among project rules by depth.
4. **Conditional rules** (`model_decision`): only their path and description reach the prompt.
   Context lists them under LOADS WHEN RELEVANT.

Project sources come from each folder between the Git root and the launch directory. The Git root
is the nearest folder holding `.git`, as a directory or a linked worktree's file. Outside a
repository only the launch directory counts. Nothing below the launch directory loads. Each folder
contributes:

- `AGENTS.md` and `GEMINI.md`, both when both exist;
- in each of `.agent`, `.agents`, `_agent` and `_agents`: `AGENTS.md`, `GEMINI.md`, the `*.md`
  files directly in `rules/`, the files a `rules.json` lists, and plugins.

A repository-root `.gemini/config.json` with `personal_customization_dir` adds one more folder read
the same way, plugins included; `{user}` stands for `$USER`. Home rules come from
`~/.gemini/config/rules/*.md` and `~/.gemini/config/rules.json`.

Antigravity reads no other runtime's files: not `CLAUDE.md`, `CLAUDE.local.md`,
`AGENTS.override.md`, `~/.claude`, `~/.codex` or `.cursor/rules`. `.gitignore` removes nothing.

## Rule triggers

`AGENTS.md` and `GEMINI.md` load whole, frontmatter included, wherever they are found, also inside
a `rules/` folder or a plugin's `rules/`. Every other rule file needs frontmatter with a `trigger`:

| `trigger` | Context shows |
| --- | --- |
| `always_on` | loads at startup, frontmatter stripped |
| `model_decision` | when relevant, with its `description` |
| `glob` | on demand. Documented to load when the agent works with matching files; `agy` 1.5.25 never inlined one. |
| `manual` | on demand. Documented to load when @-mentioned in the IDE or App; the CLI has no rule mentions. |
| missing, misspelled (`alwaysOn`) or no frontmatter | excluded with the reason; Antigravity drops it silently |

The frontmatter is YAML: comments, quoted keys and folded (`>`) descriptions read as YAML reads
them, and a key written twice makes the header invalid, so the rule is dropped. Rule files are the
`*.md` files directly in a `rules/` folder; the extension is case-sensitive and subfolders are not
read. A file that sends no text, such as an empty `GEMINI.md` or a rule with nothing after its
frontmatter, does not load and shows as empty; a file of whitespace still loads.

## `rules.json` and `plugins.json`

A manifest has `entries` and `inherits`, each a list of `{path, include_only, exclude}`.

- A folder entry lists the `.md` files directly inside it, or the plugin folders inside it. A file
  or plugin entry lists itself, if a `.md` file or a plugin, and only when its own filters keep its
  name.
- `include_only` and `exclude` take exact item names, with or without `.md`. `include_only` may
  name a nested item (`deep/z`). Globs and regular expressions match nothing.
- `inherits` merges another manifest's entries and then applies its own filters.
- A project manifest resolves a relative path against the folder that holds the dot directory,
  then the Git root; one in the personal folder resolves against the Git root only. `.` and `..`
  are removed before the path is used, so `shared/../other/b.md` loads as `other/b.md`. Entries
  that leave the repository are skipped with a warning.
- The home manifests resolve against `~/.gemini/config` and may point anywhere. A path starting
  with `~` resolves to nothing.

## Plugins

A plugin is a folder with `plugin.json`, `.antigravity-plugin/plugin.json` or
`.gemini-plugin/plugin.json`. Antigravity finds plugins in `plugins/` in each dot directory on the
walk (workspace plugins), in `~/.gemini/config/plugins/` (home plugins), and through each
`plugins.json`. A plugin's rules are its `rules/*.md` and the files its root `rules.json` lists.

- **Enabled.** `~/.gemini/config/config.json` `plugins.<folder name>.enabled` decides. Without an
  entry, `"disabled": true` in the plugin's manifest turns it off.
- **Same name.** Plugins share a name when their manifests' `name` match, or their folder names
  without one. Only one loads per name: the first workspace plugin in path order, else the first
  home plugin. Context lists the others' rules as excluded, "shadowed by" the winner.
- A folder without a manifest loads nothing; Context lists its rules as excluded.

## A file reached twice

Antigravity loads a file once per resolved path, in two separate sets:

- the four `user_global` files among themselves;
- every other rule, plugin rules included.

The first path found names the file, and Context lists the later paths as "same file as …". That
order is project `rules/` and `rules.json` files from the Git root down, then home rules, then
`GEMINI.md` before `AGENTS.md` from the launch directory up, then plugin rules. Antigravity keeps
the first path even when its trigger drops the file, so a trigger-less rule linked to `AGENTS.md`
removes both. A file a plugin also reaches appears in the plugin block. A plugin folder reached
twice works the same way: a route held back by folder trust or leaving the Git root leaves the
folder, and its name, to a later route. A `user_global` file that is also reached as a rule loads
twice. Two different files with the same text both load; hard links count as two files.

## Folder trust

An interactive session holds back every workspace source, plugins included, until
`trustedWorkspaces` in `~/.gemini/antigravity-cli/settings.json` lists the exact launch directory.
Trusting a parent folder does not count. Context lists held-back sources as excluded and warns.
With them held back, a home plugin can win a name that a workspace plugin would take. `agy -p`
ignores trust and loads every workspace source anyway, so for a headless run read held-back
sources as loading.

## Limits and warnings

- **Per-file cap.** Antigravity inlines at most 24,000 bytes of a file, counted after a rule's
  frontmatter, and cuts the rest at a line boundary. Context marks the file truncated and warns.
- **Rules budget.** Past about 20,000 tokens, Antigravity lists the largest files as path pointers
  instead of inlining them, `~/.gemini` files first. Context warns when its estimate (4 bytes per
  token) exceeds the budget. It does not predict which files Antigravity demotes.
- **Leaving the Git root.** Project rule files, workspace plugins and their rule files, rule
  folders and manifest entries that resolve outside the Git root are skipped. A skipped workspace
  plugin does not shadow a home plugin of the same name. Context excludes them and warns.
  Standalone `AGENTS.md`/`GEMINI.md` and home files may link anywhere.
- **Per-session flags.** `--add-dir`, `--project` and the hidden `--gemini_dir` change what a
  session loads. Context cannot see them. Multi-folder IDE and App workspaces add folders the same
  way (documented).
- **Includes.** `@[label](path)` inlines another file one level deep. Context does not expand
  includes; a bare `@path` is only rewritten to an absolute path.
- **Not reported:** Antigravity hooks, skills, duplicate-instruction warnings and a plugin
  inventory beyond plugin rules.
- **Reload.** The TUI reloads when a file on the walk, a rule folder, a manifest, settings or any
  plugin's manifest changes, registered plugins included. A new file in a folder that only a
  manifest names (an entry folder or a registered plugin's `rules/`), or in a
  `personal_customization_dir`, shows up once something else triggers a reload. The TUI overview
  lists no Antigravity files under Global instructions.

mdmanager reports Antigravity plugins, `rules.json`, `plugins.json`, `config.json`,
`trustedWorkspaces` and settings, and never edits them. Ask your coding agent to change them, then
confirm the result with `mdmanager context --runtime antigravity`.
