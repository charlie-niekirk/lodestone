//! Lodestone desktop UI (GPUI Kit). Never performs I/O directly: all
//! network, disk and process work goes through `lodestone-core`.
//!
//! Phase 0 hello-world window; PR 103 replaces it with the app shell.

use gpui_kit::component::button::*;
use gpui_kit::*;

struct Hello;

impl Render for Hello {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_xl().child(lodestone_types::PRODUCT_NAME))
            .child(Button::new("hello").primary().label("Hello, GPUI Kit"))
    }
}

/// Open the main window and run the event loop until the app quits.
pub fn run() {
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(960.), px(640.)),
                cx,
            ))),
            ..WindowOptions::default()
        };
        gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Hello))
            .expect("failed to open window");
        cx.activate(true);
    });
}
