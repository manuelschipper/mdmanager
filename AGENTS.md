# Agent instructions

## Keep the changelog current

Update [CHANGELOG.md](CHANGELOG.md) in the same change whenever you make a material
user-visible change: runtime discovery, instruction composition or deployment,
CLI or TUI behavior, or a documented workflow or limitation.

- Collect changes under `## Unreleased` at the top, with the newest release first.
  When cutting a release, rename that heading to
  `## mdmanager X.Y.Z — Mon D, YYYY`, using the version in `Cargo.toml`.
- Write one bullet per change: a **bold label** naming it, followed by a plain
  description of what changed and why a user would care. Use a technical voice.
- Internal refactors, trivial copy edits, and cosmetic cleanup need no entry
  unless they change observable behavior or performance.
- Keep entries for shipped releases unchanged.

## Contributor search map

Use these canonical domain terms when naming and searching. Start at the owner below;
[CLI dispatch](src/cli.rs) and [TUI App](src/tui/app.rs) wire them into the product.

| Concept | Owner and contract |
| --- | --- |
| Sections, Profiles, Targets | [section.rs](src/section.rs) owns `Section`, ID/path validation and `render_format_1`. [config.rs](src/config.rs) owns the Global catalog: Profiles order Section IDs for each Target. [scaffold.rs](src/scaffold.rs) owns `mdmanager init`: the starter manifest and each runtime's default Global target path. [deploy.rs](src/deploy.rs) owns Global target inspection, apply and deployment state. |
| Project / Workspace | [project.rs](src/project.rs): `Workspace` loads the repository's Project manifest and Section contents; `TargetView` carries the reviewed output. `PROJECT_TARGETS` and `target_filename` own root filename policy; `Workspace::render` owns the `@AGENTS.md` import that opens a Project `CLAUDE.md` beside `agents`, and `rendered_sections` leaves the `agents` Sections out of it. |
| Local / recovery | [local.rs](src/local.rs): `LocalRepository` owns machine-local compositions, disable/apply/restore, exclusion review and ownership. `RawState` is serialized data; conversion to `State` validates recovery relationships before mutation. [claude_settings.rs](src/local/claude_settings.rs) owns text-preserving Claude exclusion edits. |
| Context / Audit | [context.rs](src/context.rs): `Audit` describes one runtime's observed load chain, not a managed composition or a code review. `ContextRuntime` differs from Local's `DisableRuntime`. `PI_INSTRUCTION_CANDIDATES` owns Pi selection order; [duplicate_instructions.rs](src/context/duplicate_instructions.rs) owns duplicate-instruction warnings for every runtime (`duplicate_instruction_warnings`), fed by `Audit::duplicate_warnings` with each runtime's startup files (Claude adds its `@` imports) and reused by `status_duplicate_warnings`; [antigravity_duplicates.rs](src/context/antigravity_duplicates.rs) owns Antigravity's duplicate-check feed (`antigravity_loaded_instructions`: startup text expanded one level through `@[label](path)` includes and cut as agy cuts it, includes kept as `IncludedText` parts with owner naming, `model_decision` descriptions, plugin import origins and the home-folder-only `agy plugin disable` fix, `FileIdentity::Separate` copies); [antigravity.rs](src/context/antigravity.rs) owns the Antigravity model (`resolve_antigravity`: the walk, the two dedupe sets, plugin shadowing, triggers, `rules.json`/`plugins.json`, `trustedWorkspaces`, limits, the watch list `antigravity_watch_paths`, and the settings and manifests it consulted in `Audit::watched_files`, which the TUI watches); [antigravity_hooks.rs](src/context/antigravity_hooks.rs) owns read-only Antigravity hook reporting (`resolve_antigravity_hooks`, `AntigravityHookSource`, `antigravity_hook_run_order`, the file-dropping parse rules and matcher, duplicate, Gemini-import and legacy-migration warnings) and [antigravity_plugins.rs](src/context/antigravity_plugins.rs) the plugin inventory (`AntigravityPluginReport`) and the `import_manifest.json` reader `antigravity_plugin_imports`; `Audit::add_antigravity_hooks_and_plugins` attaches both from one `antigravity_plugin_scan`, which the TUI runs only on its reload worker; [grok.rs](src/context/grok.rs) owns the Grok model (`resolve_grok`, compatibility cells, folder trust, the `[compat.claude] agents` warning); [grok_hooks.rs](src/context/grok_hooks.rs) owns read-only Grok hook reporting (`resolve_grok_hooks`, `GrokHookSource`, plugin priority, per-call run-once duplicates, and the watch names `GROK_HOOK_FILES`/`GROK_PLUGIN_DIRECTORIES`); `Audit::add_grok_hooks` attaches it, which the TUI runs only on its reload worker; [git_worktree.rs](src/git_worktree.rs) owns shared main-worktree discovery. |
| Scan completion | [context_ui.rs](src/tui/context_ui.rs): `ContextUi` owns the scan receiver and `ContextScanStatus`; reload/runtime switches discard old receivers. A runtime switch leaves an empty `resolving` placeholder until App accepts the reload worker's audit for that runtime. App accepts completion and refreshes inspection. |
| Reload / snapshots | [reload.rs](src/tui/reload.rs) watches signatures and discovers `Observations` on its worker; App accepts only current results and sequences refresh. [git_worktree.rs](src/git_worktree.rs) `Topology` shares Git answers within a check. [inspection.rs](src/tui/inspection.rs) owns `InstructionInspection`, a refresh generation of observations, not an atomic filesystem snapshot. Pages consume accepted observations. |
| Browsing / document navigation | [library_view.rs](src/tui/library_view.rs) browses both Personal and Project Sections and Global Profiles; [managed_view.rs](src/tui/managed_view.rs), [context_view.rs](src/tui/context_view.rs) and [overview.rs](src/tui/overview.rs) own their pages. [document.rs](src/tui/document.rs) owns wrapping, search, line jumps and scroll state; App owns view history. |
| Atomic writes / ownership hashes | [config.rs](src/config.rs): `atomic_write` replaces, `atomic_create` refuses clobbering, and `sha256_hex` defines persisted ownership hashes. Scope owners validate authority and reviewed inputs before calling these primitives. |

For runtime discovery limitations, read the relevant [Claude](docs/claude-code.md),
[Codex](docs/codex.md), [Grok](docs/grok.md), [Pi](docs/pi.md), or
[Antigravity](docs/antigravity.md) guide.
For disable/restore support read [command recipes](docs/start.md#command-recipes); for reload boundaries and
theme behavior read [TUI](docs/tui.md). [DESIGN.md](DESIGN.md) describes module composition.

## Verification and data boundaries

Behavioral Rust tests are colocated in each owner's `mod tests`; App tests cover
cross-page navigation and refresh. [tests/cli.rs](tests/cli.rs) exercises the executable,
including read-only inspection, reviewed writes and recovery. Search test names with the
same feature terms as production. Keep prose in its product owner; assert behavior,
dynamic identities, output structure and actual byte contracts. Bundled docs are embedded
by [src/docs.rs](src/docs.rs); compare topic output with the owning Markdown source.

Build output stays under one profile. Never set `CARGO_PROFILE_*` or
`CARGO_INCREMENTAL` environment variables and do not pass `--release`: every
distinct profile value makes Cargo link a second full copy of every test
binary under `target/`, and each sddr worktree carries its own `target/`.

`Cargo.lock` is generated by Cargo. `tests/fixtures/`, SVG and binary assets are data;
`target/` is generated build output. Maintained Rust and documentation remain searchable
source, including inline tests and embedded guides.
