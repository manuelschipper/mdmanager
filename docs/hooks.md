# Hooks

Hooks answers: "Are my hooks running in this folder, in every agent? If not, why, and what do I
change?" It reports hooks for Claude Code, Codex, Grok and Antigravity, for a launch in the
current directory.

```sh
mdmanager hooks
mdmanager hooks --json
```

```text
HOOKS · ~/repos/project
           Claude   Codex          Grok Build  Antigravity
herdr      —        —              —           runs
nah        runs     runs           held back   partly
swarmr     runs     not approved   held back   runs
⚠ 3 problems
  swarmr doesn't run in Codex here: Codex hasn't approved it, and it runs only hooks you approved. Review it in Codex (/hooks) to approve it.
  nah and swarmr don't run in interactive Grok Build here: Grok hasn't trusted ~/repos/project. Trust it when Grok asks, or add it to ~/.grok/trusted_folders.toml.
  nah misses read_file, write_file and edit_file calls in Antigravity here: its matcher names view_file, …
```

The grid has one row per hook and one column per runtime. A hook a runtime does not have shows
`—`; a runtime with no hooks at all says `none`. Each problem below the grid names the hooks, the
runtime, the reason and the fix. mdmanager only reads hooks. It never edits, approves, trusts or
turns off a hook: ask your coding agent to make the change, then run `mdmanager hooks` again.

The same hooks appear in three other places:

- `mdmanager context --runtime claude`, `--runtime codex`, `--runtime grok` and
  `--runtime antigravity` list one runtime's hooks under **HOOKS**, one line per hook with its
  status, then its problems. JSON output carries them in `hooks`, one entry per hook with its
  copies. Unsupported: the Grok Build desktop app's hooks; `--runtime grok-desktop` lists none,
  and the grid has no column for it.
- `mdmanager status` prints one `Hook problem:` line per problem for a launch in the current
  directory. Hook problems never change its exit code.
- The TUI Home has a `HOOKS · N hooks · M problems` row that opens the same grid; selecting a
  cell shows its problems, each copy, and the files that register it. The TUI Context page lists
  the runtime's hooks after its instructions with the same preview.

Hook problems are not instruction warnings: they stay with their hooks and never appear in the
Context warnings row or summary.

## Hook identity

A hook is what you would call it, not the file it is in:

- The name comes from the command. Leading `env`, its options and `NAME=value`
  assignments, and an interpreter (`sh`, `bash`, `zsh`, `node`, `python3`, `ruby`, …) are dropped;
  the program's file name, without a script extension such as `.sh` or `.py`, is the hook's name.
  `/opt/nah/bin/nah hook grok run` is `nah`, `bash '/…/herdr-agent-state.sh' session` is
  `herdr-agent-state`, and `env SWARMR_SESSION_HOOK=grok …/swarmr ping` is `swarmr`. `bash -c
  'CMD'` is named after `CMD`, `python3 -m MODULE` after `MODULE`, and an HTTP hook after its host.
- A runtime's own hook name, where the format has one (Antigravity names hooks by their
  top-level key in `hooks.json`), labels the row of the program its command runs when another
  runtime's hook (or one named after its program) gives that program a row. An Antigravity hook
  named `herdr` that runs `herdr-agent-state.sh` joins the `herdr-agent-state` row beside Claude's
  and Grok's copies. Otherwise the runtime's name is a row of its own, never merged into a
  program's row: when a program row has the same name, it is labeled `name (program)`, such as
  `guard (/other/logger)` beside `guard`.
- One hook is one row across runtimes, and every copy of it in one runtime, across events and
  files, is one cell. Copies of one script installed for different runtimes count as one program,
  even when one runtime runs both: `~/.claude/hooks/herdr-agent-state.sh` and
  `~/.grok/hooks/herdr-agent-state.sh` are one row, and Grok's cell lists both paths. A runtime's
  folders are its home (`~/.claude`, `~/.codex` or `CODEX_HOME`, `~/.grok` or `GROK_HOME`,
  `~/.gemini`) and any `.claude`, `.codex`, `.grok`, `.gemini`, `.agents` or `.cursor` folder,
  such as a project's.
