# lodestone-ui

The Lodestone desktop UI, built with GPUI Kit 0.12. **It never does I/O.** It renders an
`AppModel` (see `src/model/`) that `lodestone_ui::run_with_core(core)` fills from
`lodestone-core`; `lodestone_ui::run()` still shows 40 mock instances (previews, tests).

```text
src/
├── lib.rs        run(), run_with(AppModel), init(), open_window()
├── app.rs        AppShell: title bar + icon rail + routed content, keyboard shortcuts
├── app/quit.rs   ⌘Q / window close / app quit: confirm, stop games, then quit
├── routes.rs     Route + ROUTES   ← registry 1: sidebar pages
├── sidebar.rs    IconRail (renders ROUTES)
├── title_bar.rs  custom title bar (search placeholder, downloads popover)
├── theme.rs      Lodestone light/dark themes, preference → active theme
├── assets.rs     icon asset source (add extra Lucide icons here)
├── model/        AppModel, LibraryItem, mock data — no I/O
│   ├── live.rs       the core bridge: event pump, play/stop, jobs, notices
│   └── logs.rs       LogStore: per-instance 50k-line ring buffers
└── views/
    ├── library/      virtualised grouped grid
    ├── new_instance/ the New Instance dialog
    ├── downloads.rs  the downloads popover (running + recent jobs, Cancel)
    ├── instance/     tabbed detail         ← registry 2: INSTANCE_TABS
    ├── settings/     settings pages        ← registry 3: SETTINGS_SECTIONS
    ├── browse/       placeholder
    └── widgets.rs    shared bits (instance tile, empty state, …)
```

Each feature lives in its own `views/<feature>/` module and exports a `const` describing
itself; the registries are plain `static` slices, so adding a feature is **one line**.

## Registration points

### 1. Sidebar pages — `routes.rs`

```rust
// views/<feature>/mod.rs
pub const ROUTE: RouteEntry = RouteEntry {
    section: "downloads",             // unique; element id is `nav-downloads`
    label: "Downloads",               // tooltip
    icon: IconName::Download,         // Lucide (see assets.rs for non-default icons)
    placement: Placement::Main,       // or Footer
    route: || Route::Page(PageId("downloads")),   // or your own Route variant
    build: |model, _window, cx| cx.new(|cx| DownloadsView::new(model.clone(), cx)).into(),
};

// routes.rs
#[rustfmt::skip]
pub static ROUTES: &[RouteEntry] = &[
    library::ROUTE,
    browse::ROUTE,
    downloads::ROUTE,   // ← your one line (also add `downloads` to the `use crate::views::{…}` import
                        //   and `pub mod downloads;` to views/mod.rs)
    settings::ROUTE,
];
```

The button, tooltip, active highlight and `⌘N` shortcut (N = position on the rail, main group
first) come from the entry. The view is built once and cached while the app runs.

### 2. Instance tabs — `views/instance/mod.rs`

```rust
// views/<feature>/mod.rs  (or views/instance/<tab>.rs)
pub const TAB: InstanceTabEntry = InstanceTabEntry {
    tab: InstanceTab("worlds"),
    label: "Worlds",
    icon: IconName::Globe,
    build: |key, model, _window, cx| cx.new(|cx| Worlds::new(key.clone(), model.clone(), cx)).into(),
};

// views/instance/mod.rs
#[rustfmt::skip]
pub static INSTANCE_TABS: &[InstanceTabEntry] = &[
    overview::TAB,
    content::TAB,
    logs::TAB,
    worlds::TAB,        // ← your one line (plus `mod worlds;` next to the others)
    settings::TAB,
];
```

`InstanceTab` is a string id, not an enum, so tabs never touch a shared type. The first entry is
where an instance opens. Tab views are cached per instance and rebuilt when you open another one.
Switching tabs rewrites the current `Route::Instance(key, tab)`; it does not grow the back stack.

### 3. Settings sections — `views/settings/mod.rs`

```rust
// views/settings/<section>.rs  (or views/<feature>/)
pub const SECTION: SettingsSection = SettingsSection {
    id: "accounts",
    build: |model| {
        let (read, write) = (model.clone(), model.clone());
        SettingPage::new("Accounts")
            .icon(Icon::new(IconName::User))
            // A page needs at least one item in a group, or the sidebar hides it.
            .group(SettingGroup::new().item(SettingItem::new(
                "Close launcher on game start",
                SettingField::switch(
                    move |cx| read.read(cx).settings.close_on_launch,
                    move |value, cx| {
                        write.update(cx, |m, cx| {
                            m.settings.close_on_launch = value;
                            cx.notify();
                        })
                    },
                ),
            )))
    },
};

// views/settings/mod.rs
#[rustfmt::skip]
pub static SETTINGS_SECTIONS: &[SettingsSection] = &[
    general::SECTION,
    accounts::SECTION,  // ← your one line (plus `mod accounts;`)
    java::SECTION,
    appearance::SECTION,
];
```

Fields read and write `AppModel` through the captured `Entity<AppModel>`
(`SettingField::switch(|cx| model.read(cx)…, |value, cx| model.update(cx, …))`).

## Talking to the core

`AppModel::with_core(core)` holds a `lodestone_core::Core`; the shell calls `model.connect(cx)`
once, which subscribes to `core.subscribe()` and loads the library. The pump task drains every
event that is ready (up to 4096), applies them in **one** model update, then waits a frame
(16 ms), so progress and log floods cost at most ~60 updates a second. Feature code:

* **Calls** — `core.<feature>().<call>()` returns a `CoreTask<T>`; await it inside
  `cx.spawn(async move |this, cx| …)` and store the `Task` (dropping it cancels the call).
* **Events** — handle new `CoreEvent` variants in `AppModel::apply_events` (`model/live.rs`);
  keep a `_ => {}` arm, the enum is `#[non_exhaustive]`.
* **Errors** — `model.notify_error(title, &error, cx)` emits a `Notice`; the shell shows it as a
  notification with the error kind.
* **Logs** — `model.log_store(cx)` is a separate entity, so streaming lines only re-render the
  Logs tab, not the shell.
* **Missed events** — on `CoreEvent::Lagged` the pump drops its receiver and what is queued in
  it, and resyncs from `core.launch().subscribe_with_snapshot()` (taken atomically with a new
  subscription, so no line is lost or shown twice).
* **Writes** — core changes (create, rename, delete, settings, accounts) run to completion even
  if you drop their task (closing a dialog); reads and jobs are cancelled on drop.
* **Quitting** — `app/quit.rs`: ⌘Q, the app menu and closing the window ask before stopping
  running games; a system `terminate:` stops them in the app-quit hook. Games get
  `KILL_GRACE` to exit before SIGKILL; while a game is stopping its button is "Force stop".

## Conventions

* The model is the only thing views share. Mutate it through `AppModel` methods (they notify);
  views `cx.observe` it. Add fields additively.
* Virtualise every list/grid (`v_virtual_list`); never decode images or fetch URLs in views.
* Give anything a test needs to find a stable id and `.test_support()` (see `TESTING.md`).
* Keep each registry **one entry per line with a trailing comma** under `#[rustfmt::skip]`, so
  parallel PRs add lines without conflicting. Tests must look pages and tabs up **by id**
  (`common::tab_id`, `common::settings_page_id`, `common::shortcut_for`), never by position, so
  inserting an entry anywhere never breaks them.
* Keep `render` free of blocking work. No `std::fs` in this crate.

## Preview

```sh
cargo run -p lodestone                                       # real core (set LODESTONE_DATA_DIR to a temp dir)
cargo run -p lodestone-ui --example preview -- --theme light --route settings
```
