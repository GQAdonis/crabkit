---
type: SessionRecord
id: karpathy-session-709e24596d920b03
title: Karpathy session 709e24596d92
tags:
- karpathy
- session-learning
sources:
- resource: session:f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
generated:
  by: pk/1.11.0
  at: 2026-12-05T18:31:34.749606+00:00
created_at: 2026-12-05T18:31:34.749606+00:00
updated_at: 2026-12-05T18:31:34.749606+00:00
revision: 0
---

## Delta

I ran `openspec init` (OpenSpec 2.3.0) on crabkit, with the skills installed inside the project. It set up seven of the eight tools you listed. Xiaomi MiMo Code/Desktop has no entry in OpenSpec's tool list, so it isn't covered directly.

```
openspec init --tools claude,codex,opencode,kimi,minimax-code,zed,goose,agents --scope project
```

**What it created**
- `openspec/`: `config.yaml` (schema `spec-driven`), plus empty `specs/` and `changes/archive/` folders.
- `.agents/skills/`: 13 OpenSpec skills (propose, apply, archive, verify, explore and others). Codex, OpenCode, Kimi Code and Zed read their skills from this shared folder.
- `.claude/skills/`, `.minimax/skills/` and `.goose/skills/`: OpenSpec placed the same 13 skills here for Claude Code, MiniMax Code and Goose. Git lists the entries without a trailing slash, which suggests they're links back to `.agents/skills/`.

**Xiaomi MiMo Code/Desktop:** I added OpenSpec's generic `agents` target ("Other / Universal"), which writes the shared `.agents/skills/` folder. If MiMo reads skills from `.agents/skills/`, as many newer agents do, it will pick them up. I haven't confirmed that it does. If MiMo turns out to use its own folder, the skills can be linked there.

**How to start a change in each tool**
- Claude Code, OpenCode, MiniMax, Zed and Goose: `/openspec-propose "idea"`
- Codex: `$openspec-propose "idea"`
- Kimi Code: `/skill:openspec-propose "idea"`

Nothing is committed: `.agents/`, `.claude/`, `.goose/`, `.minimax/` and `openspec/` are all new, untracked files on `main`. Should I put them on a branch and commit them?

## Root Cause

No explicit root-cause section was captured; preserve this as a session record, not an inferred diagnosis.

## Corrective Actions

Review and promote only reusable findings.

## Session Metadata

- Harness: claude-code
- Session: f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
- Captured: 2026-12-05T18:31:24.407027Z
- Project: /Volumes/T7/Projects/references/crabkit

## Changed Paths

- No changed paths detected.
