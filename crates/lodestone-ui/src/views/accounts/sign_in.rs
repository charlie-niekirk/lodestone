//! The sign-in flow: a dialog (and the onboarding step) with two ways in, "Sign in with browser"
//! (loopback) and "Use a code" (device code: a big user code, Copy, Open the verification page, a
//! live countdown and Cancel). Where Microsoft sign-in isn't configured it says so, and debug
//! builds offer "Add dev profile". Closing the view drops its tasks, which cancels the sign-in.

use super::model::describe;
use crate::model::AppModel;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable, StyledExt, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, Render, SharedString,
    Subscription, Task, TestSupportExt as _, Window, div, px,
};
use lodestone_core::types::ErrorKind;
use lodestone_core::{Account, Core, OffsetDateTime};
use std::time::Duration;

/// What the sign-in view tells whoever hosts it.
#[derive(Debug, Clone)]
pub enum SignInEvent {
    /// An account was added (and is the active one).
    SignedIn(Account),
    /// The user backed out; nothing was saved.
    Cancelled,
}

#[derive(Clone)]
struct CodeInfo {
    user_code: String,
    verification_uri: String,
    expires_at: OffsetDateTime,
}

enum Stage {
    Choose,
    /// Asking Microsoft for a code or the browser URL.
    Starting,
    Code(CodeInfo),
    Browser {
        url: String,
    },
    /// Saving a development profile.
    AddingProfile,
    Failed(String),
}

