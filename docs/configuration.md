# Configuration

mdmanager separates human-edited configuration from generated ownership state and backups.

## Personal library and Global Profiles

Personal configuration lives under `~/.mdmanager/`. The root can be linked from dotfiles; its
generated `.gitignore` excludes machine-only `projects/`, `state/`, and `backups/`.

Create only the Global targets this machine should manage:

```sh
mdmanager init claude codex
```

Bare `mdmanager init` creates the Personal Section library without Global targets or Profiles.
Global targets use the directories Context inspects, so `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
`GROK_HOME`, and `PI_CODING_AGENT_DIR` apply. `init` stops when one of them is outside home; move it beneath home or
unset it.

```text
~/.mdmanager/
  mdmanager.toml
  sections/
  projects/
  state/
  backups/
```

```toml
[ui]
theme = "gruvbox-dark"
render = "markdown"

[[sections]]
id = "common"
name = "Common"
path = "sections/common.md"

[[sections]]
id = "claude"
name = "Claude"
path = "sections/claude-code.md"

[targets.codex]
path = "~/.codex/AGENTS.md"
title = "Global Codex"

[targets.claude]
path = "~/.claude/CLAUDE.md"
title = "Global Claude"

[profiles.default]
codex = ["common"]
claude = ["common", "claude"]
```

Section declaration order is the inspection order. Profile keys form the deploy set; each
Profile/Target array controls Section order. Profiles do not inherit. Rendering adds
`# TARGET_TITLE` before the selected Sections.

`theme` accepts `ayu-dark`, `ayu-light`, `catppuccin-frappe`, `catppuccin-latte`,
`catppuccin-macchiato`, `catppuccin-mocha`, `dracula`, `everforest-dark`, `github-dark`,
`github-light`, `gruvbox-dark`, `gruvbox-light`, `kanagawa-wave`, `material-ocean`, `monokai`,
`night-owl`, `nord`, `one-dark-pro`, `rose-pine`, `rose-pine-dawn`, `solarized-dark`,
`solarized-light`, `tokyo-night`, or `vitesse-dark`. The TUI reloads valid selections and keeps its
current palette when a name is invalid. Press **t** in the TUI to filter and preview the catalog;
Enter saves the selection to this file and Esc cancels it.

`render` accepts `markdown` (the default) or `raw`. Press **m** in a document view to save the
choice. External changes reload automatically; an invalid value keeps the current mode.
Differences always display raw text.

Global requirements:

- IDs use lowercase ASCII letters, digits, `-`, or `_`, and start with a letter.
- Section paths are relative and their UTF-8 files are non-empty.
- Target paths remain beneath home and end with `AGENTS.md` or `CLAUDE.md`, or are a `.mdc` Grok
  Build rule directly in `~/.cursor/rules/`, a `.md` Grok rule directly in `~/.grok/rules/` or
  `$GROK_HOME/rules/`, or a `.md` Antigravity rule directly in `~/.gemini/config/rules/`. A Grok
  Build rule renders with an `alwaysApply: true` header before its title, an Antigravity rule with
  a `trigger: always_on` header; a Grok rule renders plain Markdown. A `.mdc` file anywhere else
  under a `.cursor/rules/` folder is refused: the Grok Build terminal app never loads one in a
  subfolder of `~/.cursor/rules/`, and loads a project's only in that project.
