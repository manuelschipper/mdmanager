# Claude context

Claude can load persistent instructions from organization policy, the user configuration directory,
ancestor and project `CLAUDE.md` or `.claude/CLAUDE.md`, `CLAUDE.local.md`, and `AGENTS.md`. The user
directory is `~/.claude` unless `CLAUDE_CONFIG_DIR` changes it. Descendant instruction files load when
Claude works in their subtree.

## AGENTS.md

Claude Code 2.1.277 and later read `AGENTS.md` and `.claude/AGENTS.md` directly, as project files
in the launch directory and above it. Claude has no user-level `AGENTS.md`: `~/.claude/AGENTS.md`
loads only as an ancestor `.claude/AGENTS.md` for launches under home, under the rule below, and then
beside `~/.claude/CLAUDE.md`. mdmanager refuses it as a Global target. By default Claude
reads project `AGENTS.md` files only when no unexcluded `CLAUDE.md`, `.claude/CLAUDE.md`, or `CLAUDE.local.md` exists in
the launch directory or above it; the user and managed `CLAUDE.md` and `.claude/rules/` do not count. Any one of
those files turns off every `AGENTS.md`: `mdmanager context` shows the launch-path files as
`not selected` and omits subfolder files. Otherwise a subfolder `AGENTS.md` loads on demand unless
that subfolder has its own unexcluded `CLAUDE` file. An `AGENTS.md` that a startup `CLAUDE.md` imports or
symlinks to loads once, through that file; a subfolder `CLAUDE.md` that imports it does not stop it
loading at startup. The exception is a user `CLAUDE.md` that is itself a symlink resolving to the same file
as an `AGENTS.md` that also loads as a project file, such as `~/.claude/AGENTS.md` for a launch under
home: Claude loads that text twice, and `mdmanager context` lists both files and warns. Claude never reads `AGENTS.override.md`,
`AGENTS.local.md`, or anything under `.agents/`.

The **Project instructions** setting changes this: `claude-md-and-agents-md` loads both,
`claude-md` loads `CLAUDE.md` only, and `managed-only` loads only the managed `CLAUDE.md` at launch.
mdmanager reads it from `pluginConfigs["cc-plugin-agents-md@builtin"].options.instructionFiles` in
user or managed settings files, and treats `"cc-plugin-agents-md@builtin": false` under
`enabledPlugins` as `claude-md` when it is the highest-precedence entry. It also reads the old
`agents-md@builtin` ID in both settings, preferring the new ID when both occur in one file. Claude
Code 2.1.285 and later accept either ID. mdmanager does not see MDM or server-managed policy,
`--settings` files, or the Claude Code version; on older versions, or in the first session after
upgrading, Claude reads `CLAUDE.md` files only.
mdmanager reports a managed `claudeMd` without showing its text and does not model Claude keeping
`.claude/settings.local.json` in the launch directory when the repository root, its `.git`, or its
`.claude` is not owned by the user.

Project and user `.claude/rules/**/*.md` files are also instructions. Rules without `paths` YAML
frontmatter load generally. Rules with `paths` load when Claude works with matching files. Symlinked
rule files and directories are followed. mdmanager shows rules but does not compose or rewrite them.

`CLAUDE.md` can reference another Markdown file with `@path/to/file.md`. mdmanager lists direct
Markdown imports beneath the parent source but does not own the imported file. Prefer mdmanager
Sections when mdmanager owns the target; preserve imports in external files unless the user asks to
change them.

mdmanager models complete `---` frontmatter headers and simple inline or block lists, not general
YAML. A leading `---` without a closing delimiter is reported as ambiguous; close the header
before relying on the reported loading behavior.

## Duplicate instructions

