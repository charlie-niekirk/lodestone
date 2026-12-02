//! Root view: title bar + icon rail + the routed content.

pub mod quit;

use crate::model::{AppModel, Notice, ThemePreference};
use crate::routes::{self, Route};
use crate::sidebar::IconRail;
use crate::theme;
use crate::title_bar::title_bar;
use crate::views::downloads::DownloadsPanel;
use crate::views::instance::InstanceView;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyView, App, Context, Entity, FocusHandle, Focusable, KeyBinding, Render, Subscription,
    Window, actions, div,
};
use std::collections::HashMap;

actions!(
    lodestone,
    [
        GoBack,
        OpenSettings,
        SwitchRoute1,
        SwitchRoute2,
        SwitchRoute3,
        SwitchRoute4,
        SwitchRoute5,
        SwitchRoute6,
        SwitchRoute7,
        SwitchRoute8,
        SwitchRoute9,
    ]
);

/// Key context of the shell; bindings below only fire inside it.
pub const KEY_CONTEXT: &str = "LodestoneShell";

/// `⌘<key>` on macOS, `Ctrl+<key>` elsewhere.
#[macro_export]
macro_rules! secondary {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

/// Register the shell's keyboard shortcuts: ⌘1..⌘9 sidebar routes, ⌘, settings, Esc back.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", GoBack, ctx),
        KeyBinding::new(secondary!(","), OpenSettings, ctx),
        KeyBinding::new(secondary!("1"), SwitchRoute1, ctx),
        KeyBinding::new(secondary!("2"), SwitchRoute2, ctx),
        KeyBinding::new(secondary!("3"), SwitchRoute3, ctx),
        KeyBinding::new(secondary!("4"), SwitchRoute4, ctx),
        KeyBinding::new(secondary!("5"), SwitchRoute5, ctx),
        KeyBinding::new(secondary!("6"), SwitchRoute6, ctx),
        KeyBinding::new(secondary!("7"), SwitchRoute7, ctx),
        KeyBinding::new(secondary!("8"), SwitchRoute8, ctx),
        KeyBinding::new(secondary!("9"), SwitchRoute9, ctx),
    ]);
}

/// A short name for an error kind, shown after the message.
fn error_kind_label(kind: lodestone_core::types::ErrorKind) -> &'static str {
    use lodestone_core::types::ErrorKind;
    match kind {
        ErrorKind::Io => "disk",
        ErrorKind::Network => "network",
        ErrorKind::HashMismatch => "corrupt download",
        ErrorKind::Parse => "bad data",
        ErrorKind::NotFound => "not found",
        ErrorKind::Auth => "account",
        ErrorKind::Cancelled => "cancelled",
        ErrorKind::Unsupported => "unsupported",
        ErrorKind::Conflict => "busy",
        ErrorKind::Process => "game process",
        _ => "error",
    }
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct AppShell {
    model: Entity<AppModel>,
    downloads: Entity<DownloadsPanel>,
    /// Sidebar views, built lazily and kept alive so scroll positions survive navigation.
    views: HashMap<&'static str, AnyView>,
    instance: Option<Entity<InstanceView>>,
    focus: FocusHandle,
    applied_theme: Option<ThemePreference>,
    quit: quit::QuitState,
    _subscriptions: Vec<Subscription>,
}

