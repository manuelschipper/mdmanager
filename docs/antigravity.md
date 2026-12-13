# Antigravity

Antigravity covers the `agy` CLI, the Antigravity IDE and the Antigravity 2.0 App. They share one
instruction chain under `~/.gemini/config`. The behavior below was observed in `agy` 1.5.25 through
its captured prompts; IDE and App behavior is documented by Google, not observed, and marked as
documented. A later release can change any of this.

`mdmanager context --runtime antigravity` reports the instruction Markdown an Antigravity session
loads, in the order of its prompt, then the hooks it runs and the plugins it uses. Context reads
the files itself and never runs `agy`.

```sh
mdmanager context --runtime antigravity
```

## Managed files

### Global target

`mdmanager init antigravity` configures the Global target `antigravity`, the rule
`~/.gemini/config/rules/mdmanager.md`. `agy` loads it in every folder, and the IDE and App document
the same location. No other runtime mdmanager supports reads it, and Gemini CLI does not read
`~/.gemini/config`. No environment variable moves `~/.gemini`; `agy`'s hidden `--gemini_dir` flag
does, per session, and the target does not follow it.

- **Frontmatter.** The target renders `trigger: always_on` frontmatter before its title, because
  Antigravity silently drops a rule whose frontmatter sets no valid trigger. The frontmatter does
  not reach the prompt. Any `.md` file directly in `~/.gemini/config/rules` other than `AGENTS.md`
  and `GEMINI.md` can be a Global target and renders the same way. Files in subdirectories, `.mdc`
  files and other extensions are not loaded and are refused.
- **Size.** `agy` cuts a rule past 24,000 bytes after its frontmatter, on a line boundary, and
  drops the rest. `mdmanager apply` and `mdmanager status` warn when the rendered target is larger.
