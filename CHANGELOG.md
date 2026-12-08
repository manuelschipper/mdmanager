# Changelog

## mdmanager 0.6.0 — Dec 7, 2026

- **Grok and Antigravity guides on mdmanager.dev** — the website's documentation sidebar now links
  the Grok and Antigravity guides, which were built but reachable only from the index, and the
  README and homepage list Grok among the supported runtimes. The guides now describe Antigravity's
  hooks and plugins wherever they described Grok's hooks, and `mdmanager docs` lists the runtime
  topics in the order `context --runtime` accepts them.
- **Cursor support removed** — mdmanager no longer models the Cursor editor, which Grok Build
  replaces: `mdmanager context --runtime cursor`, the TUI's Cursor editor runtime, `mdmanager init
  cursor`, the `.mdc` rule renderer and the `cursor` docs topic are gone. A Global catalog that
  still has a `.mdc` target under `.cursor/rules` now fails validation; remove that `[targets.*]`
  table and its entry in every Profile. A rule an earlier version deployed, such as
  `~/.cursor/rules/mdmanager.mdc`, is left on disk; delete it yourself if Cursor no longer needs
  it. Grok's reading of `~/.cursor`, `.cursor/rules`, `.cursorrules` and Cursor hooks is unchanged.
- **Antigravity hooks and plugins in Context** — `mdmanager context --runtime antigravity` and the
  TUI now list the hook files an Antigravity session reads (`~/.gemini/config/hooks.json`, each
  dot directory's `hooks.json` along the walk and in the `personal_customization_dir`, and each
  enabled, unshadowed plugin's root `hooks.json`), each hook with its name, `enabled`, event,
  matcher, command and working folder, and the order `agy` runs them in: by hook name across
  files (`HOOK RUN ORDER`, JSON `hook_run_order`). `~/.gemini/hooks.json`, the legacy
  `~/.gemini/antigravity-cli/hooks.json`, plugin `hooks/hooks.json` and hooks of off or shadowed
  plugins show as not run, and workspace hooks as held back until the launch directory is
  trusted. Warnings cover a command that runs more than once per event (with the count), a file
  `agy` silently drops (invalid JSON, wrong field types, non-command hooks, a missing command, a
  matcher group under a flat event), flat entries under tool events, matchers that never match a
  tool (Claude names, legacy `view_file`-style names, case or partial names, invalid regular
  expressions), imported Gemini CLI hooks, and a legacy hooks file that `agy`'s next start would
  move over the shared one. A new `PLUGINS` section (JSON `plugins`) lists each plugin's route,
  on/off state and why, shadowing, import source, rules with trigger and startup flag, skills and
  hook names. mdmanager only reads these files; the TUI resolves them on its reload worker and
  watches every hook file.
- **Antigravity duplicate-instruction warnings** — Context and `mdmanager status` now warn when
  the same instructions reach an Antigravity session twice, which agy never deduplicates by
  content: `GEMINI.md` and `AGENTS.md` with the same text, the same Sections in several home or
  project files, hard links, a `user_global` file linked from a rule, plugin rules repeating
  another file, `model_decision` rules listing the same description, and `@[label](path)`
  includes. Each file is compared as agy sends it, with includes expanded one level and then cut
  at 24,000 bytes, so an include of `~/.claude/CLAUDE.md`, of a rule agy also loads, or of the
  same file twice is caught, and text the cut drops is not. The warning names the include's file
  and line and the included file's owner, such as Claude's user instructions or a Global target.
  Plugin warnings name the plugin and, for a plugin in `~/.gemini/config/plugins/`, its
  `agy plugin import` source or `migrate-agent-settings` origin and `agy plugin disable <folder>`
  as a fix. `mdmanager status` also warns when it cuts an oversized Global target. Rules that do
  not load at startup are not compared, and symlinks Antigravity loads once are not duplicates.
- **Antigravity Context runtime** — `mdmanager context --runtime antigravity` and the TUI runtime
  picker now cover Antigravity (the `agy` CLI; the IDE and 2.0 App are
  documented to read the same files). Context lists sources in the prompt order agy 1.5.25 sends:
  the `user_global` files in `~/.gemini`, enabled plugin rules, then the walk's `AGENTS.md`,
  `GEMINI.md`, `.agent`/`.agents`/`_agent`/`_agents` rules and `rules.json` entries with home
  rules by depth. It reads rule triggers from YAML frontmatter (`model_decision` loads when
  relevant, `glob` and `manual` on demand, a missing or invalid trigger is excluded, a file with
  no text shows as empty), plugin enablement and same-name
  shadowing, and shows a second path to a loaded file as "same file as …". Workspace sources show
  as held back while the exact launch directory is not in `trustedWorkspaces`, with a note that
  `agy -p` loads them anyway. Warnings cover the 24,000-byte per-file cut, the ~20,000-token rules
  budget and rule files that leave the Git root. See `mdmanager docs antigravity`.
- **Antigravity Global target** — `mdmanager init antigravity` configures
  `~/.gemini/config/rules/mdmanager.md`, a rule the Antigravity CLI `agy` loads in every folder
  (the IDE and App document the same location) and no other supported runtime reads. Any `.md`
  file directly in `~/.gemini/config/rules`, other than `AGENTS.md` and `GEMINI.md`, is a valid
  Global target and renders with `trigger: always_on` frontmatter, without which Antigravity drops
  the rule. `apply` and `status` warn when the rule exceeds 24,000 bytes after its frontmatter,
  where `agy` truncates it. `~/.gemini/GEMINI.md`, which Gemini CLI also reads, the other
  `user_global` files `~/.gemini/AGENTS.md` and `~/.gemini/config/{AGENTS,GEMINI}.md`, and the
  standalone `~/.gemini/config/rules/{AGENTS,GEMINI}.md` are refused in any letter case with the
  rule path to use. Antigravity needs no Project target: it loads the root `AGENTS.md` and never reads
  `CLAUDE.md`.
- **Duplicate-instruction warnings for every runtime** — Context now warns when Claude, Codex,
  the Cursor editor or Pi load the same instructions twice at startup, as it already did for Grok:
  identical text, shared Personal or Project Sections, or shared paragraphs of at least 40 bytes.
  For example, a copy of `~/.claude/CLAUDE.md` at `~/.claude/AGENTS.md` loads twice in Claude under
  home. A Claude `@` import counts as the imported file loading once, not as a duplicate of its
  importer. Each warning starts with `Duplicate instructions:` and names a fix that fits its files,
  such as `claudeMdExcludes` or an `@AGENTS.md` line for Claude. The warnings appear in the
  Context summary, JSON and TUI warnings row, and `mdmanager status` prints them for each runtime
  that loads a Global target in the current directory. The Grok wording changed to match, and the
  separate Claude symlinked-`CLAUDE.md` warning is now one of these.
- **Claude local disable names its Grok gap** — `mdmanager local disable claude` writes
  `claudeMdExcludes`, which Grok ignores, so a file Grok loads keeps loading there. The plan and
  the success output now say so and name Grok's own options: the repository's root `.gitignore`,
  or `[compat.claude] agents = false` in `~/.grok/config.toml` for `.claude/CLAUDE.md` and
  `.claude/CLAUDE.local.md`. What disable writes is unchanged.
- **Rebrand to mdmanager at mdmanager.dev** — the product is now named mdmanager everywhere:
  TUI titles (`mdmanager · Library`), status labels (`existing · not managed by mdmanager`),
  errors, help and bundled docs. The website and installer moved to `https://mdmanager.dev`;
  install with `curl -fsSL https://mdmanager.dev/install | sh`. The old domain redirects there.
  The `/demo/` clips, README GIF and README/social screenshot are re-recorded under the new
  name, with a demo Project whose `CLAUDE.md` imports `AGENTS.md`.