impl AppShell {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut subscriptions = vec![
            cx.observe_in(&model, window, |this, _, window, cx| {
                this.sync_theme(window, cx);
                cx.notify();
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                // Follow the OS only while the user asked for System.
                if this.model.read(cx).settings.theme == ThemePreference::System {
                    this.applied_theme = None;
                    this.sync_theme(window, cx);
                    cx.notify();
                }
            }),
            // When the focused element leaves the tree (an input on a page we navigated
            // away from, say), nothing is focused and key chords would bypass the shell's
            // key context. Take focus back so shortcuts keep working.
            cx.on_focus_lost(window, |this, window, cx| {
                window.focus(&this.focus, cx);
            }),
            // Errors and other notices from the core become notifications.
            cx.subscribe_in(&model, window, |_, _, notice: &Notice, window, cx| {
                let note = match notice {
                    Notice::Error {
                        title,
                        kind,
                        message,
                    } => Notification::error(format!("{message} ({})", error_kind_label(*kind)))
                        .title(title.clone()),
                    Notice::Info { title, message } => {
                        Notification::info(message.clone()).title(title.clone())
                    }
                };
                window.push_notification(note, cx);
            }),
        ];
        subscriptions.extend(quit::register(window, cx));
        // Start mirroring the core (no-op on mock data).
        model.update(cx, |model, cx| model.connect(cx));
        let downloads = {
            let model = model.clone();
            cx.new(|cx| DownloadsPanel::new(model, cx))
        };
        let mut shell = Self {
            downloads,
            model,
            views: HashMap::new(),
            instance: None,
            focus,
            applied_theme: None,
            quit: quit::QuitState::default(),
            _subscriptions: subscriptions,
        };
        shell.sync_theme(window, cx);
        shell
    }

    pub fn model(&self) -> &Entity<AppModel> {
        &self.model
    }

    fn sync_theme(&mut self, window: &Window, cx: &mut Context<Self>) {
        let wanted = self.model.read(cx).settings.theme;
        if self.applied_theme != Some(wanted) {
            self.applied_theme = Some(wanted);
            // `window.appearance()`, not the app-level value, which is wrong on Linux.
            theme::apply(wanted, window.appearance(), cx);
        }
    }

    fn switch_to(&mut self, n: usize, cx: &mut Context<Self>) {
        if let Some(entry) = routes::rail_order().nth(n - 1) {
            let route = (entry.route)();
            self.model.update(cx, |m, cx| m.go(route, cx));
        }
    }

    fn content(&mut self, route: &Route, window: &mut Window, cx: &mut Context<Self>) -> AnyView {
        if let Route::Instance(key, _) = route {
            let stale = self
                .instance
                .as_ref()
                .is_none_or(|v| v.read(cx).key() != key);
            if stale {
                let (key, model) = (key.clone(), self.model.clone());
                self.instance = Some(cx.new(|cx| InstanceView::new(key, model, cx)));
            }
            if let Some(view) = &self.instance {
                return view.clone().into();
            }
        }
        let section = route.section();
        if let Some(view) = self.views.get(section) {
            return view.clone();
        }
        let view = match routes::entry(section) {
            Some(entry) => (entry.build)(&self.model, window, cx),
            None => cx.new(|_| Blank).into(),
        };
        self.views.insert(section, view.clone());
        view
    }
}

impl Focusable for AppShell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let route = self.model.read(cx).route().clone();
        let content = self.content(&route, window, cx);
        let theme = cx.theme();
        let (background, foreground, font) = (
            theme.background,
            theme.foreground,
            theme.font_family.clone(),
        );

        v_flex()
            .id("lodestone")
            .size_full()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .font_family(font)
            .bg(background)
            .text_color(foreground)
            .on_action(cx.listener(|this, _: &GoBack, _, cx| {
                if !this.model.update(cx, |m, cx| m.back(cx)) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &quit::Quit, window, cx| {
                this.request_quit(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.model.update(cx, |m, cx| m.go(Route::Settings, cx));
            }))
            .on_action(cx.listener(|this, _: &SwitchRoute1, _, cx| this.switch_to(1, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute2, _, cx| this.switch_to(2, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute3, _, cx| this.switch_to(3, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute4, _, cx| this.switch_to(4, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute5, _, cx| this.switch_to(5, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute6, _, cx| this.switch_to(6, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute7, _, cx| this.switch_to(7, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute8, _, cx| this.switch_to(8, cx)))
            .on_action(cx.listener(|this, _: &SwitchRoute9, _, cx| this.switch_to(9, cx)))
            .child(title_bar(&self.model, &self.downloads, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(IconRail::new(route.section(), self.model.clone()))
                    .child(
                        div()
                            .id("content")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(content),
                    ),
            )
    }
}