pub struct SignInView {
    core: Core,
    stage: Stage,
    /// Name of the development profile to add.
    dev_name: Entity<InputState>,
    /// The running sign-in. Dropping it cancels the sign-in.
    _flow: Option<Task<()>>,
    _tick: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<SignInEvent> for SignInView {}

/// "14:32" for 872 seconds.
pub fn countdown(seconds: i64) -> String {
    let s = seconds.max(0);
    format!("{}:{:02}", s / 60, s % 60)
}

impl SignInView {
    pub fn new(core: Core, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dev_name = cx.new(|cx| InputState::new(window, cx).default_value("Player"));
        let subscription =
            cx.subscribe_in(&dev_name, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_dev_profile(cx);
                }
            });
        Self {
            core,
            stage: Stage::Choose,
            dev_name,
            _flow: None,
            _tick: None,
            _subscription: subscription,
        }
    }

    /// Back to the choice (dropping any sign-in in progress).
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self._flow = None;
        self._tick = None;
        self.stage = Stage::Choose;
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.reset(cx);
        cx.emit(SignInEvent::Cancelled);
    }

    fn fail(&mut self, error: &lodestone_core::types::Error, cx: &mut Context<Self>) {
        self._tick = None;
        if error.kind() == ErrorKind::Cancelled {
            self.stage = Stage::Choose;
        } else {
            self.stage = Stage::Failed(describe(error));
        }
        cx.notify();
    }

    fn signed_in(&mut self, account: Account, cx: &mut Context<Self>) {
        self._tick = None;
        self.stage = Stage::Choose;
        cx.emit(SignInEvent::SignedIn(account));
        cx.notify();
    }

    /// Device-code sign-in: ask for a code, show it, poll until the user finishes.
    fn start_code(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Starting;
        let accounts = self.core.accounts();
        let begin = accounts.begin_device_code();
        self._flow = Some(cx.spawn(async move |this, cx| {
            let prompt = match begin.await {
                Ok(prompt) => prompt,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| this.fail(&error, cx));
                    return;
                }
            };
            let info = CodeInfo {
                user_code: prompt.user_code.clone(),
                verification_uri: prompt.verification_uri.clone(),
                expires_at: prompt.expires_at,
            };
            // The countdown re-renders once a second; the poll runs inside `finish`.
            let finish = accounts.finish_device_code(prompt);
            let shown = this.update(cx, |this, cx| {
                this.stage = Stage::Code(info);
                this._tick = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }));
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
            let result = finish.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(account) => this.signed_in(account, cx),
                Err(error) => this.fail(&error, cx),
            });
        }));
        cx.notify();
    }

    /// Browser sign-in: open Microsoft's page, wait for the redirect to the local listener.
    fn start_browser(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Starting;
        let accounts = self.core.accounts();
        let begin = accounts.begin_browser();
        self._flow = Some(cx.spawn(async move |this, cx| {
            let sign_in = match begin.await {
                Ok(sign_in) => sign_in,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| this.fail(&error, cx));
                    return;
                }
            };
            let url = sign_in.url.clone();
            let finish = accounts.finish_browser(sign_in);
            let shown = this.update(cx, |this, cx| {
                cx.open_url(&url);
                this.stage = Stage::Browser { url };
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
            let result = finish.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(account) => this.signed_in(account, cx),
                Err(error) => this.fail(&error, cx),
            });
        }));
        cx.notify();
    }

    /// Add the offline development profile named in the input and make it the active account.
    #[cfg(debug_assertions)]
    fn add_dev_profile(&mut self, cx: &mut Context<Self>) {
        if matches!(self.stage, Stage::AddingProfile) {
            return;
        }
        let name = self.dev_name.read(cx).value().trim().to_owned();
        self.stage = Stage::AddingProfile;
        let accounts = self.core.accounts();
        let add = accounts.add_dev_offline(name);
        self._flow = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let account = add.await?;
                accounts.set_active(&account.id).await?;
                Ok::<_, lodestone_core::types::Error>(account)
            }
            .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(account) => this.signed_in(account, cx),
                Err(error) => this.fail(&error, cx),
            });
        }));
        cx.notify();
    }

    #[cfg(not(debug_assertions))]
    fn add_dev_profile(&mut self, _cx: &mut Context<Self>) {}

    fn heading(text: &'static str) -> impl IntoElement {
        div().text_sm().font_semibold().child(text)
    }

    fn muted(&self, cx: &App, text: impl Into<SharedString>) -> impl IntoElement {
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text.into())
    }

    fn choose(&self, cx: &mut Context<Self>) -> AnyElement {
        let configured = self.core.accounts().sign_in_configured();
        let dev = self.core.accounts().dev_profiles_available();
        let theme = cx.theme();
        let border = theme.border;
        v_flex()
            .gap_3()
            .child(if configured {
                v_flex()
                    .gap_2()
                    .child(Self::heading("Sign in with your Microsoft account"))
                    .child(self.muted(
                        cx,
                        "Lodestone opens Microsoft's own page; your password never passes through it.",
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("sign-in-browser")
                                    .primary()
                                    .icon(Icon::new(IconName::Globe))
                                    .label("Sign in with browser")
                                    .on_click(cx.listener(|this, _, _, cx| this.start_browser(cx))),
                            )
                            .child(
                                Button::new("sign-in-code")
                                    .outline()
                                    .icon(Icon::new(IconName::SquareTerminal))
                                    .label("Use a code")
                                    .tooltip("Sign in on another device, or if the browser doesn't work")
                                    .on_click(cx.listener(|this, _, _, cx| this.start_code(cx))),
                            ),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .id("sign-in-unavailable")
                    .test_support()
                    .gap_1()
                    .child(Self::heading("Microsoft sign-in isn't available in this build"))
                    .child(self.muted(
                        cx,
                        "This build of Lodestone has no Microsoft app registration, so it can't sign in to a \
                         Minecraft account yet. Install an official release to play online.",
                    ))
                    .into_any_element()
            })
            .when(dev, |col| {
                col.child(div().h(px(1.)).w_full().bg(border)).child(
                    v_flex()
                        .gap_2()
                        .child(Self::heading("Development"))
                        .child(self.muted(
                            cx,
                            "Debug builds can play offline with a made-up profile. It never signs in anywhere.",
                        ))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.dev_name).small()),
                                )
                                .child(
                                    Button::new("add-dev-profile")
                                        .outline()
                                        .small()
                                        .label("Add dev profile")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.add_dev_profile(cx)
                                        })),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    fn code(&self, info: &CodeInfo, cx: &mut Context<Self>) -> AnyElement {
        let remaining = (info.expires_at - OffsetDateTime::now_utc()).whole_seconds();
        let (theme_muted, border, surface) = {
            let t = cx.theme();
            (t.muted_foreground, t.border, t.muted)
        };
        let host = info
            .verification_uri
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .to_owned();
        let (code, uri) = (info.user_code.clone(), info.verification_uri.clone());
        v_flex()
            .id("sign-in-device-code")
            .test_support()
            .gap_3()
            .child(self.muted(
                cx,
                format!("Open {host} on any device and enter this code:"),
            ))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "device-code-{}",
                        info.user_code
                    )))
                    .test_support()
                    .w_full()
                    .py_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .text_center()
                    .text_size(px(34.))
                    .font_semibold()
                    .child(info.user_code.clone()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("copy-code")
                            .outline()
                            .icon(Icon::new(IconName::Copy))
                            .label("Copy code")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            }),
                    )
                    .child(
                        Button::new("open-verification")
                            .primary()
                            .icon(Icon::new(IconName::ExternalLink))
                            .label(format!("Open {host}"))
                            .on_click(move |_, _, cx| cx.open_url(&uri)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("code-countdown")
                            .test_support()
                            .flex_1()
                            .text_sm()
                            .text_color(theme_muted)
                            .child(if remaining > 0 {
                                format!(
                                    "Waiting for you to finish · expires in {}",
                                    countdown(remaining)
                                )
                            } else {
                                "The code has expired".to_owned()
                            }),
                    )
                    .child(
                        Button::new("sign-in-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
            )
            .into_any_element()
    }

    fn browser(&self, url: &str, cx: &mut Context<Self>) -> AnyElement {
        let (again, copy) = (url.to_owned(), url.to_owned());
        v_flex()
            .id("sign-in-browser-waiting")
            .test_support()
            .gap_3()
            .child(Self::heading("Finish signing in in your browser"))
            .child(self.muted(
                cx,
                "Lodestone is waiting for Microsoft to send you back. You can close the browser tab afterwards.",
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("reopen-browser")
                            .outline()
                            .small()
                            .label("Open the page again")
                            .on_click(move |_, _, cx| cx.open_url(&again)),
                    )
                    .child(
                        Button::new("copy-sign-in-link")
                            .ghost()
                            .small()
                            .label("Copy link")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("sign-in-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
            )
            .into_any_element()
    }

    fn failed(&self, message: &str, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_3()
            .child(
                div()
                    .id("sign-in-error")
                    .test_support()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(message.to_owned()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("sign-in-retry")
                            .outline()
                            .label("Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.reset(cx))),
                    )
                    .child(
                        Button::new("sign-in-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
            )
            .into_any_element()
    }

    fn working(&self, what: &'static str, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id("sign-in-working")
            .test_support()
            .gap_3()
            .items_center()
            .child(div().flex_1().child(self.muted(cx, what)))
            .child(
                Button::new("sign-in-cancel")
                    .ghost()
                    .label("Cancel")
                    .disabled(false)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
            .into_any_element()
    }
}

impl Render for SignInView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.stage {
            Stage::Choose => self.choose(cx),
            Stage::Starting => self.working("Contacting Microsoft…", cx),
            Stage::AddingProfile => self.working("Adding the profile…", cx),
            Stage::Code(info) => {
                let info = info.clone();
                self.code(&info, cx)
            }
            Stage::Browser { url } => {
                let url = url.clone();
                self.browser(&url, cx)
            }
            Stage::Failed(message) => {
                let message = message.clone();
                self.failed(&message, cx)
            }
        };
        v_flex().id("sign-in").test_support().w_full().child(body)
    }
}

/// Open the sign-in dialog. It closes itself when an account was added or the user cancels.
/// No-op without a core (mock data).
pub fn open(app: &Entity<AppModel>, window: &mut Window, cx: &mut App) {
    let Some(core) = app.read(cx).core().cloned() else {
        return;
    };
    let view = cx.new(|cx| SignInView::new(core, window, cx));
    let app = app.clone();
    window
        .subscribe(&view, cx, move |_, event: &SignInEvent, window, cx| {
            if let SignInEvent::SignedIn(account) = event {
                let name = account.profile.name.clone();
                app.update(cx, |_, cx| {
                    cx.emit(crate::model::Notice::Info {
                        title: "Signed in".into(),
                        message: format!("Playing as {name}."),
                    })
                });
            }
            window.close_dialog(cx);
        })
        .detach();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Add an account")
            .w(px(480.))
            .child(view.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_reads_as_minutes_and_seconds() {
        assert_eq!(countdown(872), "14:32");
        assert_eq!(countdown(61), "1:01");
        assert_eq!(countdown(0), "0:00");
        assert_eq!(countdown(-5), "0:00");
    }
}