- **Faster TUI runtime switches** — switching the Context runtime draws the new load chain as
  soon as the reload worker resolves it, instead of after the session's 100 ms input poll timeout,
  and a switch that finds no disk change reuses the Git answers the watch already trusts instead
  of starting Git again. In a small repository a debug build now settles a switch to Codex, Pi or
  Grok in about 15 to 25 ms, down from about 115 ms, without flashing "checking instructions…"; a
  runtime that takes longer than one frame still shows that state. Finished reloads and Claude
  subfolder scans also appear within a frame; idle CPU use is unchanged.
- **Grok Global target only in rules** — a Global target at a Grok named file directly in
  `~/.grok` or `$GROK_HOME`, such as `~/.grok/AGENTS.md` or `~/.grok/AGENT.md`, is now refused with a message naming `~/.grok/rules/mdmanager.md`.
  Grok loads those named files but does not document them, so `~/.grok/rules/*.md` is the only
  Grok Global target path. Move an existing `[targets.grok]` path there. Context still reports
  `~/.grok/AGENTS.md` when it exists.
- **Faster `mdmanager context` scans in Git repositories** — one scan now asks Git each worktree
  question once. Grok's folder trust skips the main-worktree lookup when it trusts the folder
  directly, and the lookup skips Git's second confirmation when the folder is its own main
  worktree. In a small trusted repository `context --runtime grok` runs one Git process instead of
  seven (65 ms to 13 ms median) and `--runtime claude` drops from 134 ms to 22 ms. Output is
  unchanged.