Context warns when Claude loads the same instructions twice at startup; see
[duplicate instructions](context.md#duplicate-instructions) for what counts. The common case is a
copy of `~/.claude/CLAUDE.md` at `~/.claude/AGENTS.md`: for a launch under home, Claude loads both.
An imported file counts once on its own, so a `CLAUDE.md` holding only `@AGENTS.md` is never a
duplicate of that `AGENTS.md`, and rule frontmatter does not count. Each warning names a fix that
fits its files: remove the extra file, exclude one with `claudeMdExcludes` in
`.claude/settings.local.json`, or, for an `AGENTS.md` and `CLAUDE.md` in one folder, replace the
copy in `CLAUDE.md` with an `@AGENTS.md` line. For shared Sections or paragraphs, compose or keep
them in only one file.

## Disable a rule for this repository

To disable a shared Claude rule only on this machine, the user's coding agent should:

1. Add the rule's exact absolute path to `claudeMdExcludes` in `.claude/settings.local.json` at
   the repository root; in a linked worktree, use the main checkout's root.
2. Preserve every existing setting and exclusion.
3. Do not rename, blank, or edit the shared rule file.
4. Run `mdmanager context --runtime claude` and verify that the rule is `excluded` and the reason
   names the settings file.

The same steps disable a shared `AGENTS.md` that Claude reads directly. Claude matches
`claudeMdExcludes` patterns against absolute file paths. A bare relative name such
as `CLAUDE.md` does not match a project file. Patterns for symlinked `CLAUDE.md`, `CLAUDE.local.md`,
and `AGENTS.md` match the link path; only rules also match their resolved target.

`claudeMdExcludes`, which `mdmanager local disable claude` also writes, hides a file from Claude
only: if Grok loads the file, it still does. To hide it from Grok too, see
[Grok](grok.md#hide-a-claude-local-disable-from-grok).

The same setting can exclude an inherited `CLAUDE.md`. Remove only an exclusion the user asked the
agent to remove; broader globs may come from another settings layer. mdmanager merges exclusions
from user settings, the managed settings file and drop-ins, the local settings file, and the
`.claude/settings.json` in the launch directory. A `.claude/settings.json` in a parent directory
does not apply, so start in the directory that holds it.

## Local Instructions

`CLAUDE.local.md` adds to `CLAUDE.md`: Claude reads it after `CLAUDE.md` at that directory level.
It is also a `CLAUDE` file, so in a repository that relies on `AGENTS.md` it stops Claude reading
`AGENTS.md` under the default **Project instructions** setting. `mdmanager local apply claude` and
`mdmanager project apply` warn before writing a Claude file that would displace a loaded `AGENTS.md`,
including when replacing a Claude file removes its import. Imports are followed up to four hops.
A Project `CLAUDE.md` rendered beside a managed `agents` target always starts with `@AGENTS.md`, so it
keeps that file even before it exists. Elsewhere, add an `@AGENTS.md` import in the Claude file, or set
**Project instructions** to `claude-md-and-agents-md` in `/config` to keep both. Use
`mdmanager local create claude SECTION`, `mdmanager local adopt claude SECTION`,
`mdmanager local render claude`, and `mdmanager local apply claude --yes` to manage it. The Local
composition references Personal Sections from `~/.mdmanager/sections/`; do not include the same
content as `CLAUDE.md`, which would load those instructions twice.

Claude system-prompt injection, memory, skills, commands, agents, and output styles are outside
mdmanager's scope; their hooks are not (see Hooks).

## Hooks

`mdmanager hooks` and `mdmanager context --runtime claude` report Claude Code's hooks by hook, with
the statuses and problem sentences [Hooks](hooks.md) describes. This section gives Claude's rules
behind them, as Claude Code 2.1.337 applies them. mdmanager only reports hooks. It never edits,
approves, trusts or turns off a hook.

Claude reads hooks from:

1. The managed settings files: `managed-settings.json`, then `managed-settings.d/*.json`
   alphabetically, in `/Library/Application Support/ClaudeCode` (macOS), `/etc/claude-code`
   (Linux) or `C:\Program Files\ClaudeCode` (Windows). Remote, MDM and `policyHelper` settings
   replace these files without a trace on disk, so each managed copy's note says the files apply
   only while no such source is active.
2. `~/.claude/settings.json`, or `$CLAUDE_CONFIG_DIR/settings.json`. Claude never reads
   `~/.claude/settings.local.json` as user settings.
3. The launch directory's `.claude/settings.json`, and none above it.
4. `.claude/settings.local.json` in the launch directory and at the main checkout's root (also from
   a linked worktree), unless that root is your home folder.
5. Plugins `enabledPlugins` turns on (user, then project, local and managed settings, each
   overriding the last). Claude loads an installed plugin from the first install record in
   `plugins/installed_plugins.json` that applies here (scope `user` or `managed`, or a
   `projectPath` in this checkout) and whose folder exists, and a `directory` marketplace's
   plugin from its source folder. A plugin's hooks are `hooks/hooks.json` plus the files and
   inline objects its `.claude-plugin/plugin.json` names under `hooks`. Skills-dir plugins,
   `.claude/skills/<name>/.claude-plugin`, in `~/.claude` or the launch directory, are on unless
   their manifest sets `defaultEnabled: false` or `enabledPlugins` turns `<name>@skills-dir` off;
   an installed plugin of the same name wins. Claude never reads `.claude/plugins/<name>/` folders,
   which Grok does.
6. The `hooks` frontmatter of skills (`skills/<name>/SKILL.md`) and agents (`agents/*.md`) in
   `~/.claude` and the launch directory. A skill's hooks register when the skill is invoked; an
   agent's run only while that subagent runs, its `Stop` as `SubagentStop`. Each copy's note says
   so.

Matching hooks run in parallel, so no source runs before another.

**Running a handler once.** Claude runs a handler once per call however many settings files and
agent files register it, and whichever of their matchers selects the call; a later copy shows
`runs` with a note naming the first. It compares the type, `shell`, command and `args` (or the URL,
MCP tool or prompt) and `if`, not the matcher, timeout or `async`: the exec form (`command` with
`args`) and the shell form of one command are two handlers. Each plugin, each skill and the managed
files keep their own copy, so a handler they repeat is `runs N×` when one call selects copies in N
of them, even through matchers spelled apart, such as `*` and `.*`, or `^other$` and `oth.*` on
`SessionEnd`.

What each rule does to a hook:

- **A file Claude drops: `dropped`.** A user, project or local settings file is dropped whole,
  permission rules included, when it is not valid JSON, any setting has a value Claude's settings
  schema refuses (such as `"cleanupPeriodDays": "30"`, an `enabledPlugins` value other than true,
  false or a list of versions, or `permissions.allow` given as text), or an entry under
  `PreToolUse`, `PermissionRequest` or `PreSkillShellCommand` does not load. mdmanager checks every
  setting's type, choices and range, and the fields of `permissions`; it does not check fields
  inside other object settings, such as `sandbox`. Claude ignores a `hooks` value that is not an
  object, and a malformed permission rule, and loads the rest of the file. A plugin
  is dropped whole for a broken `plugin.json` or such a guard-event entry; one hooks file without
  its `"hooks"` wrapper, or with invalid JSON, drops only that file. Claude reports plugin problems
  only in its debug log; `claude plugin validate DIR` shows them. A managed file keeps each valid
  value, but one that is not a JSON object stops Claude from starting, so every hook is `dropped`.
- **Entries Claude ignores, and handlers that cannot fire: `never fires`.** Unknown events (names are
  case-sensitive: `userPromptSubmit` is unknown), handlers without a type or a required field,
  fields Claude refuses (a `shell` other than `bash` or `powershell`, a `timeout` of 0 or less, an
  `http` URL that does not parse, a header value that is not text), matchers that are not text,
  null included, a handler type the event does not run (such as
  `http` on `SessionStart`), `if` on an event that is not a tool event, a matcher regular
  expression that cannot compile, a `SessionStart` matcher that names none of `startup`, `resume`,
  `clear`, `compact` and `fork` (Grok's `new|load`), and a matcher of only wrong-case tool names,
  such as `bash`. A wrong-case name beside real ones follows the [dead-name
  rule](hooks.md#dead-matcher-names): `bash|Read` is `partly`, `Bash|bash` runs. An `mcp_tool`
  handler on `SessionStart`, which Claude skips at launch, is `partly`.
- **Matchers.** On tool events and most others, a matcher of ASCII letters, digits, `_`, `|`, `,`,
  spaces and `-` lists exact, case-sensitive names; anything else is an unanchored JavaScript
  regular expression, so `.sh` selects `Bash`. A regular expression JavaScript refuses, such as
  `[z-a]` or `a**`, never fires. mdmanager evaluates regular expressions in the ASCII syntax
  JavaScript and Rust read alike; it assumes any other, such as a lookahead, can fire, and counts it
  toward a repeat only when every copy shares it. Events without matcher support ignore the
  matcher.
- **`disableAllHooks`: `off`.** The highest-precedence file that sets it decides (managed, local,
  project, then user). Set outside managed settings, it turns off every hook except managed ones
  and plugins managed `enabledPlugins` turns on; set in managed settings, every hook.
- **Policy: `held back`.** Managed `allowManagedHooksOnly` holds back every hook except managed ones
  and plugins managed settings turn on. Managed `strictPluginOnlyCustomization` covering hooks holds
  back settings and frontmatter hooks; any locked surface holds back skills-dir plugins.
- **HTTP: `held back`.** When any settings file sets `allowedHttpHookUrls`, an HTTP hook runs only if
  its URL matches one of the merged patterns (`*` matches any text); an empty list blocks all. A
  header `$VAR` that the handler's `allowedEnvVars` or the merged `httpHookAllowedEnvVars` does not
  name is sent empty, which the copy's note says.
- **Plugins: `off` or `held back`.** A plugin `enabledPlugins` turns off, or a skills-dir plugin
  hidden by a same-named one, is `off`. An enabled plugin with no install record that applies here
  is `held back`: when an enabling scope has no record of its own, Claude adds one at its next
  start and runs the hooks from the launch after; otherwise run `claude plugin install`.
- **Folder trust: `held back`.** An interactive session runs no hooks until you accept the trust
  dialog for the folder: `projects["<folder>"].hasTrustDialogAccepted` in `~/.claude.json`, or in
  `$CLAUDE_CONFIG_DIR/.claude.json` whenever that variable is set, even to `~/.claude`, for the
  launch directory or a folder above it up to the
  repository root. `claude -p` runs them anyway, so their problem sentence says "interactive
  Claude". Project agents' hooks and project skills-dir plugins need the repository root itself
  trusted, even with `-p`.

Grok reads Claude's settings files by its own rules (see `mdmanager docs grok`): it also reads
`~/.claude/settings.local.json` and every `.claude/settings*.json` from the workspace root down,
never runs `startup` `SessionStart` matchers, and skips Claude-only events and handler types. The
hook grid shows both columns, so a hook can run in one and not the other.

Unsupported: per-launch flags (`--settings`, `--setting-sources`, `--plugin-dir`, `--bare`,
`--safe-mode`), remote, MDM, `policyHelper` and Agent SDK settings and callbacks, synced plugins,
install records with `copyHash` (noted on the copy), which of two enabled plugins with one name
runs, skills and agents above the launch directory or inside plugins, hooks modules, and
`allowedHttpHookUrls` hostname rules beyond case-insensitive `*` patterns. mdmanager re-reads
trust from `.claude.json` on each refresh rather than watching it, since Claude rewrites that file
constantly.
