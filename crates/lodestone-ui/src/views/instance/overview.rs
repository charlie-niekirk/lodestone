//! Overview tab: the facts we know about the instance.

use super::{InstanceTab, InstanceTabEntry};
use crate::model::{AppModel, InstanceKey, InstanceState, relative_time};
use crate::views::widgets::fact;
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, Render, Subscription, Window, div};

pub const TAB: InstanceTabEntry = InstanceTabEntry {
    tab: InstanceTab::OVERVIEW,
    label: "Overview",
    icon: IconName::LayoutDashboard,
    build: |key, model, _, cx| {
        cx.new(|cx| Overview::new(key.clone(), model.clone(), cx))
            .into()
    },
};

struct Overview {
    key: InstanceKey,
    model: Entity<AppModel>,
    _sub: Subscription,
}

impl Overview {
    fn new(key: InstanceKey, model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            key,
            model,
            _sub: sub,
        }
    }
}

impl Render for Overview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let Some(item) = model.instance(&self.key).cloned() else {
            return div().into_any_element();
        };
        let now = model.now;
        let status = match item.state {
            InstanceState::Idle => "Ready to play".to_owned(),
            InstanceState::Running => "Running".to_owned(),
            InstanceState::Installing { progress } => {
                format!("Installing ({:.0}%)", progress * 100.0)
            }
            InstanceState::Launching { stage, progress } => match progress {
                Some(p) => format!("{stage} ({:.0}%)", p * 100.0),
                None => stage,
            },
            InstanceState::Stopping => "Stopping…".to_owned(),
        };
        let border = cx.theme().border;
        let surface = cx.theme().popover;
        div()
            .id("overview")
            .test_support()
            .size_full()
            .px_6()
            .py_4()
            .child(
                v_flex()
                    .gap_5()
                    .p_5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .child(
                        h_flex()
                            .gap_10()
                            .flex_wrap()
                            .child(fact("Game version", item.version.to_string(), cx))
                            .child(fact("Loader", item.loader.to_string(), cx))
                            .child(fact(
                                "Group",
                                item.group.clone().unwrap_or_else(|| "Ungrouped".into()),
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_10()
                            .flex_wrap()
                            .child(fact(
                                "Last played",
                                relative_time(item.last_played, now),
                                cx,
                            ))
                            .child(fact("Status", status, cx)),
                    ),
            )
            .into_any_element()
    }
}