- **Context page layout at 80x24 and wide** — a source's About box now grows to fit its wrapped
  fields while Contents keeps room, and wrapped values hang under their value column. When the
  fields still do not fit, such as a long `paths` list or many imports, the last row counts the
  hidden rows and **a** opens every field in a scrollable panel. Status names the state
  (`excluded`, `skipped`, `path filter`) and Why alone gives the reason, instead of both repeating
  it. The Grok hook overlay hangs a wrapped `Hook` value the same way and widens to its longest
  line, up to the screen width, and the hook file preview beside the list shows JSON raw with its
  indentation in Markdown mode too, in the same margin as instruction previews, with wrapped lines
  continuing at that margin. Home's Global rows fit their paths to the row width, shortening a
  long path from the start, so every status stays whole at 80 columns.
- **Claude double load of a symlinked user CLAUDE.md** — when `~/.claude/CLAUDE.md` is a symlink
  resolving to the same file as an `AGENTS.md` that Claude also loads as a project file, such as
  `~/.claude/AGENTS.md` for a launch under home, `mdmanager context --runtime claude` now lists both
  files at startup and warns that Claude loads the same text twice. It previously reported one
  source. A regular user `CLAUDE.md`, even one a project `AGENTS.md` links to, and an `@AGENTS.md`
  import in the user `CLAUDE.md` still load once.
- **Local CLAUDE.local.md guidance names Grok** — the TUI's missing `CLAUDE.local.md` page, the
  `mdmanager local apply` plan for the `claude` composition and the setup guide now say that Grok
  loads `CLAUDE.local.md` too unless a `.gitignore` rule ignores it, since Grok does not honour the
  `.git/info/exclude` rule mdmanager writes.
- **Grok Global target** — `mdmanager init grok` configures the Global target `grok`, the user
  rule `~/.grok/rules/mdmanager.md` (under `$GROK_HOME` when set), with its own Section list per
  Profile. Grok loads every top-level rule there in every folder, trusted or not, and no other
  runtime reads it, so Grok gets its Global instructions without borrowing Claude's. Any `.md`
  file directly in `~/.grok/rules` or `$GROK_HOME/rules` is now a valid Global target path; it
  renders plain Markdown, since Grok ignores rule frontmatter.
- **Grok Claude-compat warning** — while Grok loads both a Global Grok rule target (from any
  Profile) and `~/.claude/CLAUDE.md` (`[compat.claude] agents` on), `mdmanager context --runtime
  grok`, the TUI's Grok Context page and `mdmanager status` warn that Grok gets both Global
  compositions and name the fix: `[compat.claude] agents = false` in `~/.grok/config.toml` or
  `GROK_CLAUDE_AGENTS_ENABLED=0`. The warning follows Grok's load model, so an unapplied rule or one
  outside the current `GROK_HOME` gets none. mdmanager never edits Grok's configuration.
