//! Quitting while games run. Lodestone owns its games (they don't outlive it), so quitting —
//! ⌘Q / the app menu, closing the window, or a system `terminate:` (Dock, log out) — first
//! stops them: SIGTERM, up to [`lodestone_core::KILL_GRACE`] to save and exit, then SIGKILL.
//!
//! * ⌘Q, the menu and closing the window ask first: "Stop N game(s) and quit" or Cancel.
//! * A system `terminate:` can't be refused (GPUI has no veto), so the app-quit hook stops the
//!   games and waits for them, blocking for at most the grace period plus a few seconds.

use super::AppShell;
use crate::secondary;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Context, Global, KeyBinding, Menu, MenuItem, Task, TestSupportExt as _,
    WeakEntity, Window, actions, div, px,
};

actions!(lodestone, [Quit]);

/// Shell state for quitting.
#[derive(Default)]
pub(crate) struct QuitState {
    /// Games are being stopped before quitting.
    stopping: bool,
    _task: Option<Task<()>>,
}

/// Where a Quit request goes: the main window's shell.
struct QuitTarget {
    window: AnyWindowHandle,
    shell: WeakEntity<AppShell>,
}

impl Global for QuitTarget {}

/// Bind ⌘Q (Ctrl+Q) and handle [`Quit`] app-wide. The shell handles it while its window is
/// focused; this fallback covers the rest (menu with no key window).
pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(secondary!("q"), Quit, None)]);
    // Deferred: the action may be dispatched while a window is being updated.
    cx.on_action(|_: &Quit, cx| cx.defer(request));
}

/// The app menu, so the system's Quit item goes through [`Quit`] too.
pub fn set_menus(cx: &mut App) {
    cx.set_menus([Menu::new("Lodestone").items([MenuItem::action("Quit Lodestone", Quit)])]);
}

/// Quit, asking first if games are running.
pub fn request(cx: &mut App) {
    let target = cx
        .try_global::<QuitTarget>()
        .map(|t| (t.window, t.shell.clone()));
    let handled = target.is_some_and(|(window, shell)| {
        window
            .update(cx, |_, window, cx| {
                shell.update(cx, |shell, cx| shell.request_quit(window, cx))
            })
            .is_ok_and(|r| r.is_ok())
    });
    if !handled {
        cx.quit();
    }
}

/// Hook the shell into window closing and app quitting.
pub(crate) fn register(
    window: &mut Window,
    cx: &mut Context<AppShell>,
) -> Vec<gpui_kit::Subscription> {
    let shell = cx.entity().downgrade();
    cx.set_global(QuitTarget {
        window: window.window_handle(),
        shell: shell.clone(),
    });
    window.on_window_should_close(cx, move |window, cx| {
        shell
            .update(cx, |shell, cx| shell.should_close(window, cx))
            .unwrap_or(true)
    });
    vec![cx.on_app_quit(|shell, cx| {
        // Last stop for paths that didn't ask (a system `terminate:`): give games their grace
        // period before the core is dropped (which would SIGKILL them).
        if let Some(core) = shell.model.read(cx).core().cloned()
            && shell.model.read(cx).active_games() > 0
        {
            tracing::info!("quitting: stopping running games");
            if let Err(err) = futures::executor::block_on(core.launch().stop_all_and_wait()) {
                tracing::warn!(%err, "games did not stop before quitting");
            }
        }
        async {}
    })]
}

impl AppShell {
    /// Quit now if nothing runs; otherwise ask. (Already stopping: nothing to do.)
    pub(crate) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quit.stopping {
            return;
        }
        let games = self.model.read(cx).active_games();
        if games == 0 {
            cx.quit();
            return;
        }
        let shell = cx.entity().downgrade();
        let label = if games == 1 {
            "Stop the game and quit".to_owned()
        } else {
            format!("Stop {games} games and quit")
        };
        let message = if games == 1 {
            "Minecraft is still running.".to_owned()
        } else {
            format!("{games} games are still running.")
        };
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm = shell.clone();
            dialog
                .title("Quit Lodestone?")
                .w(px(440.))
                .child(
                    v_flex()
                        .id("quit-dialog")
                        .test_support()
                        .gap_2()
                        .child(div().child(message.clone()))
                        .child(
                            div().text_sm().child(
                                "Lodestone stops them first; each gets a few seconds to save.",
                            ),
                        ),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("quit-cancel")
                                .ghost()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("quit-confirm")
                                .danger()
                                .label(label.clone())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = confirm.update(cx, |shell, cx| {
                                        shell.stop_games_and_quit(window, cx)
                                    });
                                }),
                        ),
                )
        });
    }

    /// Closing the main window quits; with games running, ask first.
    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.model.read(cx).active_games() == 0 {
            return true;
        }
        self.request_quit(window, cx);
        false
    }

    fn stop_games_and_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(core) = self.model.read(cx).core().cloned() else {
            cx.quit();
            return;
        };
        self.quit.stopping = true;
        window.push_notification(
            Notification::info("Lodestone quits once they have exited.")
                .title("Stopping your games…"),
            cx,
        );
        let task = core.launch().stop_all_and_wait();
        self.quit._task = Some(cx.spawn(async move |_, cx| {
            if let Err(err) = task.await {
                tracing::warn!(%err, "games did not stop before quitting");
            }
            cx.update(|cx| cx.quit());
        }));
    }

    /// Games are being stopped before the app quits.
    pub fn is_quitting(&self) -> bool {
        self.quit.stopping
    }
}
