# Testing lodestone-ui

UI tests use `#[gpui_kit::test]` (GPUI Kit's `test-support` feature, enabled as a
dev-dependency). They open the **whole app shell** in a headless window, click real
elements through hit testing and press real key chords. See also
`~/.cargo/registry/src/*/gpui-kit-0.12.0/TESTING.md`.

```sh
cargo test -p lodestone-ui
```

## Harness (`tests/common/mod.rs`)

Add `mod common;` to a new `tests/<feature>.rs`.

```rust
mod common;
use gpui_kit::TestAppContext;
use lodestone_ui::{AppModel, routes::Route};

#[gpui_kit::test]
fn my_test(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());   // or AppModel::empty(), common::open_sized(..)
    h.click(cx, "nav-settings");                  // click by element id
    assert_eq!(h.route(cx), Route::Settings);     // assert route / model state
    h.press(cx, &common::secondary("1"));         // ⌘1 on macOS, Ctrl+1 elsewhere
    assert!(h.exists(cx, "library-grid"));
    assert!(!h.is_dark(cx));
}
```

| Helper | Does |
| --- | --- |
| `open(cx, model)` / `open_sized` | calls `lodestone_ui::init`, opens `AppShell` in a 1200×800 window |
| `h.click(cx, id)` / `h.press(cx, key)` | pointer click on an observed id; native key down/up |
| `h.exists(cx, id)` | is the id in the last frame? (virtualised rows are absent when off-screen) |
| `h.route(cx)` / `h.is_dark(cx)` | current `Route` / active theme |
| `h.with_window(cx, \|window, cx\| …)` | escape hatch: `window.within("scope").click(..)`, `find(..).bounds()` … |
| `h.model` / `h.shell` | the `Entity<AppModel>` / `Entity<AppShell>` for direct assertions |
| `common::secondary("k")` | the platform's primary shortcut modifier chord |
| `common::shortcut_for("settings")` | the `⌘N` chord of a rail entry, looked up by section id |
| `common::tab_id(InstanceTab::LOGS)` | element id of an instance tab inside `"instance-tabs"` |
| `common::settings_page_id("java")` | element id of a settings page inside `"settings-sidebar"` |

## Making elements findable

* GPUI Kit components (`Button`, `Tab`, `Progress`, …) are observed automatically; their id is the
  one you passed to `::new(..)`. Tabs inside a `TabBar` have integer ids scoped under the bar:
  `window.within("instance-tabs").click(2usize, cx)`.
* Your own `div().id("x")` is **not** observed until you add `.test_support()`
  (`use gpui_kit::TestSupportExt as _;`). It is a no-op in release builds.
* Settings pages use ids like `"0-2"` (page index) inside the `"settings-sidebar"` scope.
* When an id is missing the panic message lists every registered path — use it to discover ids.

## Gotchas

* Cards, rows and anything in a virtual list exist only while visible; assert on that, don't
  expect all 40 mock cards.
* `AppModel` navigation methods emit `RouteChanged` and notify; after state changes made
  outside a click, call `h.render(cx)` before querying the window.
* Never address a settings page, instance tab or rail entry by position ("the third page");
  use the helpers above so new registry entries can't break your test.
* Inputs from gpui-component get positional ids (`input-state`); scope to the surrounding
  setting item (`window.within("item-2").click("input-state", cx)`) rather than clicking by path.
* Don't assert on keyboard shortcuts with a literal `cmd-`; CI runs Linux. Use `common::secondary`.
* Tests must not touch the real data dir or network. The UI crate has no I/O, so mock-model
  tests get this for free; core-backed tests use `lodestone_core::testing::TestCore` (below).

## Core-backed tests (`tests/core.rs`)

`TestCore::start()` starts an **offline** `Core` over a fresh temp dir with a trimmed Mojang
version manifest cached; `tc.seed(name, version, group)` creates instances, `tc.emit(event)` /
`tc.log(instance, line)` inject events. Core work runs on its own Tokio threads, so:

* call `cx.executor().allow_parking()` before opening the window (the deterministic scheduler
  otherwise rejects wakeups from other threads), and
* poll with a `wait_until` loop: `advance_clock(20ms)` (the event pump waits a frame between
  batches), `run_until_parked()`, `render`, check, short sleep — see `tests/core.rs`.

Ids added by PR-108: `new-instance`, `new-instance-dialog`, `version-list`, `version-<id>`,
`show-snapshots`, `create-instance`, `cancel-new-instance`, `new-instance-error`,
`downloads` (title bar), `downloads-panel`, `job-<n>`, `cancel-job-<n>`, `status-<key>`,
`log-list`, `log-row-<seq>`, `logs-empty`, `log-count`, `log-follow`, `log-copy`,
`log-level-{debug,info,warn,error}`, `quit-dialog`, `quit-confirm`, `quit-cancel`.

`tc.fake_game(&id, script)` (Unix) runs a shell script as the instance's game, watched like a
real one; `lodestone_core::testing::STUBBORN_GAME` ignores SIGTERM.
