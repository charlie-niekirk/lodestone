# Lodestone roadmap

Phased, self-contained PRs. Each PR has a brief in `prs/PR-<id>.md`.
Model: S = Sonnet 5.5, O = Opus 5.5. "P1" means "all of Phase 1 merged".
The orchestrator pauses for the user's go-ahead after every phase gate (see `ORCHESTRATION.md`).

## Phase 0 — Bootstrap (done in the bootstrap session)

Repo, license, workspace with every crate as a stub, `lodestone-types` contract,
GPUI Kit hello-world window, CLAUDE.md and these docs, scripts, CI, public repo.

## Phase 1 — Vanilla launches from the app

| PR | Scope | Depends | Model |
| --- | --- | --- | --- |
| 101 | `store` + `net`: data dirs, atomic writes, content-addressed store, download manager with hash verify, retries, per-host limits, progress events | P0 | S |
| 102 | `meta`: Mojang manifest and version JSON models, rule evaluation, library/natives resolution, argument templating; golden tests across eras (1.7.10, 1.12.2, 1.16.5, 1.20.1, 1.21.x, 26.1) | P0 | O |
| 103 | `ui` shell: title bar, icon sidebar, routing, Lodestone theme (dark/light), library grid on mock data, settings scaffold, UI test harness | P0 | S |
| 104 | `java`: detect installed JREs, download Mojang runtimes, Adoptium fallback (Linux arm64), pick runtime + architecture per version | 101 | S |
| 105 | `instance`: model, `instance.toml`, create/rename/duplicate/delete, groups, icons, global defaults with per-instance overrides (memory, JVM args, resolution, env, wrapper command, pre/post hooks) | 101 | S |
| 106 | `auth`: device-code and loopback PKCE flows, Xbox/XSTS/Minecraft tokens, refresh, entitlement check, keychain, multi-account, dev-offline profile | 101 | O |
| 107 | `launch`: install pipeline (client, libraries, assets, natives, log config), command line, process spawn, log4j event stream, exit handling; headless `lodestone launch` | 102, 104, 105 | O |
| 108 | `core` facade + wiring: runtime bridge, event bus, jobs; real library grid, New Instance dialog with version picker, Play with progress, downloads popover, live Logs tab | 103, 107 | O |
| 109 | Accounts UI + first-run onboarding (sign in, Java check, data location) | 106, 108 | S |

**Demo:** sign in (or dev profile), create a vanilla instance, press Play, watch live logs; 1.16.5 launches on Apple Silicon.

## Phase 2 — Mod loaders and Modrinth

| PR | Scope | Depends | Model |
| --- | --- | --- | --- |
| 201 | Fabric + Quilt: meta clients, profile merge (`inheritsFrom`), install; loader picker in New Instance | P1 | S |
| 202 | NeoForge + modern Forge (1.13+): installer jar parsing, processors, data substitution | 201 | O |
| 203 | Legacy Forge (1.6–1.12.2) install format | 202 | O |
| 204 | `content` foundations: jar/pack metadata scanning (Fabric, Quilt, Forge, NeoForge, legacy, resource/shader/data packs), installed index, enable/disable, `lodestone.lock`, store materialisation | P1 | S |
| 205 | Modrinth provider: search + facets, projects, versions, hash lookup, update check, dependency resolution | 204 | S |
| 206 | Instance Content tab: mods / resource packs / shaders / datapacks, toggle, remove, drag-and-drop add, update badges | 204 | S |
| 207 | Browse view: virtualised results, filters, project page (Markdown, gallery), version picker, install with dependency prompt, Update All with changelogs | 205, 206 | S |
| 208 | Modpacks: `.mrpack` install / update / export; browse packs → new instance | 205, 201 | S |

**Demo:** Fabric, NeoForge and Forge instances launch; install Sodium with dependencies from Browse; update all; install a Modrinth modpack.

## Phase 3 — More sources, imports, safety net

