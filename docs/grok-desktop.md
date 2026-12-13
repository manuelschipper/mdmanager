# Grok Build desktop context

`mdmanager context --runtime grok-desktop` reports the instruction files the Grok Build desktop
app loads for a folder: the app that was Cursor and is still `/Applications/Cursor.app`. The
terminal app, `grok`, loads files its own way; see [Grok](grok.md). Of the home rule locations,
the two apps share only `~/.cursor/rules/*.mdc`. The desktop app never reads `~/.grok/rules`.

```sh
mdmanager context --runtime grok-desktop
```

The model follows desktop 3.33.23. Its rule loader, the `LocalCursorRulesService` in the app's
bundled agent daemon, was run offline against fixture folders, and Context lists what it returned.
How the agent then applies each rule type comes from the vendor's rules pages
(<https://docs.grok.com/build/agents-window/rules>), not from a run of the app. Points marked
*code-read* below were read in the app's code and not run. Context reads the files itself and never
starts the app. A later release can change this behavior.

## What loads

The app treats the folder you open as the workspace and walks from it up to `/`. In each folder it
reads, in this order:

1. `.cursor/rules/**/*.mdc`: `.mdc` files at any depth of the rules folder, in any letter case,
   hidden files included. Symlinks are followed. A `.md` file there is not read.
2. `CLAUDE.md` and `CLAUDE.local.md`.
3. `AGENTS.md`.

It also reads `.cursorrules` at the Git root (the workspace when there is no repository). The
vendor calls that file legacy, and the app always applies it.

Because the walk starts at the workspace, `~/.cursor/rules` and `~/AGENTS.md` load only for a
workspace inside your home folder. A repository elsewhere, such as on another volume, gets
neither.

### Rule types

The app types a `.mdc` rule by its frontmatter, read line by line, not as YAML. Only the bare
lowercase word `true` applies a rule always, and a byte-order mark before the header is fine. The
app keeps globs as written: `**/*.{ts,tsx}, **/*.js` is two patterns, the first with its braces,
`[*.rs, *.toml]` keeps its brackets, and `globs: []` is the pattern `[]`. Context shows the
patterns the same way. The terminal app reads globs differently; see
[Grok](grok.md#cursor-mdc-rules).

| Frontmatter | What the app does | Context lists it |
| --- | --- | --- |
| `alwaysApply: true` | Applies the text after the frontmatter in every chat | at startup |
| `globs`, without `alwaysApply: true` | Attaches the rule when a matching file is in context | when relevant |
| `description`, without either | Shows the agent the description; the agent reads the rule when it decides it applies | when relevant |
| Anything else, such as an empty header or `alwaysApply: "true"` | A manual rule: applies only when you mention it with `@` | excluded |
| No `---` header | Skips the file | excluded |

The app never cuts a rule or `.cursorrules`. It sends at most 100 KB of a named Markdown file,
then a truncation marker that names the file and its size; Context lists a longer file as
partial.

### Subfolders

In a Git workspace the app also reads the `AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md` and
`.cursor/rules/**/*.mdc` files in its subfolders, at any depth. Context lists them under
**Subfolder instructions**. The vendor documents that a subfolder `AGENTS.md` applies when the
agent works on files in that folder. Its documentation does not say whether an always-applied
rule from a subfolder's `.cursor/rules` applies outside that folder.

The subfolder walk enters hidden folders, such as `.hidden/AGENTS.md`, and skips:

- the contents of `node_modules`, `.git`, `dist`, `build`, `out`, `target`, `tmp`, `temp`,
  `logs`, `venv`, `__pycache__`, `.cache`, `.next`, `.turbo`, `.pnpm`, `.yarn`, `.vscode` and
  `.idea`, in any letter case (only `node_modules` and `target` were observed)
- folders that ignore files ignore (below)
- everything when the workspace is your home folder, or, on macOS, when it contains a protected
  home folder such as `~/Documents` or `/Volumes` (*code-read*)

### Ignore files

- **`.gitignore`, `.ignore` and `.rgignore`** steer only the folder walks, as ripgrep does: they
  keep the walk out of a folder they ignore below the walk's start, such as `sub/` for
  `.cursor/rules/sub/`. They never drop a `.mdc` rule or a subfolder's named file by name, and a
  repository that ignores `.cursor/` still loads its rules. They also apply outside a repository.
- **`.cursorignore`** in any folder above a named Markdown file (`AGENTS.md`, `CLAUDE.md`,
  `CLAUDE.local.md`) can hide it from the app: one in a subfolder of the workspace, such as
  `packages/a/.cursorignore` hiding `packages/a/AGENTS.md`, one at the workspace root, and one
  above the repository, such as `~/.cursorignore` (all observed). A `.cursorignore` hides a `.mdc`
  rule or `.cursorrules` only through a symlink whose target it ignores. Context names the
  `.cursorignore` that hides a file. The TUI reloads when a `.cursorignore` changes in the
  workspace, any folder above it, or, in a Git workspace, any of its subfolders.
- **Symlinks.** The app follows a symlink to a file named `*.md`, `*.mdc`, `*.markdown` or
  `.cursorrules` anywhere, and to any other file only inside the workspace (*code-read*). A symlinked
  `AGENTS.md` that points at a `.txt` outside the workspace is skipped.

## Duplicate instructions

The app drops some duplicates itself. Among the named Markdown files it would load, shallowest
folder first and `AGENTS.md` first within a folder, it drops a file when one it kept in the same or
an ancestor folder is the same file (a symlink or hard link) or has the same text once leading and
trailing whitespace is trimmed. It compares an oversized file with its truncation marker, so two
files that share only their first 100 KB both load. Context lists the dropped file as excluded and
names the copy the app keeps.

It never compares `.mdc` rules or `.cursorrules`. Context therefore warns, as for every runtime
(see [duplicate instructions](context.md#duplicate-instructions)), when the same instructions still
reach the app twice. Common causes:

- `~/.cursor/rules/mdmanager.mdc`, the Global `grok` target, and an `AGENTS.md` in your home folder
  or a project carry the same Sections. Keep those Sections in one of them.
- Two `.mdc` rules with the same text, or two paths to one rule: the app loads both.
- Named files with the same Sections but other text, such as a different title. Only identical
  trimmed text counts for the app.

Subfolder instructions and rules that load when relevant are not compared.

## Limits

- **User Rules.** Rules you write in the app's Settings are stored with your Grok Build account
  and sync between machines. mdmanager cannot read them, so Context neither lists them nor warns
  when they repeat a file.
- **Third-party configs.** The app reads `CLAUDE.md` and `CLAUDE.local.md` only while Settings →
  Chat → **Include Third-Party Plugins, Skills, and Other Configs** is on. It is on by default
  (*code-read*), and the app keeps the setting in its own storage, which mdmanager does not read.
  Context assumes it is on.
- **Not modeled:** team and global ignore lists, a rule's `metadata` (`scopedTo`, `environments`,
  `disabledEnvironments`), which Context ignores when it lists the rule by type,
  workspaces with several folders, and the order the app sends rules in.
- **Hooks, skills, plugins and MCP servers** of the desktop app are outside Context. `mdmanager
  hooks` does not report the desktop app's hooks.

## Managed files

The Global `grok` target, `~/.cursor/rules/mdmanager.mdc` (see [Grok](grok.md#managed-files)),
loads in the desktop app as an always-applied rule for every workspace inside your home folder.
mdmanager writes no other file the desktop app reads, apart from Project and Local `AGENTS.md`,
`CLAUDE.md` and `CLAUDE.local.md`.