- **Project CLAUDE.md imports AGENTS.md** — when a Project declares both targets, the rendered
  root `CLAUDE.md` is an `@AGENTS.md` line followed by only the `claude` target's Sections, and
  that list may be empty for an import-only file. Claude loads `AGENTS.md` once through the import,
  and Grok, which loads both files without expanding imports, no longer gets shared Sections twice.
  Existing `CLAUDE.md` files go out of sync until applied. A `claude` target that also lists
  `agents` Sections renders without them; `project check` reports the listing, names the fix and
  exits non-zero, `project apply` warns, and the TUI marks the `CLAUDE.md` row and shows the fix on
  its page. The manifest is never rewritten. Adopting
  `CLAUDE.md` beside a managed `agents` target requires it to start with `@AGENTS.md`. Project
  apply's displaced-`AGENTS.md` warning now relies on that import.
- **AGENTS.md is the default Project target** — `mdmanager project create` and `project adopt`
  default to `agents`, and the TUI no longer lists a missing root `CLAUDE.md` as an expected file.
  A Project `CLAUDE.md` is written only when asked for or already present.
- **`~/.claude/AGENTS.md` is refused as a Global target** — Claude has no user-level `AGENTS.md`:
  it reads that file only as an ancestor project `.claude/AGENTS.md` for launches under home,
  beside `~/.claude/CLAUDE.md`, and Grok loads both. Loading a manifest with that target path now
  fails with the reason; use `~/.claude/CLAUDE.md`.
- **Instant Context runtime switches** — Left/Right and the runtime picker no longer resolve the
  new runtime's load chain on the TUI input thread (about 170 ms for Claude on a large home). The
  page switches at once and shows **checking instructions…** while the reload worker resolves it;
  only the result for the runtime still selected is shown, so rapid switching never displays a
  previous runtime's chain.
- **Grok hook sources in Context** — `mdmanager context --runtime grok`, its JSON (`hooks`) and the
  TUI's Grok Context page list the hook files Grok Build runs in the launch directory, in Grok's
  order: `config.toml`, `$GROK_HOME/hooks/*.json`, Claude's `settings*.json`, Cursor's
  `hooks.json`, project files from the workspace root down, and enabled plugins. Each file shows
  its origin and every event and command, and says why a hook does not run: folder trust, a
  `[compat.claude] hooks` or `[compat.cursor] hooks` cell, Cursor's own entries while
  `[features] cursor_hook_entries` is off, a plugin that is off or hidden by a higher-priority plugin
  of the same name, a handler or matcher Grok refuses, a Claude `SessionStart` matcher such as
  `startup|resume` that never fires under Grok, or a later copy of a command that earlier copies
  always take. Grok runs a repeated command once per call, from the first copy whose matcher
  selects it, and Context notes a later copy that still runs for the remaining calls. Plugins come
  from `.grok/plugins` and `.claude/plugins` in the workspace root and home, installed plugins and
  `[plugins] paths`. Context warns when Claude or Cursor hooks run under Grok, which
  they cannot tell unless they check `GROK_AGENT` or `GROK_HOOK_EVENT`, and names the file a
  duplicated command runs from. The TUI reads hook files on its reload worker and reloads when
  hook files or plugin folders change. mdmanager reports hooks only and never edits hook settings.
- **Grok Context runtime replaces Cursor CLI** — `mdmanager context --runtime grok` and the TUI's
  **Grok** runtime report what Grok Build 2.0.9 loads: named files, `.claude/CLAUDE*.md` and
  top-level `*.md` rules from `$GROK_HOME`, `~/.claude`, `~/.cursor` and `extra_rule_dirs`, plus
  project files from the Git root to the launch directory. Sources are listed in prompt order,
  project files before home files. Files that folder trust, `.gitignore`, out-of-repository
  symlinks or a `[compat.claude]`/`[compat.cursor]` cell keep out stay listed as excluded with the
  reason, and Context warns when identical text, shared Personal or Project Sections, or shared
  paragraphs reach Grok twice. The TUI shows warnings in one row above the sources; Enter lists
  every warning. The `cursor-agent`
  runtime is removed and `--runtime cursor-agent` is refused; `mdmanager docs grok` documents the
  model and its compatibility cells, and `mdmanager docs cursor` now covers only the editor.