| PR | Scope | Depends | Model |
| --- | --- | --- | --- |
| 301 | CurseForge provider: build-time API key, fingerprint matching, CurseForge pack zip; "blocked download" flow (opens the browser page, watches Downloads, verifies hash) | P2 | S |
| 302 | Direct URL + GitHub releases provider with release-based update checks | P2 | S |
| 303 | Import from Prism/MultiMC and the Modrinth App | P2 | S |
| 304 | Snapshots & rollback: automatic before every update or pack upgrade, Snapshots tab, restore, retention | P2 | O |
| 305 | Multi-source Browse: source switcher, provenance badges, cross-source de-duplication by hash | 301, 302 | S |
| 306 | Performance presets: `presets/*.toml`, resolver against Modrinth for version/loader, one-click apply, memory/JVM tuning | P2 | S |

**Demo:** import a Prism instance, install a CurseForge pack, update mods then roll back, apply a performance preset.

## Phase 4 — Game data and player features

| PR | Scope | Depends | Model |
| --- | --- | --- | --- |
| 401 | Screenshots: file watcher, thumbnail cache, per-instance tab + global gallery, viewer, copy / reveal / delete / favourite, set as instance cover | P3 | S |
| 402 | NBT + world manager: list worlds (icon, size, last played), backups on exit, retention, restore, copy between instances | P3 | S |
| 403 | Servers & Quick Play: `servers.dat`, live ping / MOTD / players, Play ▸ world or server (version-gated), recents | 402 | S |
| 404 | Crash culprit finder: crash/log parser with rules, crash dialog on abnormal exit, guided mod bisect | P3 | O |
| 405 | Skins & capes: account API, saved skin library, software-rendered rotating 3D preview | P3 | O |
| 406 | Playtime stats (SQLite, charts) + optional Discord Rich Presence | P3 | S |

**Demo:** gallery fills as you take screenshots; jump straight into a server; break an instance on purpose and let bisect find the mod; change skin.

## Phase 5 — Power UX, packaging, release

| PR | Scope | Depends | Model |
| --- | --- | --- | --- |
| 501 | Command palette (⌘K) over every action, keybindings, global search | P4 | S |
| 502 | CLI (`launch`, `list`, `install`), single-instance IPC, `lodestone://` links, per-instance desktop shortcuts (.app stub / `.desktop`) | P4 | S |
| 503 | Packaging + release workflow: universal `.app` + DMG, Linux tar.gz / `.deb` / AppImage, icons, optional signing + notarisation, update check against GitHub Releases | P4 | O |
| 504 | Polish: empty states, accessibility pass, Linux toggles (GameMode, MangoHud, Wayland GLFW), performance audit at 500 instances / 300 mods, `gpui-fast` evaluation | 501 | S |
| 505 | Docs: README with screenshots, CONTRIBUTING, user guide; `v0.1.0` release | 503, 504 | S |

**Demo:** install from the DMG / AppImage, drive the app from the palette and CLI, click a `lodestone://` link.

## Ideas for later (not in this plan)

- Menu-bar / tray quick launch.
- Shared options and keybind profiles synced across instances.
- packwiz import/export and git-synced instances.
- Modpack authoring and publish-to-Modrinth; server-pack export.
- Dependency graph view ("why is this mod installed?").
- One-click log upload (mclo.gs) for support.
- Follow Modrinth collections as auto-updating instances.
- Controller / Steam Deck big-picture mode.
- Windows port; Flatpak.

## Risks

- **Name:** an open-source Minecraft server manager also called Lodestone exists (Lodestone-Team). Different product and repo, but renaming is cheapest before `v0.1.0`.
- **Azure approval latency** may delay the real sign-in demo; everything else proceeds on the dev profile.
- **GPUI Kit is pre-1.0** (0.12) and moves fast; the version is pinned and upgrades are their own PRs.
- **Forge installer processors** are the hardest piece; PR 202/203 run on Opus with launch smoke tests per version.
- **CI cannot launch the game** (no GPU); CI covers dry-run command construction, and real launches are smoke-tested on this Mac at each phase gate.