- When one runtime runs two different programs of one name by path, each program gets its own
  row, labeled `name (path)` with a path under your home folder spelled `~/…`, whether or not the
  copies are turned off. Different programs are two paths outside runtime folders, such as
  `/one/guard` and `/two/guard`, or two paths in one runtime's folders, such as
  `~/.codex/hooks/guard.sh` and `~/.codex/tools/guard.sh`. Other runtimes' copies join the row of
  their program; a copy that names no path, such as `guard` found on `PATH`, joins the first
  program its runtime lists, else the first row.
- A hook has one label everywhere: its grid row's. `mdmanager context --runtime R` (text and
  JSON), the TUI Context page, the Hooks page, previews and problem sentences all name a hook as
  the grid does, even where the split or merge that shaped the row comes from another runtime.
  Antigravity's plugin inventory names the hooks a plugin declares the same way. Where the
  runtime's own name differs, a runtime's **HOOKS** list and the plugin inventory add it, such as
  `herdr-agent-state (Antigravity: herdr)`, and the preview and each copy's JSON `name` carry it.

## Statuses

Each copy of a hook has a status. A cell shows the hook's status in that runtime:

| Status | Meaning | Example reasons |
| --- | --- | --- |
| `runs` | Runs for the events it is registered on. | |
| `runs N×` | The same command runs N times per event. | Antigravity runs every copy; Codex starts every copy whose matcher selects the call; Grok runs a plugin's copy besides the others; Claude runs a plugin's, skill's or managed copy besides the settings files' one. |
| `runs (foreign)` | The runtime runs a hook written for another runtime. | Grok running `~/.claude/settings.json` or Cursor hooks; Codex running a Claude-format plugin's hooks. |
| `partly` | Fires for some events or tools and misses others. | A matcher's [dead name](#dead-matcher-names) was meant for a tool the matcher does not select; a copy that is held back or never fires while no running copy takes its calls. |
| `held back` | Would run, but a gate stops it here. | Folder not trusted; Claude's `allowManagedHooksOnly` or HTTP URL allowlist; a Claude plugin not installed for this folder. |
| `not approved` | The runtime requires approval and has none. | Codex: no `[hooks.state]` record for the hook. |
| `changed` | Approved, but edited since. | Codex: the recorded hash no longer matches the hook. |
| `never fires` | Loads but can never trigger. | Unknown event; a matcher whose names are all [dead](#dead-matcher-names); a flat entry where groups are needed; a handler type the event does not run. |
| `dropped` | Its file fails to parse, so nothing in it runs, trusted folder or not. | Invalid JSON or a schema error; Claude dropping a settings file or plugin for an entry under `PreToolUse` it cannot load; Codex settings that stop every session. |
| `off` | Turned off by a setting. | `[compat.claude] hooks = false`, a plugin that is off, `"enabled": false`, Claude's `disableAllHooks`, Codex's `[features] hooks = false`. |
| `unknown` | Whether it runs depends on something mdmanager cannot check. | A Grok plugin that `[plugins] enabled` or `disabled` names only by a full ID, whose hash mdmanager cannot verify. |

A cell combines the hook's copies. When no copy runs, it shows the worst status, in the order
`dropped`, `never fires`, `not approved`, `changed`, `held back`, `unknown`, `off`, and its problems give every
copy's reason. A copy reports every gate it has in every runtime: the one that decides its status
first, then each other gate as a problem of its own. So a copy that folder trust or a policy holds
back still names the calls its matcher misses, the times it would run once trusted and, in Codex,
the approval it lacks; a copy another gate stops still names folder trust; and a known gate
decides over an `unknown` one. Lifting one gate does not reveal another.

When some copy runs, a copy that does not run is covered only by a running copy that takes all
its calls: the same event and command, and no matcher or the same matcher. A running copy on the
same event with another matcher or another command does not cover it, and an `unknown` copy is
never covered, since it may run besides the running one. The cell then shows
`dropped` if an uncovered copy is dropped, such as a hook in a file Antigravity's pending migration
will replace; `partly` if a copy misses tools or any other copy is uncovered; `unknown` if the only
uncovered copies are `unknown`; then `runs N×`, then
`runs (foreign)`, else `runs`. A copy that is turned off never makes a running hook a problem. A
copy in a file the runtime lists but never reads, such as `~/.gemini/hooks.json`, counts only when
its hook has no other copy.

A gate that only an interactive session applies, such as folder trust, says "interactive" in the
problem sentence: `claude -p`, `grok -p` and `agy -p` run those hooks anyway.

### Dead matcher names

A dead name is a name in a matcher that no call answers to: a tool the runtime does not have, a
legacy or wrong-case name, another runtime's name, or a `SessionStart` source (or Codex
`SessionEnd` reason) the runtime never sends, such as `view_file` under Antigravity, `bash` under
Claude, `Read` under Codex or Claude's `startup` under Grok. Every runtime judges dead names by one
rule:

- A matcher whose names are all dead `never fires`.
- A dead name makes the copy `partly` only when the call it was meant for is not selected by the
  matcher: `view_file` beside `run_command` misses `read_file` calls, and the fix renames it.
- Any other dead name costs nothing: a name meant for a tool the matcher already lists, such as
  `bash` in `Bash|bash` or `view_file` beside `read_file`, or a name with no tool at all in that
  runtime, such as `grep_search` under Antigravity, or a source name beside one the runtime sends,
  such as `new|load|startup` under Grok. The copy runs, and its note names them.

## Problems

Every cell except `runs`, `runs (foreign)` and `off` is a problem. Its sentence follows one
template:

```text
<hooks> <doesn't run | may not run | runs N times per event | misses … | may miss …> in [interactive] <runtime> here: <reason>. <fix>.
```

Hooks that share a reason and a fix share one sentence, so one untrusted folder is one problem for
all the hooks it holds back. A hook can have several problems in one runtime, one per reason: a
repeated copy whose matcher also misses tools is both `misses …` and `runs N times per event`.
When a hook runs but misses another copy, the problem names that copy by event, matcher and file.
`off` is a choice you made and is not a problem, and a foreign hook runs; the copy detail still
gives the reason and how to change it.

## Copy detail

Each copy carries its file, its origin (such as `Grok`, `Claude`, `plugin demo`, `workspace`,
`user`, `project`, `managed`, `skill review` or `agent tester`), event, matcher, command, status,
reason and fix, and a note for detail that changes no status: the copy Grok or Claude runs a
repeated command from, a copy's place in Antigravity's run order and the folder it runs in, when a
Claude skill or agent's hooks are active, a Codex hook's approval key, or dead matcher names that
cost no call. In `--json` output:

- `mdmanager hooks --json` has `directory`, `runtimes` (column order), `hooks` (each with a `label`
  and, per runtime that has it, the hook) and `problems`.
- A hook has `name`, `program` (set when its name splits into a row per program), `label`,
  `status` (an ID such as `runs_times` or `held_back`), `label_status` (the status word),
  `problems` and `copies`.
- A copy has `name` (the runtime's own name for it, such as an Antigravity key, or `null`), `path`, `display`, `origin`, `event`, `matcher`, `command`, `status`, `label`,
  `reason`, `fix`, `interactive_only`, `note`, `inert` (a file the runtime lists but never
  reads) and `also`: the copy's other gates, such as a repeat beside a matcher that misses tools,
  or the matcher problem or repeat of a held-back copy, each with its own `status`, `label`,
  `reason`, `fix` and `interactive_only`; an empty list when it has none.
- A problem has `hooks`, `runtime`, `outcome` (`does_not_run`, `may_not_run`, `runs_times`,
  `misses` or `may_miss`),
  `times`, `misses`, `interactive_only`, `reason`, `fix` and the rendered `sentence`.

How each runtime finds, orders and gates its hooks is in its guide: `mdmanager docs claude`,
`mdmanager docs codex`, `mdmanager docs grok` and `mdmanager docs antigravity`.

Unsupported: Pi hooks are not reported yet, and per-launch flags that add hooks (`--plugin-dir`,
`--settings`, Codex's `-p` profiles and `-c` overrides) are not visible to mdmanager.