## mdmanager 0.5.1 — Nov 23, 2026

- **Tabbed demo clips** — `/demo/` on mdmanager.ai, linked from the homepage, shows the demo
  as five short numbered scenes (Context, Library and Profiles, live reload, review, apply)
  instead of a one-minute video. The tabs are bordered buttons, and the demo plays through
  the scenes by itself, with a progress line on the current tab, until the visitor picks a
  scene, which then loops; with reduced motion the current scene loops instead. Each clip
  plays in the site's theme and loads only when its tab is selected, as AV1 WebM where
  that is smaller than the MP4 and the browser supports it. The recording now shows Cursor beside Claude, Codex and Pi, and the
  README GIF is the review scene.
- **Project Section links** — Open Project Sections show the loader's diagnostic when a link
  leaves `.mdmanager/`. Edits to an outside destination no longer reload the Section view,
  and restoring a contained file brings its contents back.
- **Home subfolder scan status** — Claude subfolder scans run at launch and after disk reloads
  to keep Home's nested-source count current. Home shows **checking subfolders** only during
  a scan.
- **TUI watches relevant inputs** — Unrelated files in the shared mdmanager directory and
  Codex fallbacks outside its resolved project chain no longer trigger reloads. Quiet checks
  reuse unchanged worktree directory listings, and Claude subfolder scans reuse the refresh's
  Git topology.
- **Responsive TUI during file churn** — Watch checks and refreshes run off the input thread, so
  keys and drawing no longer stall while files change. Creating, editing or deleting files no
  instruction discovery reads, such as build logs, caches or editor swap files, no longer
  reloads or shows **Updated from disk**. A refresh starts about 4 Git processes instead of
  about 27, quiet checks start none, and finished subfolder scans and document opens no longer
  rerun discovery.
- **TUI scrolling keeps up with key bursts** — The TUI applies every queued key before drawing
  once, and caches each document's parsed lines and wrapped rows so a draw renders only the
  visible rows, even inside a very long line. Held arrows and trackpad scrolling on long
  documents no longer trail behind after the keys stop, search no longer rewraps the document
  for every match, and a quiet screen is no longer redrawn every 100 ms.
- **Context About and timer rendering** — Context caches the visible About layout so long import
  lists no longer slow document scrolling. Clipped or covered scan spinners, line highlights,
  and transient status messages no longer send empty timer frames to the terminal.

## mdmanager 0.5.0 — Nov 12, 2026

- **Claude exclusions and AGENTS.md** — Context ignores excluded `CLAUDE.md`,
  `.claude/CLAUDE.md`, and `CLAUDE.local.md` when deciding whether `AGENTS.md` loads, including
  subfolder instructions. Apply warnings use the same resolution.
- **Claude plugin ID** — Context reads `cc-plugin-agents-md@builtin` as well as the old
  `agents-md@builtin` ID for Project instructions and plugin enablement, so settings written by
  newer Claude Code versions are read correctly. The new ID wins within one settings file.
- **Claude subfolder filename casing** — Context discovers differently cased `CLAUDE.md`,
  `CLAUDE.local.md`, and `AGENTS.md` when the filesystem resolves their canonical names to the
  same directory entries, without following symlink aliases. Paths retain their on-disk casing,
  imports are listed, and imported files appear once.
- **Project Claude instructions warn about AGENTS.md** — Project apply now warns before creating
  `CLAUDE.md` would stop Claude reading a loaded `AGENTS.md`. Project and Local apply suppress the
  warning for files imported by the rendered content and suggest an import or the
  `claude-md-and-agents-md` Project instructions setting to keep them loaded.
