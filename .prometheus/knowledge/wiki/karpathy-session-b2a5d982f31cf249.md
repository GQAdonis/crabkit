---
type: SessionRecord
id: karpathy-session-b2a5d982f31cf249
title: Karpathy session b2a5d982f31c
tags:
- karpathy
- session-learning
sources:
- resource: session:f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
generated:
  by: pk/1.11.0
  at: 2026-12-05T18:41:01.410723+00:00
created_at: 2026-12-05T18:41:01.410723+00:00
updated_at: 2026-12-05T18:41:01.410723+00:00
revision: 0
---

## Delta

I committed the OpenSpec setup, then created **crabkit-team** and installed its agent definitions for Claude Code, Codex, OpenCode, Kimi Code and MiniMax. That's two commits on the new branch `chore/openspec-init`, not pushed. The team definitions are written and pass the skill's validation, but I haven't checked that any tool actually loads them or that delegating to them works.

**Commits**
- `659951f`: OpenSpec setup for the 8 tool targets.
- `60db252`: the five-role team, its definitions for each tool, and `AGENTS.md` / `CLAUDE.md` telling agents to route code work to the team.

**Roles and what each may write**

| Role | Writes to | Skills |
|---|---|---|
| `rust-implementer` | `crates/**`, `xtask/**`, `Cargo.toml`, `Cargo.lock`, `.cargo/**` | rust-workspace, rust-patterns, async-patterns, rust-testing, unsafe-checker, debugging, openspec |
| `compat-verifier` | `e2e/**`, `bench/**` | e2e-testing, rust-profiling, flamegraphs, performance skills |
| `docs-release` | `website/**`, `README.md`, `CHANGELOG.md`, `deploy/**`, `Dockerfile`, `.github/workflows/**`, `assets/**`, `demo/**` | documentation-and-adrs, ci-cd, git-workflow, shipping-and-launch |
| `security-reviewer` | read-only; writes findings to `.agent-team/crabkit-team/reviews/security/**` | security-review, security-and-hardening, unsafe-checker |
| `reviewer` | read-only; writes findings to `.agent-team/crabkit-team/reviews/code/**`, after all other roles finish | code-review-and-quality, rust-code-review, tokio-async-code-review |

The write areas don't overlap, so roles can work in parallel. Each role's instructions point at the commands CI runs (clippy with `-D warnings`, `cargo test --locked`, and the `e2e/run*.sh` suites). Those commands need Linux because crabkit uses io_uring. The prompts tell agents never to weaken a test to make it pass, and never to push tags or publish without your approval.

**Where each tool's definitions are**
- Claude Code: `.claude/agents/`
- Codex: `.codex/agents/*.toml`, with underscores in the names (`rust_implementer`).
- OpenCode: `.opencode/agents/`
- Kimi Code: `.kimi-code/agents/`
- MiniMax: `.minimax/agents/`. MiniMax only finds these if you launch it with `MINIMAX_DATA_DIR` set to the absolute path of `.minimax`. MiniMax's own CLI also has no confirmed way to pick a custom agent.
- Zed, Goose and MiMo don't get definitions of their own. They read the routing note in `AGENTS.md` and follow the role instructions one after another.

**Still open**
- **No specific models are set**, only difficulty tiers (hard for the implementer and reviewers, medium for the others). Each tool uses its default model until you set one per role.
- **Two folders are untracked and not committed:**
  - `.agent-team/recovery/` holds the installer's rollback snapshots.
  - `.prometheus/` holds session notes written by your knowledge hook.

  Both are local data. I'd add them to `.gitignore`.

Should I add those two folders to `.gitignore`, then push and open a PR?

## Root Cause

No explicit root-cause section was captured; preserve this as a session record, not an inferred diagnosis.

## Corrective Actions

Review and promote only reusable findings.

## Session Metadata

- Harness: claude-code
- Session: f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
- Captured: 2026-12-05T18:40:56.265530Z
- Project: /Volumes/T7/Projects/references/crabkit

## Changed Paths

- .agent-team/recovery/
