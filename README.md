# Lodestone

A fast, native launcher for **Minecraft: Java Edition**, written in Rust with [GPUI Kit](https://gpui-kit.com).

> **Status:** early development (pre-`v0.1.0`). Nothing here is ready for players yet.

Planned features: instances with per-instance settings, Fabric / Quilt / NeoForge / Forge,
automatic mod downloads from Modrinth and CurseForge, modpack import and export,
snapshots and rollback, a crash culprit finder, screenshots and world management,
servers and Quick Play, skins, playtime stats, a command palette and a CLI.

Platforms: **macOS 15+** and **Linux** (Wayland or X11 with a Vulkan driver) first; Windows later.

## Building

Requires Rust 1.92 or newer.

```sh
cargo run -p lodestone
```

On Linux, install the build dependencies first with `script/install-linux.sh` (Ubuntu 24.04).

Run all checks (formatting, clippy, tests) with `script/check.sh`.

## Contributing

See [`CLAUDE.md`](CLAUDE.md) for code conventions and [`docs/plan/ROADMAP.md`](docs/plan/ROADMAP.md) for the plan.

## Disclaimer

Lodestone is **not an official Minecraft product**. It is not approved by or associated with
Mojang or Microsoft. "Minecraft" is a trademark of Mojang Synergies AB.
You need a Microsoft account that owns Minecraft: Java Edition to play.

## License

[GPL-3.0-only](LICENSE).
