//! Shared UI-test harness. Later PRs: `mod common;` at the top of your `tests/*.rs`.
//!
//! ```ignore
//! let h = common::open(cx, AppModel::mock());
//! h.click(cx, "nav-settings");
//! assert_eq!(h.route(cx), Route::Settings);
//! ```
#![allow(dead_code)]

use gpui_kit::AppContext as _;
use gpui_kit::component::ActiveTheme;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, ElementId, Entity, Point, TestAppContext, Window, WindowBounds,
    WindowOptions, px, size,
};
use lodestone_ui::AppShell;
use lodestone_ui::model::AppModel;
use lodestone_ui::routes::Route;

/// Default test window; wide enough for three card columns.
pub const WIDTH: f32 = 1200.;
pub const HEIGHT: f32 = 800.;

/// `cmd-<key>` on macOS, `ctrl-<key>` elsewhere — the shell's "secondary" modifier.
pub fn secondary(key: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{modifier}-{key}")
}

pub struct Harness {
    pub window: AnyWindowHandle,
    pub shell: Entity<AppShell>,
    pub model: Entity<AppModel>,
}

/// Open the whole app shell in a headless window at the default size.
pub fn open(cx: &mut TestAppContext, model: AppModel) -> Harness {
    open_sized(cx, model, size(px(WIDTH), px(HEIGHT)))
}

pub fn open_sized(
    cx: &mut TestAppContext,
    model: AppModel,
    window_size: gpui_kit::Size<gpui_kit::Pixels>,
) -> Harness {
    cx.update(lodestone_ui::init);
    let (window, shell) = cx.update(|cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::default(),
                size: window_size,
            })),
            ..Default::default()
        };
        lodestone_ui::open_window(model, options, cx).expect("open test window")
    });
    let model = cx.update(|cx| shell.read(cx).model().clone());
    let harness = Harness {
        window,
        shell,
        model,
    };
    harness.render(cx);
    harness
}

impl Harness {
    /// Run `f` inside the window, then let pending effects settle.
    pub fn with_window<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        cx.update_window(self.window, |_, window, cx| f(window, cx))
            .expect("window is open")
    }

    /// Re-render after external changes.
    pub fn render(&self, cx: &mut TestAppContext) {
        self.with_window(cx, |window, cx| window.render_frame(cx));
    }

    pub fn click(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        let id = id.into();
        self.with_window(cx, |window, cx| window.click(id, cx));
    }

    pub fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.with_window(cx, |window, cx| window.press(key, cx));
    }

    pub fn exists(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) -> bool {
        let id = id.into();
        self.with_window(cx, |window, _| window.try_find(id).is_some())
    }

    pub fn route(&self, cx: &mut TestAppContext) -> Route {
        cx.update(|cx| self.model.read(cx).route().clone())
    }

    pub fn is_dark(&self, cx: &mut TestAppContext) -> bool {
        cx.update(|cx| cx.theme().is_dark())
    }
}
