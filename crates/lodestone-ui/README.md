# lodestone-ui

The Lodestone desktop UI, built with GPUI Kit 0.12. **It never does I/O.** It renders an
`AppModel` (see `src/model/`); PR-108 fills that model from `lodestone-core`. Until then
`lodestone_ui::run()` shows 40 mock instances.

```text
src/
├── lib.rs        run(), run_with(AppModel), init(), open_window()
├── app.rs        AppShell: title bar + icon rail + routed content, keyboard shortcuts
├── routes.rs     Route + ROUTES   ← registry 1: sidebar pages
├── sidebar.rs    IconRail (renders ROUTES)
├── title_bar.rs  custom title bar (search + downloads placeholders)
├── theme.rs      Lodestone light/dark themes, preference → active theme
├── assets.rs     icon asset source (add extra Lucide icons here)
├── model/        AppModel, LibraryItem, mock data — no I/O
└── views/
    ├── library/      virtualised grouped grid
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
pub static ROUTES: &[RouteEntry] = &[library::ROUTE, browse::ROUTE, downloads::ROUTE, settings::ROUTE];
//                                                                     ^^^^^^^^^^^^^^^ one line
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
pub static INSTANCE_TABS: &[InstanceTabEntry] = &[overview::TAB, content::TAB, logs::TAB, worlds::TAB, settings::TAB];
```

`InstanceTab` is a string id, not an enum, so tabs never touch a shared type. The first entry is
where an instance opens. Tab views are cached per instance and rebuilt when you open another one.
Switching tabs rewrites the current `Route::Instance(key, tab)`; it does not grow the back stack.

### 3. Settings sections — `views/settings/mod.rs`

```rust
// views/settings/<section>.rs  (or views/<feature>/)
pub const SECTION: SettingsSection = SettingsSection {
    id: "accounts",
    build: |model| SettingPage::new("Accounts").icon(Icon::new(IconName::User)).group(/* … */),
};

// views/settings/mod.rs
pub static SETTINGS_SECTIONS: &[SettingsSection] = &[general::SECTION, accounts::SECTION, java::SECTION, appearance::SECTION];
```

Fields read and write `AppModel` through the captured `Entity<AppModel>`
(`SettingField::switch(|cx| model.read(cx)…, |value, cx| model.update(cx, …))`).

## Conventions

* The model is the only thing views share. Mutate it through `AppModel` methods (they notify);
  views `cx.observe` it. Add fields additively.
* Virtualise every list/grid (`v_virtual_list`); never decode images or fetch URLs in views.
* Give anything a test needs to find a stable id and `.test_support()` (see `TESTING.md`).
* Keep `render` free of blocking work. No `std::fs` in this crate.

## Preview

```sh
cargo run -p lodestone                                       # mock data, follows the OS theme
cargo run -p lodestone-ui --example preview -- --theme light --route settings
```
