//! The library: a virtualised, grouped grid of instance cards.

use crate::model::{AppModel, InstanceKey, InstanceState, LibraryItem, SortOrder, relative_time};
use crate::routes::{Placement, Route, RouteEntry};
use crate::views::widgets::{empty_state, instance_tile};
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::component::progress::{Progress, ProgressCircle};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Selectable, Sizable, StyledExt, VirtualListScrollHandle,
    h_flex, v_flex, v_virtual_list,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, Pixels, Render, Size, Subscription, Window, container_query,
    div, px, size,
};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

/// Sidebar registration (see `routes.rs`).
pub const ROUTE: RouteEntry = RouteEntry {
    section: "library",
    label: "Library",
    icon: IconName::Library,
    placement: Placement::Main,
    route: || Route::Library,
    build: |model, _, cx| cx.new(|cx| LibraryView::new(model.clone(), cx)).into(),
};

const PAGE_PADDING: f32 = 24.;
const GAP: f32 = 12.;
const CARD_MIN_WIDTH: f32 = 300.;
const CARD_HEIGHT: f32 = 92.;
const HEADER_HEIGHT: f32 = 44.;
const UNGROUPED: &str = "Ungrouped";

/// One virtualised row: either a group heading or a run of cards.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Header {
        title: String,
        count: usize,
    },
    /// Indices into `AppModel::library`; at most `columns` of them.
    Cards(Vec<usize>),
}

/// The grid flattened to rows for a given column count.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub columns: usize,
    pub rows: Vec<Row>,
}

impl Layout {
    /// Group, sort and chunk `library`. Group headers appear only when at least one
    /// instance is in a named group; named groups sort by name, "Ungrouped" last.
    pub fn compute(library: &[LibraryItem], sort: SortOrder, columns: usize) -> Self {
        let columns = columns.max(1);
        let mut groups: BTreeMap<Option<&str>, Vec<usize>> = BTreeMap::new();
        for (ix, item) in library.iter().enumerate() {
            groups.entry(item.group.as_deref()).or_default().push(ix);
        }
        let grouped = groups.keys().any(Option::is_some);
        // `BTreeMap` puts `None` first; the grid wants it last.
        let ungrouped = groups.remove(&None);
        let mut ordered: Vec<(Option<&str>, Vec<usize>)> = groups.into_iter().collect();
        ordered.extend(ungrouped.map(|ix| (None, ix)));

        let mut rows = Vec::new();
        for (group, mut ixs) in ordered {
            match sort {
                SortOrder::Name => ixs.sort_by_cached_key(|&i| library[i].name.to_lowercase()),
                // Most recent first, never-played last, ties by name.
                SortOrder::LastPlayed => ixs.sort_by_cached_key(|&i| {
                    (
                        std::cmp::Reverse(library[i].last_played),
                        library[i].name.to_lowercase(),
                    )
                }),
            }
            if grouped {
                rows.push(Row::Header {
                    title: group.unwrap_or(UNGROUPED).to_owned(),
                    count: ixs.len(),
                });
            }
            rows.extend(ixs.chunks(columns).map(|c| Row::Cards(c.to_vec())));
        }
        Layout { columns, rows }
    }

    pub fn row_height(row: &Row) -> Pixels {
        match row {
            Row::Header { .. } => px(HEADER_HEIGHT),
            Row::Cards(_) => px(CARD_HEIGHT + GAP),
        }
    }

    /// Number of cards across for `available` pixels of width.
    pub fn columns_for(available: f32) -> usize {
        (((available + GAP) / (CARD_MIN_WIDTH + GAP)).floor() as usize).max(1)
    }
}

/// What the cached [`Layout`] was computed from.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CacheKey {
    revision: u64,
    sort: SortOrder,
    columns: usize,
    width: u32,
}

pub struct LibraryView {
    model: Entity<AppModel>,
    /// Grouped/sorted/chunked rows; recomputed only when [`CacheKey`] changes, so
    /// frequent progress updates from the core never regroup the grid.
    layout: Rc<Layout>,
    sizes: Rc<Vec<Size<Pixels>>>,
    cache_key: Option<CacheKey>,
    scroll: VirtualListScrollHandle,
    _model_subscription: Subscription,
}