- **Claude Section filenames** — Project create and adopt, configuration examples, and demo examples
  use `sections/claude-code.md` with Section ID `claude`, so Claude does not load Section source files
  as nested instructions on case-insensitive filesystems. Existing manifests keep their stored paths.
- **Local Claude filename casing** — Local disable accepts differently cased `CLAUDE.md`,
  `CLAUDE.local.md`, and `AGENTS.md` when the filesystem resolves the canonical name to the same
  file and writes the canonical filename Claude matches. Status and restore work after deleting
  the source. Context matches exclusions case-sensitively against canonical instruction names,
  resolving absolute pattern directories while preserving filename case. Symlinked instructions
  match their link path; rules also match their resolved target.
- **Managed Claude instructions** — Context warns when a managed settings file or drop-in injects
  non-empty `claudeMd` instructions, naming the file without displaying the instruction text.
- **Claude instruction warning coverage** — Project and Local apply warn when replacing a Claude
  file removes an AGENTS.md import, including a symlink, and follow indirect imports up to four
  hops to avoid false warnings. Project apply also checks a managed AGENTS.md, even before that
  file exists, suppressing its warning when the Claude target includes every Section of the agents
  target. Canonical paths prevent false or duplicate warnings for differently cased filenames.

## mdmanager 0.4.0 — Oct 19, 2026

- **Cursor Global target** — `mdmanager init cursor` adds a `cursor` Global target that renders
  `~/.cursor/rules/mdmanager.mdc` with an `alwaysApply: true` header. The Cursor CLI and editor
  load it for every project below your home directory, and no other runtime reads `.cursor/rules`,
  so your Profiles reach Cursor without leaking into Claude, Codex, or Pi. Global target paths may
  now also be a `.mdc` file under `.cursor/rules/`.
- **Cursor editor Context** — `mdmanager context --runtime cursor` now models the editor's bundled
  agent (Cursor 3.25.9), which shares the CLI's loader: it reads `.cursor/rules`, `AGENTS.md`, and
  the Claude files from the workspace folder up to the filesystem root. Unlike the CLI it keeps
  duplicate Markdown, and it reports `CLAUDE.md` and `CLAUDE.local.md` as uncertain because the
  editor loads them only when its third-party extensibility setting is on. Rules in your home
  directory show as `user rule`.

## mdmanager 0.3.0 — Oct 19, 2026

- **Cursor CLI runtime** — `mdmanager context --runtime cursor-agent` and the TUI's **Cursor CLI**
  runtime report what `cursor-agent` loads: `AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`, and
  `.cursor/rules/**/*.mdc` from every directory up to the filesystem root (including `~/AGENTS.md`),
  plus `.cursorrules` at the Git root, in the CLI's launch-directory-upward order. Files over
  100 KiB of decoded text show as partial, duplicates already loaded from a higher directory as
  `not selected`, and binary files and rules the CLI cannot parse as `excluded`. This follows
  observed `cursor-agent` 2026.10.16 behavior, which Cursor does not document. The `cursor` runtime
  is now labeled **Cursor editor**.

## mdmanager 0.2.0 — Sep 25, 2026

- **Claude reads AGENTS.md** — `mdmanager context --runtime claude` reports `AGENTS.md` and
  `.claude/AGENTS.md` the way Claude Code 2.1.277+ loads them: only when no `CLAUDE.md` or
  `CLAUDE.local.md` is on the launch path, or as `not selected` when one is. It follows the
  **Project instructions** setting and a disabled `agents-md` plugin, lists subfolder `AGENTS.md`
  files, and does not repeat an `AGENTS.md` that a `CLAUDE.md` imports.
- **Local Claude instructions warn about AGENTS.md** — `mdmanager local apply claude` warns when the
  new `CLAUDE.local.md` would stop Claude reading the repository's `AGENTS.md`.
- **Disable AGENTS.md for Claude** — `mdmanager local disable claude AGENTS.md` adds the file to
  `claudeMdExcludes` instead of rejecting it.
