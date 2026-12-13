# TUI

Run **mdmanager** or **mdmanager tui** to open the terminal interface. It never changes instruction
content or applies compositions. Ask a coding agent to read **mdmanager docs start** and use the CLI
while the TUI reloads. UI controls save only theme and document rendering preferences.
The startup wordmark lasts 1.8 seconds; any key skips it. The `[ui] theme` in
`~/.mdmanager/mdmanager.toml` also reloads; an invalid name leaves the current palette unchanged.

## Home

Home keeps the centered overview:

1. Context
2. Hooks
3. Project Instructions
4. Local Instructions
5. Global Instructions
6. Library

The **HOOKS** row counts the hooks any runtime has here and their problems, such as
`HOOKS · 3 hooks · 2 problems` or `HOOKS · 2 hooks · all run`; it says **checking hooks…** for a
moment after launch. Enter opens the [Hooks](#hooks) page.

The Library group contains one **Browse Profiles & Sections** row. With no active Profile, the
Global heading says **no active Profile** and target rows say **not applied yet**.

An invalid Global manifest or deployment state opens a diagnostic inside the TUI instead of closing
the app. For a refused manifest it shows the problem, which says what to change, and the manifest
to edit; for deployment state it points the coding agent to **mdmanager doctor**. When the problem
is repaired, automatic reload closes the diagnostic. Esc returns Home. While the manifest is
refused, the Library row says the Personal library is unavailable, and the Project Library stays
browsable.

Global rows label each file mdmanager recorded writing by that record, never as **not managed by
mdmanager**: **managed by mdmanager** while the manifest is refused, and **retired** when no target
of the active Profile writes it now, such as a 0.5.x `~/.cursor/rules/mdmanager.mdc`. Each says
whether the file is **unchanged**, **changed**, **missing** or **unreadable** against the recorded
hash. Enter on a retired file shows its `mdmanager release PATH` fix.

The Home header always points coding agents at `mdmanager docs start`. Transient status replaces
that sentence briefly.

## Navigation

~~~text
Up/Down            select, or scroll one line
Shift+Up/Down      scroll a document by a page
Enter              inspect the selection
Esc                go back; from Home, quit
r                  choose the Context runtime
t                  search, preview, and save themes
Left/Right         previous/next Context runtime, or Hooks column
/                  search an open document
g                  go to a source line
m                  toggle Markdown rendering and raw text
d                  toggle a managed-target difference
p                  list every hook problem on the Hooks page
?                  contextual help
q or Ctrl+C        quit
~~~

Help overlays and mutes the current page, follows its position, and explains it; Esc returns.

## Theme picker

Press **t** from any page. Typing filters the catalog and Up/Down previews each theme immediately.
Enter saves the selection as `[ui] theme` in `~/.mdmanager/mdmanager.toml`; Esc restores the previous
palette without changing the file.

## Context Runtime picker

Press **r** on Home, in Context, or in an open source. Typing filters, Up/Down selects, Enter
chooses, Esc cancels. It stays usable as the runtime list grows and replaces the screen while
active.

## Context

Context resolves one runtime at a time. Wide terminals show the chain beside a non-focusable
preview; narrower ones stack it below when height permits, or show only the chain. Up/Down
selects, Shift+Up/Down scrolls the preview, and Enter opens the source full-screen.

Only startup sources are numbered to show load order. For Grok that is prompt order: project
files first, then home files. For Antigravity it is also prompt order: `~/.gemini` `user_global`
files, then plugin rules, then other rules by folder depth. Claude, Codex, Grok and Antigravity list their
hooks under **HOOKS** after the sources, one row per hook with its [status](hooks.md#statuses), and
Antigravity its plugins under **PLUGINS**; a hook's preview is the one the [Hooks](#hooks) page
shows, and Enter on a plugin shows its rules and contents. Conditional rules say when they load. Warnings share one row above
the sources: it shows the first warning, and Enter on it lists every warning.
Excluded, skipped, empty, truncated, and unreadable candidates stay visible with plain-language
reasons. Claude and Grok Build desktop subfolder files form an expandable **Subfolder Instructions** group; empty groups
are hidden.

Source metadata sits in a separate **About** border above **Contents**, so it cannot be mistaken
for Markdown. A symlink row shows where it points; About reports the link's ownership separately
from whether its resolved target is managed. When About has more rows than fit beside Contents,
its last row counts the hidden ones and **a** opens every field in a scrollable panel.

## Hooks

The Hooks page answers whether each hook runs in this folder, in every runtime whose hooks
mdmanager models: one row per hook, one column per runtime, each cell the hook's
[status](hooks.md#statuses) in that runtime. `—` means the runtime lacks that hook; `none` means it
has no hooks at all. The problem count and each problem sentence follow the grid; when more hooks
than fit scroll above it, the count stays in view and **p** lists every problem.

Up/Down selects a hook and Left/Right a runtime. The selected cell's preview shows its status,
each problem sentence with its fix, every copy with its file, origin, event, matcher, command,
reason and fix, then the files' contents. Wide terminals show it beside the grid, tall ones below
it; at 80x24 Enter opens it full-screen. When the grid does not fit with whole status words and at
least 12 columns of hook names, status words shorten (`held` for held back, `never` for never
fires, `foreign` for runs (foreign), `unapprv` for not approved) and Antigravity's column is headed
`Agy`; hook names are cut last. mdmanager never edits hooks; ask your coding agent for the fix.

## Documents

Documents and previews render Markdown by default: styled headings, lists, emphasis, code, and
links. Press **m** to switch to raw source or back; differences, hooks, and plugins always stay raw. The choice saves
as `[ui] render` in `~/.mdmanager/mdmanager.toml` and reloads after external edits. Invalid values
keep the current mode. Rendering preserves source lines and paragraph breaks, including blank
rows for removed delimiters, so **g** and **/** still navigate to the matching source line.
Saving requires an existing valid mdmanager configuration, as with themes. If saving fails,
the toggle still changes this session and reports the error without creating configuration.

Full Markdown documents are left-aligned in a readable-width column. Dim line numbers and dividers
stay separate; wrapped continuations leave the gutter blank. Press **g** and a source line number
to center and briefly highlight it. Embedded previews remain unnumbered.

## Profiles & Sections

The Library opens every configured Profile, Personal Section, and current-project Section,
including unused Sections. Its compact panel groups them as **Profiles**, **Personal Sections**,
and **This Project**, with active badges, paths, and usage such as **not currently used**. A Profile
panel lists every catalog target; omitted rows are not in this Profile. Section
Markdown remains full-width. **d** opens a composition's difference. Browsing never activates or
applies anything; if a browsed Profile disappears, reload returns here.

## Managed compositions and differences

Opening a managed Project, Local, or Global target shows its generated document and ordered
Section sources, read-only; the agent edits sources and manifests through the CLI. Enter opens the
generated document or a Section.

When the generated composition differs from the target on disk, **d** opens one full-width unified
difference; there is no Apply action. When an agent applies the target, automatic reload closes an
open difference.

## Automatic reload

The TUI checks instruction Markdown, managed manifests and Sections, Claude, Grok (both Grok Build
apps, including the desktop app's `.cursorignore` files), and Antigravity rules, every hook file and plugin manifest the Hooks page read and whether each Claude
plugin install folder exists, whichever runtime is
selected, including the manifests of Grok plugins named by `[plugins] paths` or installed with
`grok plugin install`, and runtime settings that affect discovery, including Grok and Antigravity folder trust and, for Grok, the repository's root
`.gitignore`. Some new Antigravity files appear only on a later reload; see
[Antigravity](antigravity.md#limits-and-warnings). After a disk change it recomputes status and Context, preserving
the runtime, selected source, open view, and scroll position. Ordinary changes show a quiet
**Updated from disk** message for three seconds without moving focus; a new configuration or
deployment error opens its diagnostic. Recursive discovery reload is limited to Git worktrees.
Outside Git, known files still reload, but newly created nested instruction files appear after a
restart.
