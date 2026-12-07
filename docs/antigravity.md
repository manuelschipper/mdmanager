# Antigravity

Antigravity covers the `agy` CLI, the Antigravity IDE and the Antigravity 2.0 App. They share one
instruction chain under `~/.gemini/config`. The behavior below was observed in `agy` 1.5.25 through
its captured prompts; IDE and App behavior is documented by Google, not observed. Context does not
report Antigravity's load chain yet.

## Managed files

### Global target

`mdmanager init antigravity` configures the Global target `antigravity`, the rule
`~/.gemini/config/rules/mdmanager.md`. `agy` loads it in every folder, and the IDE and App document
the same location. No other runtime mdmanager supports reads it, and Gemini CLI does not read
`~/.gemini/config`. No environment variable moves `~/.gemini`; `agy`'s hidden `--gemini_dir` flag
does, per session, and the target does not follow it.

- **Frontmatter.** The target renders `trigger: always_on` frontmatter before its title, because
  Antigravity silently drops a rule whose frontmatter sets no valid trigger. The frontmatter does
  not reach the prompt. Any `.md` file directly in `~/.gemini/config/rules` other than `AGENTS.md`
  and `GEMINI.md` can be a Global target and renders the same way. Files in subdirectories, `.mdc`
  files and other extensions are not loaded and are refused.
- **Size.** `agy` cuts a rule past 24,000 bytes after its frontmatter, on a line boundary, and
  drops the rest. `mdmanager apply` and `mdmanager status` warn when the rendered target is larger.
- **Budget.** Past a 20,000-token budget for all rules, Antigravity replaces whole rules with path
  pointers, `~/.gemini` entries first. mdmanager does not estimate this.
- **Shared files.** A project rule or plugin rule that is a link to the same file loads once with
  it. Identical text under another file name loads twice.

These paths are refused as Global targets, with `~/.gemini/config/rules/mdmanager.md` as the path
to use:

- `~/.gemini/GEMINI.md` is also Gemini CLI's global file, and Gemini CLI's memory feature writes to
  it.
- `~/.gemini/AGENTS.md`, `~/.gemini/config/AGENTS.md` and `~/.gemini/config/GEMINI.md` load as
  unlabeled `user_global` files. Antigravity demotes them first when rules exceed its budget, and
  never treats them as the same file as a rule that links to them, so such a pair loads twice. The
  IDE documentation also leaves out the two `config` files.
- `~/.gemini/config/rules/AGENTS.md` and `~/.gemini/config/rules/GEMINI.md` load in `agy` as
  standalone files without a trigger, but the IDE and App documentation require a trigger for every
  file in `rules`, and a trigger header would reach `agy`'s prompt as text.

These names are matched case-insensitively below home, because a case-insensitive disk resolves
spellings such as `~/.GEMINI/AGENTS.md` to the same file.

mdmanager never writes Antigravity's `rules.json`, `plugins.json`, `config.json`, plugins, hooks,
settings or folder trust.

### Project targets

Antigravity needs no Project target of its own. It loads the root `AGENTS.md` of the existing
`agents` target, and `GEMINI.md` beside it when both exist. It never reads `CLAUDE.md`, so a
Project `CLAUDE.md` that imports `@AGENTS.md` adds nothing for Antigravity, and Antigravity would
not expand a Claude-style `@AGENTS.md` anyway. It reads no Local file: neither `CLAUDE.local.md`,
`AGENTS.override.md` nor `GEMINI.local.md`.