- **Claude settings scope** — Claude Context reads project `.claude/settings.json` only from the
  launch directory and `.claude/settings.local.json` from the repository (main checkout) root and
  then the launch directory, as Claude does, instead of from every ancestor. `claudeMdExcludes`
  patterns now also come from managed settings and match a symlinked file's resolved target.
- **Oversized Claude instructions** — instruction files over 4 MiB show as `excluded`, with their
  size, because Claude skips them.
- **HTML comments in Claude imports** — `@path` text inside block-level HTML comments is no longer
  listed as an import, matching Claude, which strips those comments.
- **Shared Local exclusions survive restores** — `mdmanager local restore` no longer removes a
  common `.git/info/exclude` rule that another linked worktree's mdmanager-owned output still
  relies on; ownership moves to that output. Previously a restore in one worktree could leave
  another worktree's private `AGENTS.override.md` unignored, so `git add .` could commit it.
- **Local status flags unignored outputs** — `mdmanager local status` warns, with the exact rule to
  add, when an owned Local output or disable exists but Git no longer ignores it.
- **Pi disable states its Codex effect** — the `local disable pi` plan says that the empty
  `AGENTS.override.md` also hides that directory's `AGENTS.md` from Codex, which selects the first
  existing file and then drops it when empty. mdmanager no longer probes `codex --version`.
- **Codex instruction discovery** — Codex Context matches Codex 0.156.1: the first existing project
  candidate in a directory wins even when empty (so an empty `AGENTS.override.md` hides
  `AGENTS.md`), while the global level still falls through empty files. Fallback names are
  validated and deduplicated, `project_root_markers = []` limits discovery to the launch
  directory, a zero `project_doc_max_bytes` loads no project instructions, and files after an
  exhausted budget are shown as not loaded.
- **Codex project trust** — projects marked `trust_level = "untrusted"` in the user Codex config
  show their project instructions as not loaded, as Codex skips them.
- **Pi worktrees and duplicates** — in a linked worktree nested inside its main checkout, Pi Context
  shows the main checkout's matching file as not loaded, as Pi does; a global file on the launch
  path is listed once.
- **Case-insensitive aliases** — one physical instruction file no longer shows phantom uppercase
  candidates such as `AGENTS.MD` on case-insensitive filesystems.
- **Serialized Global writes** — `mdmanager apply` and `doctor` repairs take an exclusive lock on
  `~/.mdmanager/state/state.lock`, so concurrent agents can no longer interleave target writes or
  lose ownership entries. A reviewed plan is checked again under the lock and refused if another
  apply changed the targets first.
- **TUI watches every Global target** — automatic reload now watches each configured Global target
  path, including custom locations, and Claude's managed-policy `CLAUDE.md`.
- **Project Sections stay inside `.mdmanager/`** — Project loading resolves Section paths through
  symlinks and rejects any Section, including one under a symlinked `sections/` directory, that
  resolves outside the repository's `.mdmanager/`, so committed compositions render the same bytes
  in every clone.
