# Orchestration

How Lodestone is built: one **orchestrator** session coordinates phased, self-contained PRs
done by **worker** sessions, each checked by a fresh-context **reviewer**.

## Roles

- **Orchestrator** — one Opus 5.5 session at the repo root. Owns the roadmap, starts workers,
  reviews, merges, runs phase gates. Writes no feature code (it may fix trivial CI/plumbing).
- **Workers** — one session per PR, each in its own git worktree on branch `pr/<id>-<slug>`.
  Model per `ROADMAP.md` (S = Sonnet 5.5, O = Opus 5.5). **Max 3 workers at once.**
- **Reviewers** — fresh-context subagents spawned per PR, given the diff and the brief only.

## Per-PR loop

1. Pick PRs whose dependencies are merged. Start a worker with the starter prompt below.
2. Worker implements inside its **owned paths**, adds tests, runs `script/check.sh`, pushes,
   opens the PR with the template (what was verified, what was not).
3. Orchestrator waits for the worker's report and CI (no polling loops), then spawns a reviewer
   with the brief + `gh pr diff`. Findings go back to the **same** worker via message.
   After 3 failed repair rounds: re-run the PR on Opus, or escalate to the user.
4. Orchestrator checks the brief's acceptance commands against the branch itself, then
   `gh pr merge <n> --squash --delete-branch`, then immediately removes that worker's worktree and local
   branch (`git worktree remove --force <path> && git worktree prune && git branch -D pr/<id>-<slug>`) — each
   worktree carries a multi-GB `target/`. In-flight workers are told to rebase on `main`.
5. CI and branch protection: only `pull_request`-event runs satisfy the required checks
   (`check (macos-15)`, `check (ubuntu-24.04)`, `deny`). A manually dispatched run does not count. If a push
   triggered no run, close and reopen the PR or push an empty commit. Protection reads the **latest** run
   for each check, so a later cancelled or flaky run hides an earlier pass; re-run it with
   `gh run rerun <id> --failed`. Use `gh pr update-branch --rebase` when the PR is BEHIND (strict mode).

### Worker starter prompt

```text
You are a Lodestone worker for PR-<id>. Read CLAUDE.md, then docs/plan/prs/PR-<id>.md.
Work only in your owned paths on branch pr/<id>-<slug> (create it from origin/main in this worktree).
Implement, test, run script/check.sh until green, push, and open the PR with
.github/pull_request_template.md. Do not merge. Report back: PR URL, what you verified,
what you could not verify, and any contract (lodestone-types) changes you made.
```

### Reviewer prompt

```text
Review PR-<id> of Lodestone for correctness bugs, contract violations and missing tests.
Inputs: the brief (docs/plan/prs/PR-<id>.md), CLAUDE.md, and `gh pr diff <n>`.
Check: acceptance criteria met; owned-paths respected; lodestone-types changes additive;
no I/O in UI; no secrets; tests don't touch real data or network.
Report findings ranked by severity with file:line and a concrete failure scenario. No style nits.
```

## Conflict rules

- Each PR owns specific crates/modules; briefs list them.
- `lodestone-types` changes are additive only. Shared workspace deps were declared in Phase 0.
- Each UI feature lives in its own module and registers with one line in `routes.rs`.
- `Cargo.lock` conflicts: rebase, take main's lockfile, regenerate with `cargo build`. Never hand-merge.

## Phase gate (every phase)

1. Full `script/check.sh` and `script/smoke-launch.sh` on `main`; tag `phase-N` and push the tag.
2. Cleanup with `script/clean-phase.sh`: removes every worker worktree, `git worktree prune`,
   deletes merged local and remote `pr/*` branches, `cargo clean` in the main checkout, deletes
   the smoke-test data/download cache. Verify: `git worktree list` shows only the main checkout
   and no `target/` directory remains.
3. Only then report to the user: what merged, what was verified, what was not, a short demo
   script, and any prerequisite they need to supply. **Wait for their go-ahead.**

## Safety

- Workers never sign in to accounts, enter credentials, or request API keys.
- Tests use fixtures and a temp `LODESTONE_DATA_DIR`, never real launcher data.
  Live-API tests run only behind the `live-tests` feature in the scheduled workflow.
- Modrinth requests carry User-Agent `charlie-niekirk/lodestone/<version>`.

## Brief template

`docs/plan/prs/PR-xxx.md`, sections in this order:
**Goal · Owned paths · Depends on · Interfaces to implement · Out of scope ·
Acceptance checks (exact commands) · Model · Known pitfalls.**

## Status

The orchestrator keeps this table current.

| Phase | State | Tag |
| --- | --- | --- |
| 0 Bootstrap | done | `phase-0` |
| 1 Vanilla launches | done (PR-101–109, 104a) | `phase-1` |
| 2 Loaders + Modrinth | not started | |
| 3 Sources, imports, safety net | not started | |
| 4 Game data, player features | not started | |
| 5 Power UX, packaging, release | not started | |