- **Budget.** Past a 20,000-token budget for all rules, Antigravity replaces whole rules with path
  pointers, `~/.gemini` entries first. `apply` and `status` do not estimate this; Context does
  (see [Limits and warnings](#limits-and-warnings)).
- **Shared files.** A project rule or plugin rule that is a link to the same file loads once with
  it. Identical text under another file name loads twice.

These paths are refused as Global targets, with `~/.gemini/config/rules/mdmanager.md` as the path
to use:

- `~/.gemini/GEMINI.md` is also Gemini CLI's global file, and Gemini CLI's memory feature writes to
  it.
- `~/.gemini/AGENTS.md`, `~/.gemini/config/AGENTS.md` and `~/.gemini/config/GEMINI.md` load as
  unlabeled `user_global` files. Antigravity demotes them first when rules exceed its budget, and
  never treats them as the same file as a rule that links to them, so such a pair loads twice. The
  IDE documentation also leaves out the two `config` files.
- `~/.gemini/config/rules/AGENTS.md` and `~/.gemini/config/rules/GEMINI.md` load in `agy` as
  standalone files without a trigger, but the IDE and App documentation require a trigger for every
  file in `rules`, and a trigger header would reach `agy`'s prompt as text.

These names are matched case-insensitively below home, because a case-insensitive disk resolves
spellings such as `~/.GEMINI/AGENTS.md` to the same file.

mdmanager never writes Antigravity's `rules.json`, `plugins.json`, `config.json`, plugins, hooks,
settings or folder trust.

### Project targets

Antigravity needs no Project target of its own. It loads the root `AGENTS.md` of the existing
`agents` target, and `GEMINI.md` beside it when both exist. It never reads `CLAUDE.md`, so a
Project `CLAUDE.md` that imports `@AGENTS.md` adds nothing for Antigravity, and Antigravity would
not expand a Claude-style `@AGENTS.md` anyway. It reads no Local file: neither `CLAUDE.local.md`,
`AGENTS.override.md` nor `GEMINI.local.md`.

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

## Duplicate instructions

Antigravity never compares text, so Context warns when the same instructions reach a session twice
(see [duplicate instructions](context.md#duplicate-instructions)). It compares what loads at
startup: the `user_global` files, `always_on` rules, and `AGENTS.md`/`GEMINI.md` wherever Antigravity
reads them, from home, the walk and enabled plugins that are not shadowed, leaving out sources held
back by folder trust. Each file is compared as agy sends it: with its includes expanded and then
cut at 24,000 bytes (see [Includes](#includes)). A `model_decision` rule contributes only the
description the prompt lists, so two rules with the same description are duplicates. `glob` and
`manual` rules, bodies of `model_decision` rules, rules without a valid trigger and a plugin's
root Markdown never load at startup and are not compared. A file reached twice that Antigravity
loads once (see above) is not a duplicate; a hard link or a `user_global` file linked from a rule
is.

Common cases and their fixes:

- `GEMINI.md` and `AGENTS.md` with the same content, at one level or two: remove one.
- The same Sections in several home files, such as `~/.gemini/GEMINI.md` and the Global target:
  compose them into only one.
- A plugin rule repeating another file. The warning names the plugin. For a plugin in
  `~/.gemini/config/plugins/`, it also names where the text came from: the `source` that
  `agy plugin import` recorded for that folder in `~/.gemini/config/import_manifest.json`
  (`claude-code`, `gemini-cli`), or the file the `migrate-agent-settings` skill copies to
  `rules/claude.md`, `rules/codex.md` or `rules/gemini.md`. Only such a plugin gets
  `agy plugin disable <folder>` as a fix: the command takes the folder name and finds no workspace
  or `plugins.json` plugin, so for those remove the rule instead. A migrated copy is edited text,
  so it may share only some Sections or paragraphs.
- An include repeating a loaded file, the same file included twice, or an include of another
  runtime's file, such as `@[claude](~/.claude/CLAUDE.md)`, repeating what an Antigravity file
  carries. The warning names the including file, the line of each include the repeated text came
  through, and the included file's owner, such as Claude's user instructions or the Global target
  that writes it. Drop the include or the copy.

### Includes

`@[label](path)` inlines another file where it appears. `path` is absolute, starts with `~/` for
the home folder, or is relative to the including file. The included file's frontmatter is
dropped, and includes inside it stay as written, so includes go one level deep. A missing file
leaves the directive as written. A bare `@path` is not an include. agy cuts a file at 24,000
bytes after expanding its includes, so a large include can push the rest of the file, and the end
of the include, out of the prompt. Context expands includes only to compare text: it does not list
included files as sources, and a source's partial state counts only its own text. An include
written mid-line is untested; Context expands every directive.

## Folder trust

An interactive session holds back every workspace source, plugins included, until
`trustedWorkspaces` in `~/.gemini/antigravity-cli/settings.json` lists the exact launch directory.
Trusting a parent folder does not count. Context lists held-back sources as excluded and warns.
With them held back, a home plugin can win a name that a workspace plugin would take. `agy -p`
ignores trust and loads every workspace source anyway, so for a headless run read held-back
sources as loading.

## Hooks

`mdmanager hooks` and Context report Antigravity's hooks by hook name, with the statuses and
problem sentences [Hooks](hooks.md) describes. This section gives Antigravity's rules behind them.
Each copy's note gives its place in the run order and the folder it runs in, which is the folder
holding its `hooks.json`. mdmanager never edits, deploys or turns off hooks.

Antigravity runs hooks from:

1. `~/.gemini/config/hooks.json`.
2. `hooks.json` in each of `.agent`, `.agents`, `_agent` and `_agents` on the walk, from the Git
   root down to the launch directory, and in the `personal_customization_dir`. These are
   workspace hooks: an interactive session holds them back like other workspace sources (see
   Folder trust), so they are `held back` and their problem sentence says "interactive
   Antigravity"; `agy -p` runs them.
3. The root `hooks.json` of each enabled plugin that no same-named plugin shadows. Hooks of plugins
   that are off or shadowed are `off`.

It merges every named hook from every file and runs each event's hooks sorted by hook name; copies
of one name ran workspace, then user, then plugin. It never merges copies: a command listed twice,
or in several files, runs once per copy, so its hooks are `runs N×`. JSON keys match ignoring case.

`~/.gemini/hooks.json` and the legacy `~/.gemini/antigravity-cli/hooks.json`, which `agy`'s
`/hooks` lists but `agy` never runs (whether the IDE or App runs `~/.gemini/hooks.json` is
undocumented), and a plugin's `hooks/hooks.json` `never fire`. They count toward a hook's status
only when it has no other copy. A hook with `"enabled": false` is `off`.

What else keeps a hook from running:

- **A dropped file: `dropped`.** Antigravity silently drops every hook in a file it cannot parse:
  invalid JSON, a field of the wrong type, a hook `type` other than `command`, a handler without a
  `command`, or a matcher group under a flat event (`SessionStart`, `PreInvocation`,
  `PostInvocation`, `Stop`). The hooks keep their names when the file is still JSON; otherwise the
  row is named after the file.
- **A list of the wrong shape: `never fires`.** A flat entry under `PreToolUse` or `PostToolUse`
  parses but never runs: tool events take `{"matcher": ..., "hooks": [...]}` groups.
- **A matcher that misses tools: `never fires` or `partly`.** A matcher is a whole-name,
  case-sensitive regular expression over `agy`'s tool names (`read_file`, `edit_file`,
  `write_file`, `run_command`, …), and `""` or `*` match every tool. Claude's `Read` or `Bash`,
  legacy names such as `view_file` and `replace_file_content` (which `agy plugin import claude`
  still writes), and partial names never match, unless they name an MCP tool. A matcher that
  names only such tools, or an invalid regular expression, never fires. Beside real tools they
  follow the [dead-name rule](hooks.md#dead-matcher-names): the copy is `partly` only when an old
  name's `agy` tool is not listed, and the fix maps it, such as `view_file → read_file`; names
  `agy` has no tool for, such as `list_dir` or `grep_search`, cost nothing.
- **Imported Gemini CLI hooks: `never fires`.** `agy plugin import gemini` copies Gemini CLI's hooks
  file unchanged, so it registers one hook named `hooks` with events such as `BeforeTool`, which
  Antigravity does not have.
- **A legacy file about to move: `dropped`.** Without `~/.gemini/config/.migrated`, `agy`'s next
  start moves `~/.gemini/antigravity-cli/hooks.json` over `~/.gemini/config/hooks.json`, losing
  the hooks there. The legacy file's hooks then run, in `~/.gemini/config` where they will run, and
  the shared file's are `dropped`.

Antigravity does not run Claude Code, Cursor or Gemini CLI hook settings itself; they reach it only
through `agy plugin import`.

## Plugin inventory

Context lists each plugin folder under **PLUGINS** (`plugins` in JSON) with how Antigravity found
it (a plugins folder, or a `plugins.json` entry or inherit), whether it is on and why (by default,
`config.json`, `"disabled": true`, folder trust, shadowing, or leaving the Git root), the
`import_manifest.json` source for a plugin `agy plugin import` created, its rules with their
trigger and whether they are startup text, its skills, and the hooks its `hooks.json` declares,
each named by its `mdmanager hooks` row with the declared name added where it differs (JSON
`label` and `name`). mdmanager never enables, disables, imports or edits plugins. `agy plugin list` sees only `~/.gemini/config/plugins`.

## Limits and warnings

- **Per-file cap.** Antigravity inlines at most 24,000 bytes of a file, counted after a rule's
  frontmatter and after expanding its includes, and cuts the rest at a line boundary. Context marks
  the file truncated and warns when its own text is over; included text is counted only by the
  duplicate check.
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
- **Includes.** `@[label](path)` inlines another file one level deep (see [Includes](#includes)).
  Context compares included text for duplicates but does not list included files as sources.
- **Not reported:** skill contents, plugin agents, commands and MCP servers, and
  organization-required hooks. Hook reporting follows the CLI; IDE and App hook files beyond the
  CLI's are not modeled.
- **Reload.** The TUI reloads when a file on the walk, a rule folder, a manifest, settings, a hook
  file or any plugin's manifest or `hooks.json` changes, registered plugins included. A new file in a folder that only a
  manifest names (an entry folder or a registered plugin's `rules/`), or in a
  `personal_customization_dir`, shows up once something else triggers a reload. The TUI overview
  lists a configured Antigravity Global target but no other Antigravity home files under Global
  instructions.

Apart from the Global target, mdmanager never edits the files Context reports. Ask your coding
agent to change them, then confirm the result with `mdmanager context --runtime antigravity`.
