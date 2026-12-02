//! The New Instance dialog: name, group, a searchable, virtualised version picker
//! (releases, optionally snapshots and old versions, with release dates) and the loader
//! (only Vanilla until PR-201). Create runs through `core.instances().create`.

use crate::model::AppModel;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Selectable, Sizable, StyledExt, VirtualListScrollHandle,
    WindowExt as _, h_flex, v_flex, v_virtual_list,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, Pixels, Render, ScrollStrategy, SharedString, Size,
    Subscription, Task, TestSupportExt as _, Window, div, px, size,
};
use lodestone_core::types::{Loader, McVersion};
use lodestone_core::{Core, NewInstance, VersionList, VersionSummary};
use std::ops::Range;
use std::rc::Rc;

const ROW_HEIGHT: f32 = 30.;
const LIST_HEIGHT: f32 = 260.;

/// Open the dialog. No-op without a core (mock data).
pub fn open(model: &Entity<AppModel>, window: &mut Window, cx: &mut App) {
    let Some(core) = model.read(cx).core().cloned() else {
        return;
    };
    let model = model.clone();
    // Created once per opening: the dialog builder may run on every rebuild.
    let form = cx.new(|cx| NewInstanceForm::new(model, core, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("New instance").w(px(560.)).child(form.clone())
    });
}

enum Versions {
    Loading,
    Loaded(VersionList),
    Failed(String),
}