impl LibraryView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            model,
            layout: Rc::default(),
            sizes: Rc::default(),
            cache_key: None,
            scroll: VirtualListScrollHandle::new(),
            _model_subscription: subscription,
        }
    }

    /// Recompute rows only if the data version, sort, column count or width changed.
    fn ensure_layout(&mut self, width: Pixels, cx: &App) {
        let model = self.model.read(cx);
        let columns = Layout::columns_for(f32::from(width) - 2. * PAGE_PADDING);
        let key = CacheKey {
            revision: model.library_revision(),
            sort: model.sort,
            columns,
            width: f32::from(width).round() as u32,
        };
        if self.cache_key == Some(key) {
            return;
        }
        let layout = Layout::compute(model.library(), model.sort, columns);
        self.sizes = Rc::new(
            layout
                .rows
                .iter()
                .map(|row| size(width, Layout::row_height(row)))
                .collect(),
        );
        self.layout = Rc::new(layout);
        self.cache_key = Some(key);
    }

    /// The virtual list, sized by the measured width of the content area.
    fn render_grid(&mut self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_layout(width, cx);
        v_virtual_list(
            cx.entity(),
            "library-rows",
            self.sizes.clone(),
            move |this, range: Range<usize>, _window, cx| {
                let layout = this.layout.clone();
                layout.rows[range]
                    .iter()
                    .map(|row| this.render_row(row, width, layout.columns, cx))
                    .collect()
            },
        )
        .track_scroll(&self.scroll)
        .size_full()
        .into_any_element()
    }

    fn open(&self, key: &InstanceKey, cx: &mut App) {
        let key = key.clone();
        self.model
            .update(cx, |model, cx| model.open_instance(key, cx));
    }

    fn toolbar(&self, count: usize, sort: SortOrder, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.clone();
        let sort_button = |id: &'static str, label: &'static str, order: SortOrder| {
            let model = model.clone();
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .selected(sort == order)
                .on_click(move |_, _, cx| model.update(cx, |m, cx| m.set_sort(order, cx)))
        };
        h_flex()
            .px(px(PAGE_PADDING))
            .pt_4()
            .pb_2()
            .gap_3()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_xl().font_semibold().child("Library"))
                    .child(
                        div()
                            .id("library-count")
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "{count} instance{}",
                                if count == 1 { "" } else { "s" }
                            )),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Sort"),
                    )
                    .child(sort_button("sort-name", "Name", SortOrder::Name))
                    .child(sort_button(
                        "sort-last-played",
                        "Last played",
                        SortOrder::LastPlayed,
                    )),
            )
            .child({
                let live = self.model.read(cx).core().is_some();
                let model = self.model.clone();
                Button::new("new-instance")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::Plus))
                    .label("New instance")
                    .when(!live, |b| b.tooltip("Needs the launcher core (mock data)"))
                    .disabled(!live)
                    .on_click(move |_, window, cx| {
                        crate::views::new_instance::open(&model, window, cx);
                    })
            })
            .into_any_element()
    }

    fn render_row(
        &self,
        row: &Row,
        width: Pixels,
        columns: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            Row::Header { title, count } => h_flex()
                .w(width)
                .h(Layout::row_height(row))
                .px(px(PAGE_PADDING))
                .pt_3()
                .gap_2()
                .items_center()
                .child(div().text_sm().font_semibold().child(title.clone()))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(count.to_string()),
                )
                .into_any_element(),
            Row::Cards(ixs) => {
                let model = self.model.read(cx);
                let now = model.now;
                let cards: Vec<(LibraryItem, i64)> = ixs
                    .iter()
                    .map(|&i| (model.library()[i].clone(), now))
                    .collect();
                let spacers = columns.saturating_sub(cards.len());
                let cards: Vec<AnyElement> = cards
                    .into_iter()
                    .map(|(item, now)| self.card(item, now, cx))
                    .collect();
                h_flex()
                    .w(width)
                    .h(Layout::row_height(row))
                    .px(px(PAGE_PADDING))
                    .pb(px(GAP))
                    .gap(px(GAP))
                    .children(cards)
                    .children((0..spacers).map(|_| div().flex_1().min_w_0()))
                    .into_any_element()
            }
        }
    }

    fn card(&self, item: LibraryItem, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let (border, ring, surface, muted, success) = {
            let t = cx.theme();
            (t.border, t.ring, t.popover, t.muted_foreground, t.success)
        };
        let key = item.key.clone();
        let model = self.model.clone();
        let running = item.state.is_running();
        let launching = matches!(item.state, InstanceState::Launching { .. });
        let installing = matches!(item.state, InstanceState::Installing { .. });
        // Stopping: the button becomes "Force stop" (a second stop request kills the game).
        let stopping = item.state == InstanceState::Stopping;

        let status: AnyElement = match &item.state {
            InstanceState::Installing { progress } => h_flex()
                .gap_2()
                .items_center()
                .child(
                    Progress::new(format!("progress-{key}"))
                        .value(progress * 100.0)
                        .w(px(96.)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("Installing {:.0}%", progress * 100.0)),
                )
                .into_any_element(),
            InstanceState::Launching { stage, progress } => h_flex()
                .id(format!("status-{key}"))
                .test_support()
                .gap_2()
                .items_center()
                .min_w_0()
                .child(
                    ProgressCircle::new(format!("progress-{key}"))
                        .value(progress.unwrap_or(0.) * 100.0)
                        .loading(progress.is_none())
                        .xsmall(),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(match progress {
                            Some(p) => format!("{stage} {:.0}%", p * 100.0),
                            None => stage.clone(),
                        }),
                )
                .into_any_element(),
            InstanceState::Stopping => div()
                .text_xs()
                .text_color(muted)
                .child("Stopping…")
                .into_any_element(),
            InstanceState::Running => h_flex()
                .gap_1p5()
                .items_center()
                .child(div().size_2().rounded_full().bg(success))
                .child(div().text_xs().text_color(success).child("Running"))
                .into_any_element(),
            InstanceState::Idle => div()
                .text_xs()
                .text_color(muted)
                .child(relative_time(item.last_played, now))
                .into_any_element(),
        };

        let play = {
            let model = model.clone();
            let key = key.clone();
            Button::new(format!("play-{key}"))
                .small()
                .icon(Icon::new(if running || launching || stopping {
                    IconName::Square
                } else {
                    IconName::Play
                }))
                .tooltip(if running {
                    "Stop"
                } else if stopping {
                    "Force stop"
                } else if launching {
                    "Cancel"
                } else {
                    "Play"
                })
                .map(|b| {
                    if running || launching || stopping {
                        b.danger()
                    } else {
                        b.primary()
                    }
                })
                .disabled(installing)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    model.update(cx, |m, cx| m.play_or_stop(&key, cx));
                })
        };

        let tile = instance_tile(&item, px(52.), cx);
        let open_key = key.clone();
        let menu_key = key.clone();
        let menu_model = model.clone();
        let this = cx.entity();

        let card = div()
            .id(format!("card-{key}"))
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(surface)
            .cursor_pointer()
            .hover(|s| s.border_color(ring))
            .on_click(move |_, _, cx| {
                this.update(cx, |view, cx| view.open(&open_key, cx));
            })
            .test_support()
            .child(tile)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().font_semibold().truncate().child(item.name.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .truncate()
                            .child(format!("{} · {}", item.version, item.loader)),
                    )
                    .child(status),
            )
            .child(play)
            .context_menu(move |menu, _, _| {
                let open = {
                    let (model, key) = (menu_model.clone(), menu_key.clone());
                    PopupMenuItem::new("Open").on_click(move |_, _, cx| {
                        let key = key.clone();
                        model.update(cx, |m, cx| m.open_instance(key, cx));
                    })
                };
                menu.item(open)
                    .item(PopupMenuItem::separator())
                    .item(PopupMenuItem::new("Duplicate").disabled(true))
                    .item(PopupMenuItem::new("Delete").disabled(true).danger())
            });

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(card)
            .into_any_element()
    }
}