- **`init` follows runtime directory overrides** — `mdmanager init` writes Global targets under
  `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `PI_CODING_AGENT_DIR` when set, matching what Context
  inspects, and stops without writing when an override is outside HOME.
- **Context reports incomplete scans** — unreadable subfolder Claude instruction files appear as
  warnings in `mdmanager context` text and JSON, and the "load when relevant" count excludes files
  that won't load.

## mdmanager 0.1.0 — Sep 6, 2026

- **Binary installation** — Install verified Linux and macOS binaries for x86_64 and
  ARM64 from `mdmanager.ai/install`, with archives and SHA-256 checksums on GitHub Releases.
- **Release checks** — Run formatting, Clippy, Rust tests, installer verification, and
  website builds on Linux and macOS before publishing native release binaries.
- **Pi path aliases** — Disable and restore Pi instructions reached through a symlinked
  parent directory, including macOS temporary paths, without rejecting them as outside the repository.

- **Cross-machine setup** — Document how to install a shared personal library on a fresh
  machine, select its Profile, and pull and apply later changes while keeping ownership state local.

- **Markdown documents** — Render headings, lists, emphasis, code, and links in TUI documents
  and previews. Press `m` to switch to raw source; the saved UI preference reloads from disk.
  Source line numbers, line jumps, and search remain aligned; differences always stay raw.

- **Bundled docs** — Remove private page-size limits so documentation growth cannot
  panic when reading a topic in a debug build.

- **Website** — Add the mdmanager.ai homepage, with the existing documentation and release changelog rendered as static pages.
- **Workflow demo** — Re-record the README and website demo from a scripted Docker session: it now starts at the splash, walks Home, Context, the Library and two Profiles, shows a coding agent editing a Section shared by Claude, Codex and Pi, and reviews and applies the Global difference. The site plays a matching light or dark video with the narration beside it as page text; the README GIF carries the narration below the terminal.
- **TUI metadata and diagnostics** — Source About panels account for wrapped paths and
  compact the displayed path when needed to keep usage metadata and Contents visible.
  Empty Context views retain configuration warnings and scan failures.
- **Document search navigation** — Search reveals matches within wrapped lines and
  advances past the final match before wrapping, even at the bottom of a document.

- **Collision-safe Global backups** — Backup reservations use create-only persistence so
  overlapping replacements retain every recovery point.
- **Project creation safety** — Reviewed creation rejects newly introduced target symlinks
  and preserves intervening Section replacements when a manifest commit fails.

- **Recovery after source removal** — Local status and restore no longer require the
  disabled source directory to exist. Shared Claude settings can be restored after
  removing their originating linked worktree, preserving unrelated settings edits.

- **Local recovery and concurrency** — Validate owned destinations and Claude settings
  file types before mutation, serialize linked-worktree writers with an advisory lock,
  and report partial-write recovery guidance without claiming multi-file atomicity.

- **Context refresh dependencies** — Refresh detects main-worktree Claude exclusion settings and additions, edits, and removals in linked Claude and Cursor rule directories, including deeply nested external rules.

- **Reviewed Project writes** — Apply retains the displayed review and refuses changed
  targets or source paths before writing, including when using `--yes`.
- **Local ownership safety** — Managed outputs reject resolving and dangling symlinks.
  Local writes validate recovery records first; restore prepares settings and owned
  exclusion edits before changing files, and repeated Apply retains exclusion ownership.
- **Consistent TUI inspection** — Pages, search, and difference controls use explicit inspection snapshots, keeping file observations stable between reloads and reporting current refresh errors. Differences follow content comparison independently of deployment status, and Context diagnostics no longer depend on display wording.

- **Claude worktree settings** — Context uses the same Git-reported settings worktree as Local disables, including separate Git directories and submodules, and no longer reads settings from Git metadata parents.
- **Malformed rule headers** — Claude and Cursor rules with unterminated frontmatter are reported as ambiguous with a reason instead of inferring loading from incomplete metadata.

- **Runtime Context** — Inspect persistent Markdown instructions for Claude Code,
  Codex, Cursor, and Pi. Browse global and project sources with loading order,
  overrides, conditional rules, imports, exclusions, and truncation explained.
- **Reusable Sections and Global Profiles** — Compose shared Markdown into
  runtime-specific instruction files. Named Profiles let workstations and hosted
  agent machines use different global setups from a personal Section library.
- **Project and Local instructions** — Keep shared project compositions committed
  with the repository, and private repository instructions in ignored local files.
  Local compositions can reuse personal Sections across repositories.
- **Agent workflow and TUI review** — Point a coding agent to `mdmanager docs start`
  for instruction edits and CLI Apply. Use the TUI to browse sources and review
  differences; it reloads disk changes while preserving selection and scroll position.
- **Adoption and deployment checks** — Adopt existing instruction files while
  preserving their deployed contents. Render and diff before Apply, and check for
  source changes awaiting deployment or managed targets edited directly on disk.
- **Bundled guides and diagnostics** — Read setup, configuration, migration, and
  runtime guides through `mdmanager docs`. Use `mdmanager doctor` to diagnose Global
  configuration problems and repair invalid generated state.
