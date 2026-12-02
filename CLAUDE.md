# Lodestone — conventions for every session

Lodestone is a Minecraft: Java Edition launcher in Rust + GPUI Kit. Read this file,
then your PR brief in `docs/plan/prs/PR-xxx.md`. The roadmap is `docs/plan/ROADMAP.md`;
the process is `docs/plan/ORCHESTRATION.md`.

## Architecture rules

- **The UI never does I/O.** All network, disk and process work lives in UI-free crates
  under `crates/` on a Tokio runtime. `lodestone-ui` talks only to `lodestone-core`
  (the facade), awaits results inside `cx.spawn`, and receives progress events.
  The CLI (`app/lodestone`) uses the same `lodestone-core`.
- **`lodestone-types` is the contract crate.** No I/O, no async runtime. Changes there are
  **additive only** (new items, new `#[non_exhaustive]` enum variants). Never rename or
  remove a public item. If your PR needs a contract change, keep it small and say so in
  the PR description.
- **Version handling is data-driven.** Java version, arguments, natives, Quick Play support
  all come from the version JSON. Never parse `1.x` strings for semantics — Minecraft uses
  year-based numbers such as `26.1` now.
- **Files are the source of truth** (`instance.toml`, `lodestone.lock`). SQLite holds only
  caches and playtime.
- **Platform specifics** live behind `#[cfg(target_os = ...)]` modules. Windows must keep
  compiling (`cargo check` runs on Windows in CI, non-blocking).

## Ownership and conflicts

- Your brief lists **owned paths**. Edit only those. If you truly must touch something
  else (a one-line route registration, a workspace dep), keep it minimal and call it out.
- Shared dependencies are declared in the root `Cargo.toml` under `[workspace.dependencies]`.
  Use `dep.workspace = true` in your crate. To add a new shared dep, append it there
  (resolve the current version from crates.io with `cargo search`/`cargo info`, never from
  memory). Crate-local deps may go directly in your crate's `Cargo.toml`.
- Internal deps (`lodestone-net.workspace = true`, …) are added by the PR that first uses them.
  Cargo warns on unused dependencies; don't add speculative ones.
- **Never hand-merge `Cargo.lock`.** On conflict: `git checkout --theirs Cargo.lock` (take main's),
  then `cargo build` to regenerate, and commit.
- UI features live in their own module and register with one line in `routes.rs`.

## Code conventions

- Edition 2024, `rustfmt` defaults. `clippy -D warnings` must pass (unwrap/expect are fine
  in tests; avoid them in library code — return `lodestone_types::Result`).
- Public boundaries return `lodestone_types::Result<T>` / `lodestone_types::Error`. Internal
  error enums are fine; convert at the edge.
- Logging with `tracing`. Never log tokens: wrap them in `lodestone_types::Secret`.
- Async code never blocks: use `tokio::task::spawn_blocking` for heavy CPU or sync file work
  (hashing large files, zip extraction).
- Long work takes a `&ProgressSink` and reports stages/bytes/items.
- Every HTTP request uses `lodestone_types::user_agent()` as its User-Agent.
- GPUI style: `Context<Self>` (no `'_`), views own models via `Entity<T>`, async with
  `cx.spawn` / `cx.background_spawn`; dropping a `Task` cancels it. Virtualise every list/grid.
  `img()` takes a `PathBuf` — the core produces thumbnails on disk; the UI never decodes large
  images or fetches URLs.
- GPUI Kit docs: <https://gpui-kit.com> and the crate sources under
  `~/.cargo/registry/src/*/gpui-kit-0.12.0`, `gpui-component-0.12.0`, etc. (read examples and
  tests there; `TESTING.md` covers `#[gpui_kit::test]`).

## Tests

- Unit tests next to code; integration tests in `crates/<crate>/tests/`.
- Fixtures live in `crates/<crate>/tests/fixtures/`, **trimmed** recordings of real upstream
  JSON (Mojang, Fabric, Modrinth...). Keep each fixture small (well under 200 KB); trim lists.
- Tests **never** touch the user's real launcher data: use `tempfile` and set
  `LODESTONE_DATA_DIR` to a temp dir. Tests never hit the network by default — use
  `wiremock` or fixtures. Live-API tests go behind the crate feature `live-tests`.
- UI tests use `#[gpui_kit::test]` with `gpui-kit`'s `test-support` feature (dev-dependency).

## Safety

- Never sign in to any account, enter credentials, or create API keys. Features needing
  secrets read them from config/env and degrade gracefully when absent.
- Never commit secrets. The Azure client ID and Discord app ID are public values; the
  CurseForge API key is not (env `LODESTONE_CURSEFORGE_API_KEY`, CI secret).
- Debug builds expose a **dev-offline** profile; release builds require a real account.

## Workflow (workers)

1. Work in your own git worktree on branch `pr/<id>-<slug>` (for example `pr/101-store-net`).
2. Implement within your owned paths; add tests; run `script/check.sh` until it passes.
3. Commit with clear messages, push, and open the PR:
   `gh pr create --title "PR-<id>: <summary>" --body-file <filled template>` using
   `.github/pull_request_template.md` — state exactly what you verified and what you did not.
4. Do **not** merge. The orchestrator reviews, may send findings back to you, and squash-merges.
5. If `main` moves, rebase onto `origin/main` (not merge) and re-run `script/check.sh`.
6. Only CI runs triggered by the PR (`pull_request` event) satisfy branch protection; don't use
   `gh workflow run`. If your push triggered no run, push an empty commit. If a job fails on code
   your PR doesn't touch, say so and re-run it with `gh run rerun <id> --failed`.

## Local toolchain notes

- This Mac uses Homebrew Rust 1.100 (no rustup), so `rust-toolchain.toml` only affects CI.
- macOS builds compile Metal shaders with `xcrun`; full Xcode is installed.
- First full build takes about 75 s; later builds are incremental. Don't run `cargo clean`
  in a worktree unless asked.