pub struct NewInstanceForm {
    model: Entity<AppModel>,
    core: Core,
    name: Entity<InputState>,
    group: Entity<InputState>,
    search: Entity<InputState>,
    snapshots: bool,
    versions: Versions,
    /// Indices into the loaded list that pass the search and snapshot filter.
    visible: Vec<usize>,
    sizes: Rc<Vec<Size<Pixels>>>,
    selected: Option<McVersion>,
    creating: bool,
    error: Option<String>,
    scroll: VirtualListScrollHandle,
    _load: Task<()>,
    _create: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl NewInstanceForm {
    pub fn new(
        model: Entity<AppModel>,
        core: Core,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Name (defaults to the version)"));
        let group = cx.new(|cx| InputState::new(window, cx).placeholder("Group (optional)"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search versions"));
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refilter(cx);
                }
            }),
            cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create(window, cx);
                }
            }),
        ];
        let task = core.versions().list();
        let load = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.versions = match result {
                    Ok(list) => {
                        this.selected = Some(list.latest_release.clone());
                        Versions::Loaded(list)
                    }
                    Err(e) => Versions::Failed(e.to_string()),
                };
                this.refilter(cx);
            });
        });
        Self {
            model,
            core,
            name,
            group,
            search,
            snapshots: false,
            versions: Versions::Loading,
            visible: Vec::new(),
            sizes: Rc::default(),
            selected: None,
            creating: false,
            error: None,
            scroll: VirtualListScrollHandle::new(),
            _load: load,
            _create: None,
            _subscriptions: subscriptions,
        }
    }

    /// Releases always; snapshots and old alpha/beta only when asked for.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.visible = match &self.versions {
            Versions::Loaded(list) => list
                .versions
                .iter()
                .enumerate()
                .filter(|(_, v)| self.snapshots || v.is_release())
                .filter(|(_, v)| query.is_empty() || v.id.as_str().to_lowercase().contains(&query))
                .map(|(ix, _)| ix)
                .collect(),
            _ => Vec::new(),
        };
        self.sizes = Rc::new(vec![size(px(0.), px(ROW_HEIGHT)); self.visible.len()]);
        cx.notify();
    }

    fn version(&self, ix: usize) -> Option<&VersionSummary> {
        match &self.versions {
            Versions::Loaded(list) => list.versions.get(ix),
            _ => None,
        }
    }

    fn select(&mut self, id: McVersion, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.error = None;
        cx.notify();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        let Some(version) = self.selected.clone() else {
            self.error = Some("Pick a Minecraft version.".into());
            cx.notify();
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        let group = self.group.read(cx).value().trim().to_owned();
        let new = NewInstance {
            name: if name.is_empty() {
                version.to_string()
            } else {
                name
            },
            group: (!group.is_empty()).then_some(group),
            game_version: version,
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        };
        self.creating = true;
        self.error = None;
        let task = self.core.instances().create(new);
        let model = self.model.clone();
        self._create = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.creating = false;
                match result {
                    Ok(instance) => {
                        model.update(cx, |m, cx| m.instance_created(&instance, cx));
                        window.close_dialog(cx);
                    }
                    Err(e) => this.error = Some(e.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (muted, accent, accent_fg) = (
            theme.muted_foreground,
            theme.accent,
            theme.accent_foreground,
        );
        self.visible[range]
            .iter()
            .filter_map(|&ix| self.version(ix).cloned())
            .map(|v| {
                let selected = self.selected.as_ref() == Some(&v.id);
                let id = v.id.clone();
                h_flex()
                    .id(SharedString::from(format!("version-{}", v.id)))
                    .test_support()
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .px_3()
                    .gap_3()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |row| row.bg(accent).text_color(accent_fg))
                    .hover(|row| row.bg(accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(id.clone(), cx)))
                    .child(div().flex_1().text_sm().child(v.id.to_string()))
                    .when(!v.is_release(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(v.kind.as_str().to_owned()),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(v.release_date.clone()),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn version_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.versions {
            Versions::Loading => div()
                .id("versions-loading")
                .test_support()
                .h(px(LIST_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child("Loading versions…")
                .into_any_element(),
            Versions::Failed(message) => div()
                .id("versions-failed")
                .test_support()
                .h(px(LIST_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(format!("Couldn't load the version list: {message}"))
                .into_any_element(),
            Versions::Loaded(_) if self.visible.is_empty() => div()
                .h(px(LIST_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child("No versions match.")
                .into_any_element(),
            Versions::Loaded(_) => div()
                .id("version-list")
                .test_support()
                .h(px(LIST_HEIGHT))
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .p_1()
                .child(
                    v_virtual_list(
                        cx.entity(),
                        "version-rows",
                        self.sizes.clone(),
                        |this, range, _window, cx| this.render_rows(range, cx),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .into_any_element(),
        }
    }
}

fn label(text: &'static str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

impl Render for NewInstanceForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.version_list(cx);
        let can_create = self.selected.is_some() && !self.creating;
        let selected = self
            .selected
            .as_ref()
            .map_or_else(|| "none".to_owned(), ToString::to_string);
        v_flex()
            .id("new-instance-dialog")
            .test_support()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(label("Name", cx))
                            .child(Input::new(&self.name)),
                    )
                    .child(
                        v_flex()
                            .w(px(180.))
                            .gap_1()
                            .child(label("Group", cx))
                            .child(Input::new(&self.group)),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(label("Version", cx))
                            .child(div().flex_1())
                            .child(
                                Button::new("show-snapshots")
                                    .xsmall()
                                    .ghost()
                                    .label("Snapshots & old versions")
                                    .selected(self.snapshots)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.snapshots = !this.snapshots;
                                        this.refilter(cx);
                                        if let Some(sel) = this.selected.clone()
                                            && let Some(pos) = this.visible.iter().position(|&ix| {
                                                this.version(ix).is_some_and(|v| v.id == sel)
                                            })
                                        {
                                            this.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                                        }
                                    })),
                            ),
                    )
                    .child(
                        Input::new(&self.search)
                            .small()
                            .prefix(Icon::new(IconName::Search)),
                    )
                    .child(list),
            )
            .child(
                v_flex().gap_1().child(label("Loader", cx)).child(
                    h_flex().gap_1().child(
                        Button::new("loader-vanilla")
                            .small()
                            .label("Vanilla")
                            .selected(true)
                            .tooltip("Mod loaders arrive in a later update"),
                    ),
                ),
            )
            .when_some(self.error.clone(), |form, error| {
                form.child(
                    div()
                        .id("new-instance-error")
                        .test_support()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("Minecraft {selected} · Vanilla")),
                    )
                    .child(
                        Button::new("cancel-new-instance")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("create-instance")
                            .primary()
                            .label(if self.creating {
                                "Creating…"
                            } else {
                                "Create"
                            })
                            .disabled(!can_create)
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}
