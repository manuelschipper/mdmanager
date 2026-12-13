# Grok context

`mdmanager context --runtime grok` reports the instruction files the Grok Build terminal app
(`grok`) loads and the hooks it runs. The model follows Grok Build 2.0.15: its bundled guides
(`~/.grok/docs/user-guide/12-project-rules.md`, `05-configuration.md` and `10-hooks.md`), the
2.0.13 changelog entry for Cursor `.mdc` rules (<https://grok.com/product/build/changelog>), and
observed `grok inspect --json` rows and captured prompts. Context reads the files itself and never
runs `grok`. A later Grok release can change this
behavior.

The Grok Build desktop app, formerly Cursor and still `/Applications/Cursor.app`, loads rules its
own way; `mdmanager context --runtime grok-desktop` reports it (see `mdmanager docs grok-desktop`).
Of the home rule locations below, the two apps share only `~/.cursor/rules/*.mdc`: the desktop
app never reads `~/.grok/rules`. Project files such as `AGENTS.md`, `.cursorrules` and
`.cursor/rules/*.mdc` can load in both. If your library has a Cursor target from mdmanager 0.5 or
earlier, follow [Moving from Cursor to Grok Build](#moving-from-cursor-to-grok-build).

```sh
mdmanager context --runtime grok
```

## What loads

Grok loads every instruction file it finds. It never picks one file per directory.

Home sources load in this order:

1. `$GROK_HOME` (default `~/.grok`), then `~/.claude`, then `~/.cursor`. From each root, Grok
   loads the named files (`AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`, `AGENT.md`, and the
   `Agents.md` and `Claude.md` spellings), then `.claude/CLAUDE.md` and `.claude/CLAUDE.local.md`,
   then `rules/*.md`, and in `~/.cursor/rules` also `*.mdc`.
2. Every entry in `[paths] extra_rule_dirs` in `$GROK_HOME/config.toml`, which must be absolute or
   start with `~/`. Grok loads the top-level `*.md` files in each one, regardless of folder trust,
   `.gitignore`, or compatibility cells, even when the directory is inside a repository.

Project sources come from each directory between the Git root and the launch directory. Outside a
repository, or when the Git root is your home folder, only the launch directory counts. Each
directory contributes, in order: `.cursorrules` (at the root only), the named files,
`.claude/CLAUDE*.md`, and then the `*.md` files directly inside `.grok/rules`, `.claude/rules` and
`.cursor/rules`, with the Cursor `*.mdc` rules of `.cursor/rules` in alphabetical order among them.

- Grok reads only the rule files directly inside a rules folder, never subdirectories, and reads
  `*.mdc` files only in `.cursor/rules`.
- A `*.md` rule loads in every session whatever its frontmatter says; Grok drops the frontmatter
  from the text it sends. A Claude rule limited by `paths:` loads in every session, and so does a
  `.md` copy of a Cursor rule beside its `.mdc` original.
- Grok has no size cap and does not expand `@` imports. It does not read `AGENTS.override.md`.
- A file reached by two paths, through a symlink or a case-insensitive alias, loads once, under
  the name Grok finds first; this holds for `.mdc` pointers too. Context lists the other path as
  excluded because it is the same file. Grok tells files apart by their resolved path, so two hard
  links to one file load twice, as does identical text under two names.
- Grok does not load instruction files below the launch directory at startup, and Context does not
  scan for them.

### Cursor `.mdc` rules

Grok loads a `.mdc` rule by its frontmatter:

| Frontmatter | What Grok sends | Context lists it |
| --- | --- | --- |
| `alwaysApply: true` | The text after the frontmatter, in every session | at startup |
| `description` or `globs`, without `alwaysApply: true` | The description and globs and the file's path; the model reads the file when the rule applies. Grok does not match the globs against edited files | when relevant |
| Anything else: no header, an empty header, `alwaysApply: "true"` | Nothing until you mention the file with `@` | excluded, with the reason |

Grok reads the header line by line as Cursor does, not as YAML. Only the bare lowercase word
`true` applies a rule always; a quoted `"true"`, `True` or `1` does not. A later key wins over an
earlier one, a ` # comment` is dropped, and a header that is not valid YAML still counts. A rule
whose `metadata` names accounts in `scopedTo`, lists `environments` without `local`, or lists
`local` in `disabledEnvironments` loads nothing either. Grok 2.0.12 and earlier read no `.mdc`
files; web pages written before 2.0.13 still say so.

## Prompt order

Grok sends all instructions in one rules block. Every project file comes first, labeled with its
path as an always-applied workspace rule. Every home source follows, without a path, as a user rule
the model follows if appropriate. A `.mdc` rule Grok sends as a pointer keeps its file's place.
Context lists sources in this prompt order. Grok's own
`grok inspect` and guides list home sources first. That discovery order does not reach the prompt.

## Gating

- **Folder trust.** Project files load only when `$GROK_HOME/trusted_folders.toml` trusts the
  workspace root. Trusting a main checkout also trusts its linked worktrees. Trusting a parent
  folder does not trust a repository inside it. Your home folder and the filesystem root count as
  trusted. `GROK_FOLDER_TRUST=0` or `[folder_trust] enabled = false` turns the gate off; Grok
  2.0.15's `grok inspect` calls that TOML key unrecognized, but it still takes effect. Home
  sources, `~/.cursor/rules/*.mdc` included, load in every folder. Context lists the project files of an untrusted folder as excluded.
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
| `[compat.cursor] rules = false` | `GROK_CURSOR_RULES_ENABLED=0` | `~/.cursor/rules` and project `.cursor/rules` (`*.md` and `*.mdc`), and `.cursorrules` |

When `[compat.cursor] rules` is off while a Global Grok Build rule target is on disk, the terminal
app gets none of its instructions. Context, `mdmanager status`, `mdmanager apply` and the TUI Home
row warn and name the fix: unset the variable, set `rules = true` under `[compat.cursor]`, or
make `config.toml` valid TOML or readable again, whichever turned the cell off. The first
`mdmanager apply` that writes the rule warns after writing it. Status still exits 0, since this
is a Grok setting, not drift that `mdmanager apply` repairs.

No cell removes a project's root `CLAUDE.md`, `CLAUDE.local.md` or `AGENTS.md`, or the named files
in `$GROK_HOME`. mdmanager never edits Grok configuration. Ask your coding agent to set a cell,
then confirm the result with `mdmanager context --runtime grok`.

## Hide a Claude local disable from Grok

Grok ignores `claudeMdExcludes`. Disabling a file for Claude in `.claude/settings.local.json`,
including with `mdmanager local disable claude`, leaves Grok's view unchanged: a file Grok loads
keeps loading, and one a Grok gate already removes stays excluded. To hide a loaded file from Grok
as well, ignore it in the repository's root `.gitignore`, a shared change. For
`.claude/CLAUDE.md`, `.claude/CLAUDE.local.md` or a `.claude/rules` file, the matching
`[compat.claude]` cell in the table above also works, but hides every such Claude file from Grok.
mdmanager has no Grok local disable. Check the result with `mdmanager context --runtime grok`.

## Duplicate instructions

Context warns when the same instructions reach Grok twice; see
[duplicate instructions](context.md#duplicate-instructions) for what counts. Grok drops rule
frontmatter, a `.mdc` rule's as Grok cuts it, and two symlinked paths to one file load once. A
`.mdc` rule Grok sends only as a pointer carries no text and never counts. A warning offers
turning off `[compat.cursor] rules` only when that leaves exactly one copy loading, the Cursor
copies it drops hold nothing but the repeated text, and no Grok Build rule target of yours loads,
since the cell would drop that target too. Common causes:

- The Claude Global target `~/.claude/CLAUDE.md` loads alongside a Grok home file that carries the
  same Sections. Turn off `[compat.claude] agents`, or keep Grok from getting a second copy. A
  Global `grok` target gets its own warning that names the fix; see [Managed files](#managed-files).
- The Grok Build rule `~/.cursor/rules/mdmanager.mdc` and a Grok rule such as
  `~/.grok/rules/mdmanager.md` carry the same Sections. The terminal app loads both; the desktop
  app reads only the `.mdc`. After moving the Global `grok` target from `~/.grok/rules/mdmanager.md`
  to the Grok Build rule (see [Moving from Cursor to Grok Build](#moving-from-cursor-to-grok-build)),
  the old file keeps loading until you delete it, and `mdmanager status` lists it as a
  [retired file](configuration.md#retired-files) while mdmanager holds its ownership record. Delete the Grok rule, or keep only terminal-only
  Sections in it. Turning off `[compat.cursor] rules` is not offered, since it would drop the
  Grok Build rule.
- An unmanaged always-applied Cursor rule repeats a Grok rule, such as a `.mdc` you wrote by hand
  beside `~/.grok/rules/mdmanager.md`. The warning names both fixes: delete the copy, or turn off
  `[compat.cursor] rules`, which drops every Cursor rule and `.cursorrules` from Grok. When
  `~/.claude/CLAUDE.md` carries the Sections as well, turning the Cursor cell off alone is not
  enough; the Global target's warning names both cells. mdmanager never deletes the file.
- A project's root `AGENTS.md` and root `CLAUDE.md` both load. Keep only Claude-specific Sections
  in `CLAUDE.md`, plus an `@AGENTS.md` line. Grok sends that line as plain text and loads
  `AGENTS.md` once. mdmanager renders a Project `CLAUDE.md` this way beside an `agents` target.

## Hooks

`mdmanager hooks` and Context report Grok's hooks by hook, with the statuses and problem sentences
[Hooks](hooks.md) describes. This section gives Grok's rules behind them, as Grok Build 2.0.15
runs them. mdmanager only reports hooks. It never edits, deploys or turns off hook settings.

Grok reads hook files in this order:

1. `[[hooks.<Event>]]` tables in `$GROK_HOME/config.toml`.
2. `$GROK_HOME/hooks/*.json`, alphabetically.
3. `~/.claude/settings.json`, then `~/.claude/settings.local.json`.
4. `~/.cursor/hooks.json`.
5. For each directory from the workspace root to the launch directory: `.claude/settings.json`,
   `.claude/settings.local.json`, `.grok/hooks/*.json`, then `.cursor/hooks.json`. Launched in
   your home folder or at the filesystem root, Grok reads no project hook files.
6. Each enabled plugin's `hooks/hooks.json`. Grok looks for plugins in this order: the workspace
   root's `.grok/plugins/` and `.claude/plugins/`, `$GROK_HOME/plugins/`, `~/.claude/plugins/`,
   plugins installed with `grok plugin install`, then each `[plugins] paths` folder. When two
   plugins share a name, Grok loads only the first, even one an untrusted folder holds back.
   A plugin runs only while `[plugins] enabled` names it, by name or ID, and `[plugins] disabled`
   does not; a `[plugins] paths` plugin is on unless disabled, and Grok trusts it only inside your
   home folder.
   A plugin's name is the `name` in its first manifest (`plugin.json`, `.grok-plugin/plugin.json`,
   then `.claude-plugin/plugin.json`). Without a manifest, Grok takes the folder name, lowercases
   it and turns every character other than a letter or digit into `-`, so a folder `My Plug` is
   the plugin `my-plug`, and `[plugins] enabled` must list that spelling. Grok skips a plugin whose
   manifest it cannot parse, has no `name`, names it with anything but 1 to 64 lowercase letters,
   digits and hyphens, or gives a field the wrong type (such as a number `version`, a string
   `author` or `keywords`): its hooks are `dropped`, it hides no other plugin of that name, and
   Grok does not fall back to a later manifest.

**Running a command once.** When the same command is registered more than once, Grok runs it once
per call, from the first copy whose matcher selects that call. A later copy whose earlier copies
select every call it does (an earlier copy without a matcher or with the same matcher, or, for
`SessionStart`, earlier copies that cover its `new` and `load` sources) still shows `runs`, with a
note naming the copy Grok runs it from. Any other later copy runs for the calls the earlier ones
leave, and its note says so. A missing `env` and an empty one count as the same. A plugin's copy of
a command is its own and never merges with another file's, so it makes the command `runs N×`
when another copy's matcher selects the same call: the same `SessionStart` source, a tool name
both matchers list, or a copy with no matcher. Two different regular-expression matchers are not
compared.
When a repeated command has a copy in a Cursor `hooks.json`, Grok also reads its reply by Cursor's
rules and keeps the stricter result; the note says so.

What each gate does to a hook:

- **Folder trust: `held back`.** Project hook files and project plugins run only in a trusted
  folder, as for project instructions. In an untrusted folder an interactive session also holds
  back your own hooks until you trust the folder; headless `grok -p` runs them, so their problem
  sentence says "interactive Grok". A `[plugins] paths` plugin outside your home folder is held
  back too.
- **Compatibility cells: `off`.** `[compat.claude] hooks = false` or `GROK_CLAUDE_HOOKS_ENABLED=0`
  turns off every `.claude/settings*.json` file. `[compat.cursor] hooks = false` or
  `GROK_CURSOR_HOOKS_ENABLED=0` turns off every `.cursor/hooks.json`. Neither cell affects
  plugins. Plugins that are off, disabled or hidden by a same-named plugin are `off` as well.
- **Claude and Cursor hooks: `runs (foreign)`.** Grok runs them with `CLAUDE_PROJECT_DIR` set and
  without `CLAUDECODE` or any other Claude marker. A hook written for Claude therefore believes it
  runs under Claude unless it checks `GROK_AGENT` or `GROK_HOOK_EVENT`.
- **Cursor's own entries.** Grok runs a `hooks.json` matcher group (an entry with a `hooks` list)
  like any other hook. Cursor's own entries, written without a `hooks` list, run only while
  `[features] cursor_hook_entries` is on (off by default; `GROK_CURSOR_HOOK_ENTRIES=1` turns it
  on), otherwise they are `off`. They `never fire` outside `preToolUse` or outside
  `~/.cursor/hooks.json` and the root's `.cursor/hooks.json`, and they run only for Grok's shell
  tool, which Cursor calls `Shell`: an entry whose matcher does not select `Shell`, such as `Read`
  or `Bash`, `never fires`. Grok matches an entry's matcher as Cursor does only when it is names
  joined by `|` (each a tool whose name contains it), `^Name$` or `^(A|B)$`; any other matcher,
  such as `MCP:.*`, stops every entry in the file. An entry also gives way to any other hook that
  runs the same command on shell calls. When Cursor would refuse the file, Grok runs none of its
  entries and they are `dropped`: no positive integer `version`, a step Cursor doesn't know (such
  as `notification`), an entry without a string `command` (a matcher group among the entries
  counts), or a `type`, `prompt`, `matcher`, `timeout` or `failClosed` of the wrong kind. Grok
  also refuses the entries of a symlinked `.cursor` folder or `hooks.json`, though Cursor itself
  runs a symlinked `~/.cursor/hooks.json`, such as one kept in a dotfiles repository. The file's
  matcher groups still run either way. A `command` written beside a `hooks` list never fires;
  Grok runs the list. An item whose `hooks` is not a list never fires.
- **Handlers Grok cannot run: `never fires`.** Handlers that are not `command` or `http`, such as
  Claude's `prompt` and `agent` hooks, a command handler without a command, an http handler without
  a url, handlers that set `if`, matchers that are not valid regular expressions, entries without a
  `hooks` list, and events Grok does not know, such as Claude's `PermissionRequest`.
- **`SessionStart` matchers: `never fires`.** Grok's `SessionStart` matcher sees only `new` or
  `load`. A Claude matcher such as `startup|resume|clear|compact` never fires under Grok. On other
  events mdmanager checks only that a matcher is valid, not which calls it selects.

Claude Code reads the same Claude files by its own rules, such as only the launch directory's
`.claude/settings.json` and never `~/.claude/settings.local.json`; the hook grid's Claude column
shows what Claude runs (see `mdmanager docs claude`).
- **A file Grok cannot parse: `dropped`.** Its row is named after the file.

mdmanager does not model organization hooks (`managed_config.toml`, `requirements.toml`,
`/etc/grok`, `allow_managed_hooks_only`), `hooks-paths`, agent frontmatter `hooks:`, hooks you
turned off in Grok's Hooks tab (`~/.grok/disabled-hooks`), plugins loaded with `--plugin-dir`,
plugin manifests that move `hooks/hooks.json`, or installed repositories holding several plugins.
Grok counts a full plugin ID (`<scope>/<hash>/<name>`) in `[plugins] enabled` or `disabled` only
when the hash is the one it derives for the plugin, and mdmanager cannot derive it: a plugin those
lists name only by ID is `unknown`, and listing it by name settles it. When in doubt, compare with
`grok inspect`.

## Managed files

- The Global target `grok`, created by `mdmanager init grok`, is the Grok Build rule
  `~/.cursor/rules/mdmanager.mdc`, the one home rule both Grok Build apps load. It renders with an
  `alwaysApply: true` header before its title.
  - The terminal app (`grok`, 2.0.13 and later) loads a `.mdc` rule directly in `~/.cursor/rules`
    in every folder, trusted or not, while `[compat.cursor] rules` is on (the default), and drops
    the header from the text it sends.
  - The desktop app, formerly Cursor and still `/Applications/Cursor.app`, documents
    `~/.cursor/rules` as its folder of local user rule files. It reaches that folder by walking
    up from the workspace, so it applies the rule in every workspace inside your home folder and
    in none elsewhere (see `mdmanager docs grok-desktop`). It never reads `~/.grok/rules`.

  Any `.mdc` file directly in `~/.cursor/rules` can be a Global target. A `.mdc` file in a
  subfolder is refused, since the terminal app never loads it, and so is one in a project's
  `.cursor/rules`, which loads only in that project. No environment variable moves `~/.cursor`.
- A `.md` file directly in `~/.grok/rules` or `$GROK_HOME/rules` can also be a Global target. Only
  the terminal app loads it, as plain Markdown, since Grok applies a `.md` rule whatever its
  frontmatter says. A Profile may give it Sections of its own, such as terminal-only
  instructions, but not one whose text a Grok Build rule in the same Profile also carries, under
  any Section ID: the terminal app would load that text twice. Unsupported: with `[compat.cursor] rules = false` the terminal app skips the
  Grok Build rule, and mdmanager still refuses to send the same Sections through both files.
- A named file directly in `~/.grok` or `$GROK_HOME`, such as `~/.grok/AGENTS.md` or
  `~/.grok/AGENT.md`, is refused: Grok loads those named files, but its documentation names only
  `~/.cursor/rules/*.mdc` and `rules/*.md` as user rule locations. Context still lists a named file
  there when it exists.
- mdmanager 0.5 and earlier wrote the Grok Build rule as the target `cursor`, and mdmanager 0.6.0
  wrote `~/.grok/rules/mdmanager.md`. To move either, follow
  [Moving from Cursor to Grok Build](#moving-from-cursor-to-grok-build).
- While `[compat.claude] agents` is on, Grok also reads the Claude Global target
  `~/.claude/CLAUDE.md`, so it gets both Global compositions. While Grok loads both that file and
  a Global Grok Build or Grok rule target, from any Profile, Context and `mdmanager status` warn
  and name the fix. Both check what Grok loads when launched in the current directory, so a Grok rule that is not
  applied, or sits outside a `GROK_HOME` that moved, gets no warning: apply it first, because the
  fix leaves Grok only its own rules. When another rule that no catalog target names repeats the
  target's Sections, such as the `~/.grok/rules/mdmanager.md` mdmanager 0.6 wrote or a Cursor rule
  you wrote by hand, the warning names it: a rule that holds nothing else can be deleted, and a
  Cursor rule can instead be dropped with `[compat.cursor] rules` while no Grok Build rule target
  loads; a rule that also holds other instructions keeps them, and the warning asks you to remove
  only the repeated Sections from it.
  Give Grok only its own target:

  ```toml
  # ~/.grok/config.toml
  [compat.claude]
  agents = false
  ```

  or export `GROK_CLAUDE_AGENTS_ENABLED=0`. The cell also turns off every project's
  `.claude/CLAUDE.md` and `.claude/CLAUDE.local.md`, but not a root `CLAUDE.md`.
- Grok does not read `~/.codex/AGENTS.md`.
- Grok loads both Project Instruction files, root `AGENTS.md` and root `CLAUDE.md`. Beside an
  `agents` target the rendered `CLAUDE.md` holds only an `@AGENTS.md` line and Claude-only
  Sections, so Grok gets each shared Section once.
- The Local file `CLAUDE.local.md` reaches Grok as well as Claude. Grok has nothing like
  `AGENTS.override.md`.

Context does not read a project's `.grok/config.toml`, managed Grok configuration, or
`requirements.toml`. Skills, text passed with `--rules`, and system prompts are outside its scope.

## Moving from Cursor to Grok Build

Cursor is now the Grok Build desktop app, and mdmanager's old Cursor target is now the Grok Build
rule. It is the same file, `~/.cursor/rules/mdmanager.mdc`. The terminal app (`grok` 2.0.13 and
later) loads it in every folder, and the desktop app in every workspace inside your home folder. Follow these steps in order to move a library
from mdmanager 0.5 or earlier, or from the `~/.grok/rules/mdmanager.md` target of mdmanager 0.6.0.
You keep every instruction, and mdmanager keeps its proof that it wrote each file. On several
machines, also read [One library on several machines](#one-library-on-several-machines).

1. **Upgrade before you edit, and apply nothing yet.** While `[targets.cursor]` points at the Grok
   Build rule, `status`, `apply`, `render`, `diff` and `doctor` refuse the manifest and write
   nothing. Runtimes keep loading the files already deployed, and Context still works.
   mdmanager 0.6.0 and earlier drop a target's ownership record when the target leaves the
   catalog, at the first apply that writes state. This version keeps the record. On a machine still
   running an older version, note its record before that happens:

   ```sh
   grep -A2 '^\[targets.cursor\]' ~/.mdmanager/state/state.toml
   shasum -a 256 ~/.cursor/rules/mdmanager.mdc
   ```

   If the two hashes match, the file is exactly what mdmanager wrote.
2. **Rename the target.** In `~/.mdmanager/mdmanager.toml`, rename `[targets.cursor]` to
   `[targets.grok]`, and rename the `cursor` entry of every Profile to `grok`. Keep the path:

   ```toml
   [targets.grok]
   path = "~/.cursor/rules/mdmanager.mdc"
   title = "Global Cursor"

   [profiles.default]
   grok = ["common"]
   ```

   The record follows the path, so the file stays mdmanager's.
   - **You followed mdmanager 0.6.0's refusal** (you removed `[targets.cursor]` and added a `grok`
     target at `~/.grok/rules/mdmanager.md`). Change that target's `path` to
     `~/.cursor/rules/mdmanager.mdc`. Step 5 retires the old file.
   - **You already removed `[targets.cursor]` with this version.** `status` lists the `.mdc` as
     retired. A target that writes that path takes the record back.
3. **Check every target before applying.** `mdmanager status` only reads. Apply writes every
   target of the Profile that `status` does not list as `current`, not only the Grok Build rule,
   so read each row. A library that was never applied has no active Profile, so `status` stops
   and names none; run `mdmanager diff PROFILE TARGET` for every target of the Profile instead.
   The rows:
   - `current`: the file already holds what the target renders, and mdmanager has a record for
     its path. Apply leaves it alone. This does not prove that the file is unchanged since
     mdmanager wrote it; the hash check in step 1 does.
   - `out of sync`: the file is unchanged since mdmanager wrote it, but the rendering differs, for
     example after you change the title to `Global Grok Build`. Apply rewrites it without
     `--force`.
   - `changed on disk`: the file was edited after mdmanager wrote it.
   - `existing · not managed by mdmanager`: there is no record, usually because mdmanager 0.6.0
     dropped it.

   For every row that is not `current`, run `mdmanager diff PROFILE TARGET` (such as
   `mdmanager diff default claude`), which shows each line apply would drop. Move every line you
   want to keep into a Section of that target, then run `status` again.
4. **Apply.** In a terminal, `mdmanager apply PROFILE` (such as `mdmanager apply default`) shows
   each diff and asks before writing. Name the Profile: a library that was never applied has no
   active Profile for a bare `mdmanager apply` to use. A changed
   or unmanaged file is backed up to `~/.mdmanager/backups/` first. Without a terminal, run
   `mdmanager apply PROFILE --yes --force` only once every target that step 3's `status` lists
   as `changed on disk` or `not managed` shows a diff with nothing you want to keep. `--force`
   replaces all of them in one command, making the same backups, and prints each diff only as it
   writes.
5. **Retire leftover copies.** The terminal app also loads `~/.grok/rules/*.md` and
   `~/.cursor/rules/*.md`, so a leftover copy sends every Section twice. `status` warns
   `Duplicate instructions`. Read each copy before you delete it. Move each instruction found
   only in it into a Section, or keep the file and remove only the repeated Sections.
   - **The `~/.grok/rules/mdmanager.md` from mdmanager 0.6.0.** After step 2, `status` lists it as
     retired, `unchanged` or `changed`, and exits 1. If it is `changed`, compare it with
     `mdmanager render PROFILE grok`. Once it holds nothing of its own, delete it; the next
     `mdmanager apply` clears its record. To keep it as your own terminal-only rule, run
     `mdmanager release ~/.grok/rules/mdmanager.md` and remove the repeated Sections from it.
   - **A `.md` copy of the rule you made so `grok` would load it.** `grok` now loads the `.mdc`
     itself. Delete the copy once it holds nothing of its own.

   mdmanager never deletes either file. See [retired files](configuration.md#retired-files).
6. **Set the compatibility cells** in `~/.grok/config.toml`. Each cell turns off a whole group of
   files, listed in [Turn off another runtime's files](#turn-off-another-runtimes-files), not only
   the copy that repeats your Sections. Before you turn one off, run
   `mdmanager context --runtime grok` and read every file in that group. Move each instruction the
   terminal app should keep into a Section of the Grok Build target.
   - Set `[compat.claude] agents = false`, as `status` advises, so the terminal app stops loading
     `~/.claude/CLAUDE.md` beside the Grok Build rule. It also stops loading
     `~/.claude/CLAUDE.local.md` and every project's `.claude/CLAUDE.md` and
     `.claude/CLAUDE.local.md`.
   - Leave `[compat.cursor] rules` on, which is the default. Turned off, it drops the Grok Build
     rule from the terminal app, along with every project `.cursor/rules` and `.cursorrules`.
     Context, `status` and the TUI Home row warn while it is off. The desktop app does not read
     Grok's configuration.
   - `[compat.cursor] agents` makes the terminal app load `~/.cursor/AGENTS.md` and the other named
     files there, which the desktop app does not read. If one repeats your Sections, Context warns.
     Remove the repeated Sections from it, and keep the rest.
   - `[compat.cursor] hooks` and `mcps` affect hooks and MCP servers, not instructions.
     `mdmanager hooks` shows which `~/.cursor/hooks.json` hooks the terminal app runs.
7. **Verify.** `mdmanager status` should list every row as `current`, with no retired file and no
   duplicate warning, and exit 0. `mdmanager context --runtime grok`, and `--runtime grok-desktop`
   in a folder inside your home folder, should list `~/.cursor/rules/mdmanager.mdc` at startup.

### Cursor User Rules

User Rules written in the desktop app's settings are stored on your Grok Build account and sync
to every machine you sign in on. mdmanager cannot read them, so Context, `status` and the
duplicate warnings never see them. The desktop app sends them beside the Grok Build rule. A probe
of `grok` 2.0.15 did not load the older User Rules that Cursor kept on the machine; account
User Rules were not tested. To have mdmanager manage a User Rule and send it to both apps, move
its text into a Section and delete it from the settings. A User Rule that repeats a Section reaches
the desktop app twice, and no mdmanager warning shows it.

### Going back

To switch the terminal command back from Grok Build to the legacy Cursor CLI, run
`cursor-agent update --channel cursor`. In an organization-managed team, ask your admin instead.
Your settings, sessions and sign-ins stay on disk, according to the vendor's FAQ:

https://docs.grok.com/build/whats-new

The Grok Build rule stays a valid target. It is the same file Cursor read. mdmanager models only
the Grok Build terminal app, so `mdmanager context --runtime grok` does not describe the legacy CLI.

### One library on several machines

The manifest is shared, but ownership records are kept per machine (see
[Using the library across machines](configuration.md#using-the-library-across-machines)):

1. Upgrade mdmanager on every machine first. An upgraded machine refuses the old manifest and
   writes nothing until the rename arrives.
2. Rename the target in the shared manifest and distribute it.
3. On each machine, run steps 3 to 7. Retired files and backups belong to the machine that holds
   them.

mdmanager 0.6.0 refuses the renamed target with `target grok path ~/.cursor/rules/mdmanager.mdc
is a Cursor rule, and mdmanager no longer supports Cursor; remove [targets.grok] …`. That message
is misleading: do not remove the target. Upgrade that machine instead, because 0.6.0 would drop the
record at its next apply that writes state. mdmanager
0.5 reads the renamed manifest, but until this version has applied on that machine, it reports the
file as `existing · not managed`. Upgrade that machine before its next apply.
