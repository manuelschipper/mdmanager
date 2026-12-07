# Persistent Markdown context

This document records the runtime behavior mdmanager models. Product ownership remains limited to
the `CLAUDE.md` and `AGENTS.md` families.

## Claude

Observed instruction sources:

- organization-managed `CLAUDE.md`
- user `CLAUDE.md` and rules under `~/.claude`, or `CLAUDE_CONFIG_DIR` when set
- ancestor and project `CLAUDE.md` or `.claude/CLAUDE.md`
- `CLAUDE.local.md`
- user and project `.claude/rules/**/*.md`
- nested instruction files loaded when Claude works in their subtree

Rules without `paths` frontmatter load generally. Rules with `paths` load when matching files become
relevant. Symlinked rule files and directories are followed. `claudeMdExcludes` can exclude ordinary
Claude instruction files and rule paths; Context reads applicable settings to report the exclusion
and its source.

`CLAUDE.md` and `CLAUDE.local.md` may directly import Markdown with `@path.md`. Context displays the
resolved direct imports beneath their parent. mdmanager does not adopt, compose, or rewrite them.

## Codex

Codex selects one instruction candidate per directory from its configured project root through the
launch directory. `AGENTS.override.md` precedes `AGENTS.md`, followed by configured fallback names.
Empty candidates are skipped and the configured project-document byte limit applies across loaded
project instructions.

Context reads root markers, fallback names, and the byte budget from Codex configuration only to
explain Markdown selection. It does not manage that configuration.

## Pi

Pi selects one candidate at every directory level. Supported candidates include
`AGENTS.override.md`, `AGENTS.md`, compatible uppercase filenames, and Claude filenames. An empty
winning override may intentionally contribute no text. Its user directory is `~/.pi/agent`, or
`PI_CODING_AGENT_DIR` when set.

Pi system prompts and other prompt machinery are outside mdmanager's discovery and management
scope.

## Cursor

The Cursor editor's agent rule loader is modeled on observed, undocumented behavior. It loads
`.cursor/rules/**/*.mdc`, `CLAUDE.md`, `CLAUDE.local.md`, and `AGENTS.md` from every directory from
the workspace folder up to the filesystem root, plus `.cursorrules` at the Git root. It decodes
Markdown and cuts it at 100 KiB, skips binary files, parses rule headers with its own rules, and
attaches subfolder files on demand. Rules can load always, for matching globs, when Cursor decides
they are relevant, or when selected manually. The editor keeps duplicates and loads the Claude
files only when its third-party extensibility setting is on, so Context reports them as uncertain.

Cursor User and Team Rules live in Cursor settings and are not inspectable as Markdown files.
Cursor's Global target is an always-applied rule at `~/.cursor/rules/mdmanager.mdc`; Cursor has no
Local override target. mdmanager has no Cursor CLI (`cursor-agent`) runtime.

## Grok

Grok Build loads every instruction file it finds. Home sources come from `$GROK_HOME`, `~/.claude`,
and `~/.cursor` (named files, `.claude/CLAUDE*.md`, then top-level `rules/*.md`) and from
`extra_rule_dirs`. Project sources come from each directory between the Git root and the launch
directory: `.cursorrules` at the root, named files, `.claude/CLAUDE*.md`, and top-level `*.md` in
`.grok/rules`, `.claude/rules`, and `.cursor/rules`. Project files load only in a trusted folder and
skip files the repository's root `.gitignore` ignores. Compatibility cells remove Claude or Cursor sources. Frontmatter, `@`
imports, and size caps do not apply. The prompt carries project files first as workspace rules and
home files last as user rules; Context lists them in that order and warns when the same
instructions load twice.

## Antigravity

Antigravity (the `agy` CLI; the IDE and 2.0 App are documented to share its files) loads the four
`user_global` files in `~/.gemini` and `~/.gemini/config`, then enabled plugin rules by path, then
every other rule by depth: `AGENTS.md`, `GEMINI.md`, and the `.agent`, `.agents`, `_agent` and
`_agents` folders on the walk from the Git root to the launch directory, plus
`~/.gemini/config/rules`. Rule files need a frontmatter `trigger`; `model_decision` rules load when
relevant. A file reached twice loads once within its dedupe set. An interactive session holds back
workspace sources until the exact launch directory is trusted. Context reports plugins,
manifests and trust read-only.

## Ownership

```text
Global   configured CLAUDE.md / AGENTS.md Targets and Cursor rule Targets
Project  root CLAUDE.md / AGENTS.md
Local    CLAUDE.local.md / AGENTS.override.md
```

Claude, Cursor, and Grok rules, imports, exclusions, ancestor files, and nested files remain
observations.
Only the supported Global, Project, and Local instruction-file families can be adopted. Agents make
runtime-side configuration changes; `mdmanager context` verifies their effect.
