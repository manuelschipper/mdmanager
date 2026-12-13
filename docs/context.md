# Context

Context answers: "Which persistent Markdown instructions does this runtime get from this launch
directory?"

```sh
mdmanager context --runtime claude
mdmanager context --runtime codex
mdmanager context --runtime grok
mdmanager context --runtime grok-desktop
mdmanager context --runtime pi
mdmanager context --runtime antigravity
mdmanager context --runtime claude --json
```

It reports files that load at startup, sources that load when relevant, candidates skipped because
another filename won, empty or truncated sources, sources that runtime settings or folder trust
exclude (Claude, Codex, Grok, and Antigravity), and [duplicate instructions](#duplicate-instructions).
For Claude, Codex, Grok and Antigravity it also lists the runtime's hooks; [Hooks](hooks.md)
explains them and `mdmanager hooks` compares every runtime. It honors `CODEX_HOME`, `CLAUDE_CONFIG_DIR`,
`GROK_HOME`, and `PI_CODING_AGENT_DIR`. Claude subfolder scanning finds `CLAUDE.md`,
`CLAUDE.local.md`, `AGENTS.md`, and `.claude/rules/**/*.md` files without a fixed entry limit. It skips `.git` and
non-rule symlinked directories; Claude rule symlinks are followed.

## Duplicate instructions

Context warns when the same instructions reach a runtime twice at startup, with one warning per
group of files. It names the files that have identical text, that contain the same Personal Sections
from your Global catalog or Project Sections from the repository, or that share a paragraph of at
least 40 bytes; shorter shared paragraphs, such as a one-line heading, do not count. It compares
the text the runtime sends: rule frontmatter that the runtime drops (Claude and Grok rules,
Antigravity trigger rules) does not count,
and a truncated file counts only its included part. Two paths to one file, by symlink or hard
link, load once and are not duplicates, except where the runtime reads both (a symlinked Claude
user `CLAUDE.md`, and Antigravity's hard links and `user_global` files that a
rule links to). A Claude `@` import counts as the imported file loading once on its own, not as a copy of
the file that imports it. An Antigravity `@[label](path)` include is compared as part of the file
that includes it, as agy sends it, and the warning names the includes the repeated text came
through; a file whose includes repeat each other or the rest of it also warns. Files that load
later, such as path-filtered rules and subfolder instructions, are not compared. A named file the
Grok Build desktop app drops itself, as the same file or the same trimmed text as one it keeps,
is listed as excluded and not compared; see [Grok Build desktop](grok-desktop.md#duplicate-instructions).
An Antigravity
`model_decision` rule loads when relevant, but its description is startup text and is compared; see
[Antigravity](antigravity.md#duplicate-instructions).

Each warning starts with `Duplicate instructions:` and names a fix that fits its files; the runtime
guides list the fixes. The warnings appear in the Context summary, in `--json` output, and in the
TUI warnings row. `mdmanager status` prints them for a launch in the current directory, for each
runtime that loads one of your Global targets there.

## Managed versus observed

mdmanager can create, adopt, compose, render, and apply only these families:

- `AGENTS.md` and `CLAUDE.md`
- `AGENTS.override.md` and `CLAUDE.local.md`
- configured global `AGENTS.md`/`CLAUDE.md` targets, and Grok and Antigravity Global rule targets

A configured Global rule target is the only rule file mdmanager writes. Context also observes
every other Claude, Grok, and Antigravity rule, Antigravity plugin rules, subfolder instructions,
`@` imports, and exclusions because they change effective Markdown context, and it reports Claude,
Codex, Grok and Antigravity hooks and Antigravity plugins. These observations remain read-only. Ask
the user's coding agent to configure the runtime, then run Context again or watch the open TUI reload to
verify the result.

## Deliberate exclusions

mdmanager does not inspect or manage system prompts, generated memory, skills, Pi hooks, slash
commands, output styles, prompt arguments, tool/MCP output, explicit attachments, or conversation
state. It reports Claude, Codex, Grok and Antigravity hooks ([Hooks](hooks.md)) and Antigravity's
plugin inventory read-only, and manages neither. A runtime configuration file is read only to explain selection of
persistent instruction Markdown.

See `mdmanager docs claude`, `mdmanager docs codex`, `mdmanager docs grok`,
`mdmanager docs grok-desktop`, `mdmanager docs pi`, or `mdmanager docs antigravity` for
runtime-specific loading and configuration recipes.
