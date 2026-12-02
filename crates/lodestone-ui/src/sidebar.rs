//! The slim icon rail. Entries come from [`crate::routes::ROUTES`].

use crate::model::AppModel;
use crate::routes::{self, Placement, RouteEntry};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Selectable, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, SharedString, Window, div, px};

/// Width of the icon rail.
pub const RAIL_WIDTH: f32 = 56.;

/// Element id of a rail button; tests click these.
pub fn nav_id(section: &str) -> SharedString {
    format!("nav-{section}").into()
}

#[derive(IntoElement)]
pub struct IconRail {
    active: &'static str,
    model: Entity<AppModel>,
}

impl IconRail {
    pub fn new(active: &'static str, model: Entity<AppModel>) -> Self {
        Self { active, model }
    }

    fn entry_button(&self, entry: &'static RouteEntry, cx: &App) -> impl IntoElement {
        let active = entry.section == self.active;
        let model = self.model.clone();
        let accent = cx.theme().primary;
        div()
            .relative()
            .child(
                // Active marker on the rail's inner edge.
                div()
                    .absolute()
                    .left(px(-8.))
                    .top(px(8.))
                    .w(px(3.))
                    .h(px(20.))
                    .rounded_r_md()
                    .bg(if active { accent } else { accent.opacity(0.0) }),
            )
            .child(
                Button::new(nav_id(entry.section))
                    .ghost()
                    .icon(Icon::new(entry.icon))
                    .tooltip(entry.label)
                    .selected(active)
                    .on_click(move |_, _, cx| {
                        let route = (entry.route)();
                        model.update(cx, |m, cx| m.go(route, cx));
                    }),
            )
    }
}

impl RenderOnce for IconRail {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let main = routes::ROUTES
            .iter()
            .filter(|e| e.placement == Placement::Main)
            .map(|e| self.entry_button(e, cx).into_any_element())
            .collect::<Vec<_>>();
        let footer = routes::ROUTES
            .iter()
            .filter(|e| e.placement == Placement::Footer)
            .map(|e| self.entry_button(e, cx).into_any_element())
            .collect::<Vec<_>>();

        v_flex()
            .id("icon-rail")
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .py_2()
            .gap_1()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .children(main)
            .child(div().flex_1())
            .child(
                // Accounts arrive with PR-109; keep the slot so the layout is final.
                Button::new("nav-accounts")
                    .ghost()
                    .icon(Icon::new(IconName::CircleUser))
                    .tooltip("Accounts")
                    .disabled(true),
            )
            .children(footer)
    }
}