impl Render for LibraryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (count, sort) = {
            let m = self.model.read(cx);
            (m.library().len(), m.sort)
        };
        let toolbar = self.toolbar(count, sort, cx);
        let body: AnyElement = if count == 0 {
            div()
                .id("library-empty")
                .test_support()
                .flex_1()
                .min_h_0()
                .child(empty_state(
                    IconName::Library,
                    "No instances yet",
                    "Create your first instance to see it here.",
                    window,
                    cx,
                ))
                .into_any_element()
        } else {
            let view = cx.entity();
            div()
                .id("library-grid")
                .test_support()
                .flex_1()
                .min_h_0()
                // Columns come from the width the grid is actually given (after the
                // rail and any future side panels), not from the window.
                .child(container_query(move |size, _window, cx| {
                    view.update(cx, |this, cx| this.render_grid(size.width, cx))
                }))
                .into_any_element()
        };

        v_flex()
            .id("library")
            .test_support()
            .size_full()
            .child(toolbar)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::mock;

    #[test]
    fn layout_groups_sorts_and_chunks() {
        let library = mock::library();
        let layout = Layout::compute(&library, SortOrder::Name, 3);
        let headers: Vec<&str> = layout
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Header { title, .. } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            headers,
            ["Modpacks", "Servers", "Survival", "Testing", "Ungrouped"]
        );
        let cards: usize = layout
            .rows
            .iter()
            .map(|r| match r {
                Row::Cards(c) => {
                    assert!(c.len() <= 3);
                    c.len()
                }
                _ => 0,
            })
            .sum();
        assert_eq!(cards, library.len());
    }

    #[test]
    fn layout_without_groups_has_no_headers() {
        let mut library = mock::library();
        library.iter_mut().for_each(|i| i.group = None);
        let layout = Layout::compute(&library, SortOrder::LastPlayed, 4);
        assert!(layout.rows.iter().all(|r| matches!(r, Row::Cards(_))));
        // Most recently played first; never-played last.
        let Row::Cards(first) = &layout.rows[0] else {
            unreachable!()
        };
        let top = library[first[0]].last_played;
        assert_eq!(top, library.iter().filter_map(|i| i.last_played).max());
    }

    #[test]
    fn columns_scale_with_width() {
        assert_eq!(Layout::columns_for(100.), 1);
        assert_eq!(Layout::columns_for(700.), 2);
        assert_eq!(Layout::columns_for(1200.), 3);
    }
}