- A Profile may not give a Grok Build rule and a Grok rule Sections with the same text, even under
  different Section IDs: the Grok Build terminal app loads both files. See
  [Grok](grok.md#managed-files).
- A target named `cursor` at the Grok Build rule, as mdmanager 0.5 and earlier wrote it, is
  refused: rename `[targets.cursor]` to `[targets.grok]` and the `cursor` entry of every Profile to
  `grok`. The deployed file stays owned. Before you apply, follow
  [Moving from Cursor to Grok Build](grok.md#moving-from-cursor-to-grok-build), which also
  covers 0.6.0's `~/.grok/rules/mdmanager.md` and libraries shared across machines.
- `~/.claude/AGENTS.md` is refused. Claude has no user-level `AGENTS.md`: it reads that file only
  as an ancestor project `.claude/AGENTS.md` for launches under home, beside `~/.claude/CLAUDE.md`,
  and Grok loads both. Use `~/.claude/CLAUDE.md`.
- Grok's named files directly in `~/.grok` or `$GROK_HOME` (`AGENTS.md`, `CLAUDE.md`, `AGENT.md`,
  `CLAUDE.local.md` and their spellings) are refused. Grok loads them, but its documented user rule
  locations are `~/.cursor/rules/*.mdc` and `rules/*.md`. Use `~/.cursor/rules/mdmanager.mdc`.
- Antigravity's named files `AGENTS.md` and `GEMINI.md` directly in `~/.gemini`,
  `~/.gemini/config` or `~/.gemini/config/rules`, in any letter case, are refused; see
  [Antigravity](antigravity.md#global-target). Use `~/.gemini/config/rules/mdmanager.md`.
- Section IDs and expanded target paths are unique.
- `[targets.*]` is the shared catalog. Each Profile names a non-empty subset of those Targets.
  Lists are non-empty and duplicate-free; unknown Target keys fail.

Apply writes only the active Profile's Targets and never deletes a file.
The TUI edits only `[ui].theme` and `[ui].render`; agents edit compositions and use `render`, `status`, and Apply.

Apply owns regular files. Configure canonical paths; approve external symlink aliases
separately. mdmanager only reports aliases. Configured symlinks are unmanaged or changed and
require replacement review.

Apply saves ownership per target, sequentially. Failure keeps prior writes and active Profile;
activation needs all writes and its final save. Fix the I/O error; retry `mdmanager apply PROFILE`.
A failed state save may leave unowned/changed output, even with matching bytes. Review the diff
and preserve edits, then approve replacement or use `mdmanager apply PROFILE --force`;
protected output is backed up first. Never edit state to bypass ownership protection.

### Retired files

When a Target leaves the catalog or the active Profile, moves to another path, or its ID is reused
for another path, mdmanager keeps the ownership record of the file it wrote. Without a valid active
Profile (the Profile was removed, or no Targets remain) every record is retired. `status`,
`doctor` and `apply` list each retired file by path: `unchanged`, `changed` or `missing` against
the recorded hash, or `unreadable` when mdmanager cannot read it. `status` and `doctor` exit
non-zero until you settle it, on each machine whose state holds the record:

- Delete the file yourself if no runtime should load it. The next `mdmanager apply` clears the
  record of a missing file, also when no Targets remain; `mdmanager release PATH` does too.
- Keep it as your own with `mdmanager release PATH`, which removes only the record.

A Target that writes a retired record's path takes the record over: the file counts as mdmanager's
while its bytes match the recorded hash, so renaming a Target keeps ownership.

## Using the library across machines

mdmanager reads the library installed on the current machine. It does not sync files between
machines or select a Profile from the hostname. Your dotfiles repository or installer distributes
`mdmanager.toml` and `sections/`; each machine chooses its own active Profile.

On a fresh machine:

1. Install mdmanager.
2. Clone your dotfiles repository and copy or link its personal library into `~/.mdmanager/`.
   Keep the generated `.gitignore` with the library so `projects/`, `state/`, and `backups/`
   remain machine-local.
3. Apply the Profile defined for this setup. Installing the binary alone does not make your
   existing Profiles available. `mdmanager init` creates a starter library; skip it when restoring
   your existing library.

For example, if the cloned library is at `~/dotfiles/mdmanager`, defines a `vps` Profile, and
`~/.mdmanager` does not yet exist:

```sh
ln -s "$HOME/dotfiles/mdmanager" "$HOME/.mdmanager"
mdmanager apply vps --yes
mdmanager status
```

Successful Apply records `vps` as this machine's active Profile in local ownership state.
Another machine can apply a different Profile from the same library.

To distribute later edits, commit and push the shared configuration and Sections. On each affected
machine, pull those changes (or rerun the installer that copies them), then review and apply:

```sh
git -C "$HOME/dotfiles" pull --ff-only
mdmanager apply
mdmanager status
```

With no Profile argument, Apply uses that machine's recorded active Profile and prompts before
writing changes. Pulling the library alone does not update deployed instruction files; Apply is
required on each machine. An unattended installer can use `mdmanager apply vps --yes` explicitly.

## Committed project composition

An opted-in Git repository keeps this source beside its generated root files:

```text
.mdmanager/
  project.toml
  sections/
    common.md
    claude-code.md
AGENTS.md
CLAUDE.md
```

```toml
format = 1

[[sections]]
id = "common"
name = "Common"
path = "sections/common.md"

[[sections]]
id = "claude"
name = "Claude"
path = "sections/claude-code.md"

[targets.agents]
sections = ["common"]

[targets.claude]
sections = ["claude"]
```

`AGENTS.md` is the default Project target; declare `claude` only for Claude-only instructions or a
repository that already has a `CLAUDE.md`. Beside an `agents` target, `CLAUDE.md` renders as an
`@AGENTS.md` line followed by the `claude` Sections, and its list may be empty for an import-only
file. Claude loads `AGENTS.md` once through the import; Grok does not expand imports and loads both
files. So that neither gets a Section twice, `CLAUDE.md` leaves out every Section the `agents` target
also lists. `project check` reports such a listing, names the fix, and exits non-zero; mdmanager
never rewrites the manifest.

Project Section paths are relative to `.mdmanager/` and must resolve inside it, so a clone renders
the same bytes; symlinks leading outside, including a symlinked `sections/` directory, are
rejected. The `agents` and `claude` targets map to root `AGENTS.md` and `CLAUDE.md`. Lists are
duplicate-free and non-empty, except the import-only `claude` list. One Section is preserved byte-for-byte; multiple Sections are joined
with one blank line. Symlinked targets are rejected.

## Local Instructions

Local Instructions reuse personal Section IDs. Their composition is keyed by the repository's common
Git directory under `~/.mdmanager/projects/`.

```text
~/.mdmanager/projects/<repository-id>/
  local.toml
```

```toml
format = 1

[targets.agents]
sections = ["common"]

[targets.claude]
sections = ["common", "claude"]
```

The `agents` composition renders `AGENTS.override.md`; `claude` renders `CLAUDE.local.md`.

The agent authors or selects a personal Section, then creates or adopts the Local composition. It can
edit each ordered list to add Sections. Missing referenced Sections make the composition invalid.

Do not hand-edit `~/.mdmanager/state/`. Global backups are in `~/.mdmanager/backups/`.
Invalid `overlays.toml` blocks writes; use your valid copy or recover manually.
Global writers (`apply` and `doctor` repairs) serialize through `state.lock` in
`~/.mdmanager/state/`; a reviewed plan is checked again under the lock and refused if another
apply changed it first.
Local has no backup or repair; `doctor` repairs Global only. Local writers in the same
repository (including linked worktrees) serialize through `overlays.lock` beside
`overlays.toml`. Waiting begins after review; the plan is checked again under the lock.
Read-only inspection creates no lock. The lock coordinates mdmanager writers, not
external editors, and does not make output, Git exclusion and state writes atomic.

After a Local I/O failure, inspect the output, common Git `info/exclude`, and
`overlays.toml` before retrying. Preserve copies of all three and stop other Local
writers before manual recovery:

- If only the exclusion was written and the output is unchanged, remove the I/O
  obstruction, review a fresh plan, and retry. The existing exclusion is now treated as
  user-owned and will remain after restore; remove that exact line manually only if it
  is no longer needed by any worktree.
- If the output was written but ownership was not saved, status reports an external
  managed output or no owned disable. Apply/disable refuses to claim it on retry.
  Preserve any subsequent user edits. Reconcile the output manually (remove only the
  known empty Pi suppression, or remove only the selected logical source string from
  Claude's `claudeMdExcludes`; retain all unrelated settings). For a managed output,
  move it aside for comparison before reviewing a fresh Apply. Do not adopt a partial
  output merely to bypass the refusal. A failed adoption can also leave `local.toml`
  without ownership; preserve that composition and move the unowned output aside
  before reviewing Apply.
- If restore replaced or removed the output but exclusion/state persistence failed,
  the recovery record remains. Status reports missing or modified suppression and
  ordinary restore refuses. Do not recreate an output from stale recovery content over
  user edits. Manually finish only the recorded suppression removal, retain exclusions
  still needed by other worktrees, and remove only that operation's ownership entry
  from `overlays.toml` after its output and exclusion effects are reconciled. Preserve
  every unrelated entry. This is the exceptional manual state recovery path; there is
  no automatic rollback or Local repair command.

Restore validates recorded destinations and source ownership without requiring the source
file or directory still to exist. Claude ownership is shared across the repository's
worktrees and can be restored even after removing the originating linked worktree;
its recorded source and original settings must reproduce the saved output hash.
Pi and managed outputs belong to their recorded worktree. If deleting a Pi source
directory also removed its override, status reports it missing and restore requires
the manual state recovery above; it does not recreate the directory or output.
Invalid destinations are
refused, never rewritten. Claude settings must be an ordinary file: resolving and
dangling symlinks are refused during review, Apply and restore.
Context runtime settings remain outside these manifests.

## Sharing a personal Section

A committed project never references `~/.mdmanager/`. Copy personal Markdown into
`<repo>/.mdmanager/sections/` and declare it in `project.toml`; the copy no longer synchronizes.
