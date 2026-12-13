# Codex context

Codex loads one instruction candidate per directory from its configured project root to the launch
directory. The normal priority is `AGENTS.override.md`, then `AGENTS.md`, followed by configured
fallback filenames. The first existing regular file wins, even when it is empty or contains only
whitespace: an empty project override prevents the regular `AGENTS.md` from loading. At the global
level, Codex instead skips empty or whitespace-only candidates and tries the next one. Duplicate
fallback names and entries that are not filenames are ignored.

Project instructions share a byte budget (32 KiB by default). Codex truncates a selected file to
the remaining budget before checking for whitespace-only content, and stops loading project files
when the budget is exhausted. Setting `project_doc_max_bytes = 0` disables project instructions.
An explicitly empty `project_root_markers = []` limits discovery to the launch directory.

Context warns when the global and a project file, or two project files, repeat the same
instructions; see [duplicate instructions](context.md#duplicate-instructions). Remove the extra file
or stop composing the repeated Sections into more than one of them. Two paths to one file are not
duplicates.

The Context summary's byte counter covers project instructions only. Global Codex instructions do
not consume this budget even though they appear in the same startup chain.

mdmanager reads `$CODEX_HOME/config.toml` (normally `~/.codex/config.toml`) to explain root markers,
fallback filenames, the byte budget, and explicit project trust. An `untrusted` project loads no
project instructions; global instructions remain eligible. Trust lookup checks the launch directory
before the Git repository's main checkout, trying canonical paths before path aliases. A matching
launch-directory entry takes precedence even when it has no trust level.

These rules follow Codex CLI 0.167.1. Context does not merge Codex's system, project `.codex`, profile,
or command-line configuration layers, so overrides in those layers can change the actual load chain.
It does not manage Codex TOML or system/model instruction settings.

## Hooks

`mdmanager hooks` and Context report Codex's hooks by hook, with the statuses and problem sentences
[Hooks](hooks.md) describes. This section gives Codex's rules behind them, as observed with Codex
CLI 0.172.0. mdmanager only reads hooks. It never edits, approves, trusts or turns off a hook.

Codex reads hooks in this order:

1. Managed hooks under `[hooks]` in `/etc/codex/requirements.toml`.
2. `/etc/codex/hooks.json`, then `[[hooks.<Event>]]` tables in `/etc/codex/config.toml`.
3. `$CODEX_HOME/hooks.json`, then `[[hooks.<Event>]]` tables in `$CODEX_HOME/config.toml`
   (normally `~/.codex`).
4. For each directory from the project root down to the launch directory that has a `.codex/`
   folder: its `hooks.json`, then its `config.toml` `[hooks]`. In a linked Git worktree Codex reads
   both from the matching folder in the main checkout, and only while the worktree has that
   `.codex/` folder; the worktree's own hook files are `never fires`.
5. Hooks of active plugins, by plugin ID.

Codex starts every copy an event selects at the same time. The order above is only the order
Codex's `/hooks` lists them in.

**Approval: `not approved`, `changed`.** Codex runs a hook only after you approve it:
`[hooks.state."<key>"] trusted_hash` in `$CODEX_HOME/config.toml` must equal the hash of the
hook's current definition. The key is the file, event, group and position, such as
`/Users/me/.codex/hooks.json:session_start:0:0`, with a symlinked `CODEX_HOME` resolved to its
real folder; each copy's note shows it. mdmanager recomputes
the hash the way Codex does. Without a record the hook is `not approved`. With a record for another
hash it is `changed`: editing its command, matcher, timeout or status message changes the hash,
and so does moving it, because the key is its position. `enabled = false` in the record is `off`.
Approve hooks in Codex's `/hooks` or its startup review. Managed hooks and Codex's built-in plugin
cleanup hooks need no approval, and `[hooks.state]` in a project's `.codex/config.toml` does not
count. `codex exec` skips hooks that are not approved without saying so.

**Project trust: `held back`.** Codex loads a project `.codex/` folder's hooks only when a
`[projects."<path>"]` entry with `trust_level = "trusted"` names that folder, the project root, or,
in a linked worktree, the main checkout. The first of those with an entry decides. A folder without
any entry is held back too, unlike project instructions, which only an explicit `untrusted`
excludes. Trust keys use the canonical path.

**Settings: `off`.** `[features] hooks = false` (or the older `codex_hooks`) turns off every hook
except built-in plugin hooks. `[features] plugins = false` turns off every plugin hook.
`allow_managed_hooks_only = true` in `requirements.toml` turns off every hook that is not managed,
built-in plugin hooks included.
A value pinned in `requirements.toml` wins over `config.toml`.

**Plugins.** A plugin's hooks load when a `[plugins."<name>@<marketplace>"]` entry in
`$CODEX_HOME/config.toml` or a trusted project's config enables it: the entry's `enabled`, else
`[plugins._default] enabled`, else on. A plugin that is off is `off`; one without an entry is not
listed. Codex reads `$CODEX_HOME/plugins/cache/<marketplace>/<name>/<version>/`, the `local`
version if present, otherwise the highest by semantic version, so `1.0.0` wins over `1.0.0-beta`
(names that are not versions compare as text). Its manifest is `.codex-plugin/plugin.json`,
`.claude-plugin/plugin.json` or `.cursor-plugin/plugin.json`, and its hooks come from the
manifest's `hooks` (a `./` path, paths, or inline hook objects), else `hooks/hooks.json`. Commands
are shown with `${PLUGIN_ROOT}`, `${CLAUDE_PLUGIN_ROOT}`, `${PLUGIN_DATA}` and
`${CLAUDE_PLUGIN_DATA}` expanded. Hooks of Claude- and Cursor-format plugins are `runs (foreign)`.
Plugins from the `openai-curated` marketplaces load only for one sign-in mode, and remote-installed
plugins load without an entry; mdmanager cannot see how you sign in, so the copy's note says so.
When a plugin hook runs, Codex also checks the plugin's files against the copy you approved;
mdmanager compares only the hook's definition.

**Repeated commands: `runs N×`.** Codex never merges copies of a command; copies are the same
command only when their text is identical, spacing included. Every approved copy whose matcher
selects a call runs, all at once. A tool call answers to its name and aliases together, so
`Write`, `Edit` and `apply_patch` copies all run for one file edit. The count is the most copies
one call selects: `SessionStart`'s sources, each Codex tool and each name an exact matcher lists, a
tool none of them lists, and each regular expression's own calls; two different regular
expressions are compared only on Codex's own tools. Copies whose
matchers never select the same call get a note instead, and `async` copies are not counted.

**Entries Codex skips: `never fires`.** Codex ignores, without a warning, events it does not know
(such as Claude's `Notification` or a snake_case `session_start`) and a handler written straight
under an event without a `hooks` list. It skips, with a warning, `prompt` and `agent` handlers, an
empty command, an MCP tool hook on `SessionEnd` or without a server or tool, and a group whose
matcher is not a valid regular expression.

**Matchers.** An empty matcher or `*` selects every call, one made only of letters, digits, `_` and
`|` lists exact names, and anything else is an unanchored regular expression. Codex reports shell
commands as `Bash`, file edits as `apply_patch` (also matched by `Edit` and `Write`), subagents as
`spawn_agent` (also `Agent`) and MCP tools as `mcp__<server>__<tool>`. A matcher that lists only
names no Codex tool reports, such as Claude's `Read` or `Grep` or Codex's internal `exec_command`,
`never fires`. Beside real names they follow the [dead-name rule](hooks.md#dead-matcher-names):
`exec_command`, `bash` and the other internal shell names stand for `Bash`, Claude's `MultiEdit`
for `apply_patch` and `Task` for `spawn_agent`, and make the copy `partly` only when the matcher
does not select that tool and the tool reaches the event (a subagent launch never asks for
approval, so `Task` costs nothing on `PermissionRequest`); `Read`, `Grep` and Claude's other tools
Codex lacks cost nothing. A `SessionStart` matcher
must select `startup`, `resume`, `clear`, `compact` or `fork`, and a `SessionEnd` matcher the reason
`other`. Codex ignores the matcher on `UserPromptSubmit`, `Stop`, `Interrupt` and the model-request
events, and handler keys it does not know, such as Claude's `if`; the copy's note says so.

**Files Codex drops: `dropped`.** One invalid entry in a `hooks.json`, such as a handler without
`command` or a top-level key other than `description` and `hooks`, drops the whole file. A
`config.toml` whose `[hooks]` tables do not load loses all its TOML hooks. If no higher layer
replaces the broken event's tables, Codex starts no session at all, and every hook is `dropped`.
So does a TOML syntax error in a config file Codex reads, an invalid `[hooks.state]` record, or an
invalid managed hook in `requirements.toml`.

mdmanager does not model `-p` profiles, `-c` overrides, MDM or cloud-managed settings, the remote
plugin catalog, the sign-in mode, per-session plugin disables, agent plugins (a root
`plugin.json`), environment hooks from remote executors, or Windows `commandWindows`. When in
doubt, compare with Codex's `/hooks`, which lists every hook except built-in plugin hooks.

## Managed files

- Global Codex instructions normally target `~/.codex/AGENTS.md`.
- Project Instructions target root `AGENTS.md`.
- Local Instructions target `AGENTS.override.md`, which replaces the regular candidate for Codex
  and Pi in that directory.

After an agent changes Codex discovery settings, run:

```sh
mdmanager context --runtime codex
```

Model/system instructions, skills, tool configuration, and conversation state are outside scope.
