//! Logs tab: the game's output, live. Virtualised, coloured by level, filterable by level and
//! text, following the end until you scroll up, copyable. Lines come from the shared
//! [`LogStore`] (a 50k-row ring buffer per instance) that the model fills from core events.

use super::{InstanceTab, InstanceTabEntry};
use crate::model::{AppModel, InstanceKey, LogStore};
use crate::views::widgets::empty_state;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Icon, Selectable, Sizable, VirtualListScrollHandle, h_flex, v_flex, v_virtual_list,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, Hsla, Pixels, Render, ScrollEvent,
    ScrollStrategy, SharedString, Size, Subscription, TestSupportExt as _, Window, div, px, size,
};
use lodestone_core::Level;
use std::ops::Range;
use std::rc::Rc;

pub const TAB: InstanceTabEntry = InstanceTabEntry {
    tab: InstanceTab::LOGS,
    label: "Logs",
    icon: IconName::SquareTerminal,
    build: |key, model, window, cx| {
        let store = model.update(cx, |m, cx| m.log_store(cx));
        let (key, model) = (key.clone(), model.clone());
        cx.new(|cx| LogsView::new(key, model, store, window, cx))
            .into()
    },
};

pub const ROW_HEIGHT: f32 = 18.;

/// Level groups the filter toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelGroup {
    Debug,
    Info,
    Warn,
    Error,
}

impl LevelGroup {
    pub const ALL: [LevelGroup; 4] = [
        LevelGroup::Debug,
        LevelGroup::Info,
        LevelGroup::Warn,
        LevelGroup::Error,
    ];

    pub fn of(level: Level) -> Self {
        match level {
            Level::Trace | Level::Debug => LevelGroup::Debug,
            Level::Warn => LevelGroup::Warn,
            Level::Error | Level::Fatal => LevelGroup::Error,
            _ => LevelGroup::Info,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            LevelGroup::Debug => "log-level-debug",
            LevelGroup::Info => "log-level-info",
            LevelGroup::Warn => "log-level-warn",
            LevelGroup::Error => "log-level-error",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            LevelGroup::Debug => "Debug",
            LevelGroup::Info => "Info",
            LevelGroup::Warn => "Warn",
            LevelGroup::Error => "Error",
        }
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// What the rows are filtered by.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Filter {
    /// Bit set of [`LevelGroup::bit`]s that are shown.
    levels: u8,
    /// Lower-cased; empty = everything.
    text: String,
}

/// The filtered rows, extended incrementally as lines arrive.
#[derive(Default)]
struct Filtered {
    filter: Option<Filter>,
    epoch: u64,
    /// The next sequence number not yet examined.
    upto: u64,
    /// Matching sequence numbers, ascending.
    seqs: Vec<u64>,
    sizes: Rc<Vec<Size<Pixels>>>,
}

pub struct LogsView {
    key: InstanceKey,
    store: Entity<LogStore>,
    filter_input: Entity<InputState>,
    filter: Filter,
    filtered: Filtered,
    /// Keep the newest line in view; paused when you scroll up.
    follow: bool,
    scroll: VirtualListScrollHandle,
    /// Row count when we last scrolled to the end.
    followed_len: usize,
    /// You scrolled down while paused: resume once the end is in view.
    resume_check: bool,
    _subscriptions: Vec<Subscription>,
}

impl LogsView {
    pub fn new(
        key: InstanceKey,
        model: Entity<AppModel>,
        store: Entity<LogStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter lines…"));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.filter.text = input.read(cx).value().to_lowercase();
                    cx.notify();
                }
            }),
        ];
        Self {
            key,
            store,
            filter_input,
            filter: Filter {
                levels: LevelGroup::ALL.iter().fold(0, |acc, g| acc | g.bit()),
                text: String::new(),
            },
            filtered: Filtered::default(),
            follow: true,
            scroll: VirtualListScrollHandle::new(),
            followed_len: 0,
            resume_check: false,
            _subscriptions: subscriptions,
        }
    }

    /// Bring the filtered rows up to date with the store: incrementally when only lines were
    /// appended, from scratch when the filter changed or the buffer was reset.
    fn update_filtered(&mut self, cx: &App) {
        let store = self.store.read(cx);
        let Some(buffer) = store.buffer(&self.key) else {
            if !self.filtered.seqs.is_empty() {
                self.filtered = Filtered::default();
            }
            return;
        };
        let f = &mut self.filtered;
        if f.filter.as_ref() != Some(&self.filter) || f.epoch != buffer.epoch() {
            *f = Filtered {
                filter: Some(self.filter.clone()),
                epoch: buffer.epoch(),
                upto: buffer.first_seq(),
                seqs: Vec::new(),
                sizes: Rc::default(),
            };
        }
        let first = buffer.first_seq();
        let evicted = f.seqs.partition_point(|&s| s < first);
        let start = f.upto.max(first);
        let mut added = Vec::new();
        for seq in start..buffer.next_seq() {
            if let Some(row) = buffer.get(seq)
                && self.filter.levels & LevelGroup::of(row.level).bit() != 0
                && (self.filter.text.is_empty()
                    || row.text.to_lowercase().contains(&self.filter.text))
            {
                added.push(seq);
            }
        }
        f.upto = buffer.next_seq();
        if evicted == 0 && added.is_empty() && f.sizes.len() == f.seqs.len() {
            return;
        }
        f.seqs.drain(..evicted);
        f.seqs.extend(added);
        let row = size(px(0.), px(ROW_HEIGHT));
        let sizes = Rc::make_mut(&mut f.sizes);
        sizes.resize(f.seqs.len(), row);
    }

    fn level_color(level: Level, cx: &App) -> Hsla {
        let theme = cx.theme();
        match LevelGroup::of(level) {
            LevelGroup::Debug => theme.muted_foreground,
            LevelGroup::Info => theme.foreground,
            LevelGroup::Warn => theme.warning,
            LevelGroup::Error => theme.danger,
        }
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let store = self.store.read(cx);
        let Some(buffer) = store.buffer(&self.key) else {
            return Vec::new();
        };
        self.filtered.seqs[range]
            .iter()
            .filter_map(|&seq| buffer.get(seq))
            .map(|row| {
                div()
                    .id(SharedString::from(format!("log-row-{}", row.seq)))
                    .test_support()
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .px_4()
                    .when(row.continuation, |d| d.pl_10())
                    .text_xs()
                    .font_family("Menlo")
                    .text_color(Self::level_color(row.level, cx))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(row.text.clone())
                    .into_any_element()
            })
            .collect()
    }

    /// The visible rows as text, one per line (what Copy puts on the clipboard).
    pub fn visible_text(&mut self, cx: &App) -> String {
        self.update_filtered(cx);
        let store = self.store.read(cx);
        let Some(buffer) = store.buffer(&self.key) else {
            return String::new();
        };
        let mut out = String::new();
        for row in self.filtered.seqs.iter().filter_map(|&s| buffer.get(s)) {
            out.push_str(&row.text);
            out.push('\n');
        }
        out
    }

    fn toggle_level(&mut self, group: LevelGroup, cx: &mut Context<Self>) {
        self.filter.levels ^= group.bit();
        cx.notify();
    }

    fn set_follow(&mut self, follow: bool, cx: &mut Context<Self>) {
        self.follow = follow;
        if follow {
            // Scroll to the end on the next render even if no line arrived.
            self.followed_len = 0;
        }
        cx.notify();
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let levels = LevelGroup::ALL.map(|group| {
            Button::new(group.id())
                .small()
                .ghost()
                .label(group.label())
                .selected(self.filter.levels & group.bit() != 0)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_level(group, cx)))
        });
        let count = self.filtered.seqs.len();
        h_flex()
            .px_6()
            .py_2()
            .gap_2()
            .items_center()
            .children(levels)
            .child(
                div()
                    .w(px(240.))
                    .child(Input::new(&self.filter_input).small().cleanable(true)),
            )
            .child(
                div()
                    .id("log-count")
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{count} line{}", if count == 1 { "" } else { "s" })),
            )
            .child(div().flex_1())
            .child(
                Button::new("log-follow")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::ArrowDown))
                    .label("Follow")
                    .tooltip("Keep the newest line in view")
                    .selected(self.follow)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let follow = !this.follow;
                        this.set_follow(follow, cx);
                    })),
            )
            .child(
                Button::new("log-copy")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::Copy))
                    .tooltip("Copy the shown lines")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let text = this.visible_text(cx);
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    })),
            )
    }
}

