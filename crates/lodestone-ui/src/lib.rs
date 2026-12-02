//! Lodestone desktop UI (GPUI Kit). Never performs I/O directly: all
//! network, disk and process work goes through `lodestone-core`.
//!
//! * [`run_with_core`] opens the app on a running [`lodestone_core::Core`]; [`run`] shows mock
//!   data; [`run_with`] takes any [`AppModel`] (tests, fixtures, previews).
//! * Features register themselves in one of three registries; see `README.md`.

pub mod app;
pub mod assets;
pub mod model;
pub mod routes;
pub mod sidebar;
pub mod theme;
pub mod title_bar;
pub mod views;

pub use app::AppShell;
pub use model::AppModel;

use gpui_kit::component::TitleBar;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, WindowBounds, WindowOptions, px, size,
};

/// Initialise GPUI Kit, the Lodestone theme and the keyboard shortcuts.
/// Call once per `App` before opening a window (tests call it too).
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    theme::install(cx);
    app::bind_keys(cx);
    app::quit::init(cx);
}

/// Window options for the main window: custom title bar, sensible minimum size.
pub fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1180.), px(760.)),
            cx,
        ))),
        window_min_size: Some(size(px(760.), px(520.))),
        ..TitleBar::window_options()
    }
}

/// Open the shell for `model` in a new window.
pub fn open_window(
    model: AppModel,
    options: WindowOptions,
    cx: &mut App,
) -> gpui_kit::Result<(AnyWindowHandle, Entity<AppShell>)> {
    let model = cx.new(|_| model);
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| AppShell::new(model, window, cx))
    })
}

/// Run the app on mock data until the last window closes.
pub fn run() {
    run_with(AppModel::mock());
}

/// Run the app on the real backend.
pub fn run_with_core(core: lodestone_core::Core) {
    run_with(AppModel::with_core(core));
}

/// Run the app on a given model.
pub fn run_with(model: AppModel) {
    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(move |cx| {
            init(cx);
            app::quit::set_menus(cx);
            let options = window_options(cx);
            match open_window(model, options, cx) {
                Ok(_) => cx.activate(true),
                Err(error) => {
                    tracing::error!(%error, "failed to open the main window");
                    cx.quit();
                }
            }
        });
}
