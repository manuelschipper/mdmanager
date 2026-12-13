# CLI

```text
mdmanager                                  Open the TUI
mdmanager tui                              Open the same TUI explicitly
mdmanager context [--runtime RUNTIME]      Explain persistent Markdown context
mdmanager context --runtime RUNTIME --json Emit machine-readable Context
mdmanager hooks [--json]                   Show whether each hook runs here, in every runtime
mdmanager docs [TOPIC]                     Read bundled documentation
mdmanager init [GLOBAL_TARGET...]          Create the Personal library and selected Global targets
mdmanager doctor                           Diagnose Global problems and repair invalid state
mdmanager status                           Report global deployment drift
mdmanager render PROFILE TARGET            Print a global document
mdmanager diff PROFILE TARGET              Show a global target difference
mdmanager apply [PROFILE] [--yes] [--force] Apply a Profile's targets
mdmanager release PATH [--yes]             Stop recording a retired Global file

mdmanager project create [TARGET] --from FILE [--yes]
mdmanager project adopt [TARGET] [--yes]
mdmanager project render TARGET
mdmanager project diff TARGET
mdmanager project apply [TARGET] [--yes]
mdmanager project check
mdmanager local status
mdmanager local create TARGET SECTION
mdmanager local adopt TARGET SECTION
mdmanager local render TARGET
mdmanager local diff TARGET
mdmanager local apply TARGET [--yes]
mdmanager local disable RUNTIME [SOURCE] [--yes]
mdmanager local restore RUNTIME [--yes]
```

`context`, `hooks`, `docs`, the TUI, and Project commands need no personal configuration. Context accepts
`claude` (default), `codex`, `grok` (the Grok Build terminal app), `grok-desktop` (the Grok Build
desktop app), `pi`, or `antigravity`; JSON reports the
same resolution details.

`init` accepts Global targets `antigravity`, `claude`, `codex`, `grok`, and `pi` and
creates exactly those targets without deploying them. `antigravity` is the always-on rule
`~/.gemini/config/rules/mdmanager.md`, which `agy` loads in every folder. `grok` is the
always-applied Cursor rule `~/.cursor/rules/mdmanager.mdc`, which the Grok Build terminal app
loads in every folder and the desktop app in every workspace inside your home folder (see
[Grok](grok.md#managed-files)). `apply PROFILE` writes that Profile's targets,
not every catalog Target. With no arguments `init` creates only the Personal Section library.

Project targets are `agents` (`AGENTS.md`, the default for `create` and `adopt`) and `claude`
(`CLAUDE.md`). Beside `agents`, the rendered `CLAUDE.md` is an `@AGENTS.md` import plus the
`claude` target's own Sections; Sections both targets list are left out of `CLAUDE.md`, and
`project check` exits non-zero until the `claude` list drops them. Local targets render
`AGENTS.override.md` and `CLAUDE.local.md`. `SECTION` names a Personal Section; Local compositions
reference it without copying its Markdown.

Non-interactive target writes require `--yes`. `init`, `local create`, and `local adopt` create only
owned sources. Local Apply never overwrites changed or unowned files. Resolve Local symlinks,
even dangling ones, before writes. Replacing changed, unowned, or symlinked Global targets requires `--force` and creates a numbered backup.

Project Apply rechecks reviewed targets before writing. On changes, review again. Recover via Git.

`status` also prints one `Hook problem:` line per [hook problem](hooks.md#problems) for a launch
in the current directory; hook problems never change its exit code.

`status`, `doctor` and `apply` also list [retired files](configuration.md#retired-files): files
mdmanager wrote that no target of the active Profile writes now.

`doctor` repairs only invalid generated state and never changes instruction targets. It restores a
uniquely matching Profile; otherwise it clears invalid ownership so Apply remains protected.

The CLI is the mutation interface and never creates symlinks. Agents should read
`mdmanager docs start`; the TUI never invokes write commands.

Use `mdmanager <command> --help` for exact arguments and `mdmanager docs context` for the boundary
between managed and observed context.