impl Render for LogsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_filtered(cx);
        let len = self.filtered.seqs.len();
        if !self.follow && std::mem::take(&mut self.resume_check) {
            let (offset, max) = (self.scroll.offset(), self.scroll.max_offset());
            if -offset.y >= max.y - px(2.) {
                self.follow = true;
            }
        }
        if self.follow && len > 0 && len != self.followed_len {
            self.followed_len = len;
            self.scroll.scroll_to_item(len - 1, ScrollStrategy::Bottom);
        }
        let has_output = self
            .store
            .read(cx)
            .buffer(&self.key)
            .is_some_and(|b| !b.is_empty());

        let body: AnyElement = if !has_output {
            div()
                .id("logs-empty")
                .test_support()
                .flex_1()
                .child(empty_state(
                    IconName::SquareTerminal,
                    "No output yet",
                    "Press Play: the game's log streams here.",
                    window,
                    cx,
                ))
                .into_any_element()
        } else {
            let sizes = self.filtered.sizes.clone();
            div()
                .id("log-list")
                .test_support()
                .flex_1()
                .min_h_0()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                    // Scrolling up pauses following; scrolling back to the end resumes it.
                    let dy = event.delta.pixel_delta(px(ROW_HEIGHT)).y;
                    if dy > px(0.) && this.follow {
                        this.set_follow(false, cx);
                    } else if dy < px(0.) && !this.follow {
                        this.resume_check = true;
                        cx.notify();
                    }
                }))
                .child(
                    v_virtual_list(
                        cx.entity(),
                        "log-rows",
                        sizes,
                        |this, range, _window, cx| this.render_rows(range, cx),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .into_any_element()
        };

        v_flex()
            .id("logs")
            .test_support()
            .size_full()
            .child(self.toolbar(cx))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_groups_cover_every_level() {
        assert_eq!(LevelGroup::of(Level::Trace), LevelGroup::Debug);
        assert_eq!(LevelGroup::of(Level::Fatal), LevelGroup::Error);
        assert_eq!(LevelGroup::of(Level::Unknown), LevelGroup::Info);
        let bits: Vec<u8> = LevelGroup::ALL.iter().map(|g| g.bit()).collect();
        assert_eq!(bits, [1, 2, 4, 8]);
    }
}
