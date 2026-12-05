//! First-run onboarding: three skippable steps in a dialog (account, Java, data location).
//! Shown when `core.onboarding().status()` says it is needed; finishing or skipping records that
//! in the core, so it never comes back.

use crate::model::AppModel;
use crate::views::accounts::{AccountsModel, SignInEvent, SignInView, accounts_for, avatar};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, PathPromptOptions, Render, Subscription, Task,
    TestSupportExt as _, Window, div, px,
};
use lodestone_core::{Core, JavaInstall, JavaSource, OnboardingStatus};
use std::path::PathBuf;

/// Which step the dialog shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Account,
    Java,
    Location,
}

impl Step {
    const ALL: [Step; 3] = [Step::Account, Step::Java, Step::Location];

    fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    fn title(self) -> &'static str {
        match self {
            Step::Account => "Your account",
            Step::Java => "Java",
            Step::Location => "Where Lodestone keeps its files",
        }
    }
}

/// Emitted when the dialog should close.
pub struct Done;

enum Java {
    Looking,
    Found(Vec<JavaInstall>),
    Failed(String),
}

pub struct OnboardingView {
    app: Entity<AppModel>,
    core: Core,
    accounts: Entity<AccountsModel>,
    status: OnboardingStatus,
    step: Step,
    sign_in: Entity<SignInView>,
    java: Java,
    /// Text field with the folder to use; Browse fills it, "Use this folder" applies it.
    folder: Entity<InputState>,
    /// The folder the next start will use, once the user applied one.
    next_dir: Option<PathBuf>,
    location_error: Option<String>,
    /// Skip or Finish was clicked and the core is recording it: further clicks do nothing, so
    /// `Done` is sent once and can't close an unrelated dialog.
    finishing: bool,
    _java: Task<()>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Done> for OnboardingView {}

impl OnboardingView {
    pub fn new(
        app: Entity<AppModel>,
        core: Core,
        status: OnboardingStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let accounts = accounts_for(&app, cx);
        let sign_in = cx.new(|cx| SignInView::new(core.clone(), window, cx));
        let current = status.data_dir.display().to_string();
        let folder = cx.new(|cx| InputState::new(window, cx).default_value(current));
        let subscriptions = vec![
            cx.observe(&accounts, |_, _, cx| cx.notify()),
            cx.subscribe(&sign_in, |_, _, event: &SignInEvent, cx| {
                if let SignInEvent::SignedIn(_) = event {
                    cx.notify();
                }
            }),
        ];
        // Discovery probes every JRE on the machine; start it now so the step is ready.
        let discover = core.java().discover();
        let java = cx.spawn(async move |this, cx| {
            let result = discover.await;
            let _ = this.update(cx, |this, cx| {
                this.java = match result {
                    Ok(found) => Java::Found(found),
                    Err(error) => Java::Failed(error.to_string()),
                };
                cx.notify();
            });
        });
        Self {
            next_dir: status.next_data_dir.clone(),
            app,
            core,
            accounts,
            status,
            step: Step::Account,
            sign_in,
            java: Java::Looking,
            folder,
            location_error: None,
            finishing: false,
            _java: java,
            _tasks: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.step = step;
        cx.notify();
    }

    /// Record that onboarding is over (finished or skipped) and close the dialog.
    fn finish(&mut self, cx: &mut Context<Self>) {
        if self.finishing {
            return;
        }
        self.finishing = true;
        let done = self.core.onboarding().complete();
        let app = self.app.clone();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = done.await;
            let _ = this.update(cx, |_, cx| {
                if let Err(error) = result {
                    app.update(cx, |app, cx| {
                        app.notify_error("Couldn't save your setup", &error, cx)
                    });
                }
                cx.emit(Done);
            });
        }));
    }

    /// Browse for a folder with the system dialog and put it in the text field.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this folder".into()),
        });
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.folder.update(cx, |input, cx| {
                        input.set_value(path.display().to_string(), window, cx)
                    });
                });
            }
        }));
    }

    /// Make the folder in the text field the data location from the next start on.
    fn apply_folder(&mut self, cx: &mut Context<Self>) {
        let dir = PathBuf::from(self.folder.read(cx).value().trim());
        let task = self.core.onboarding().set_data_location(dir);
        self.location_error = None;
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(dir) => this.next_dir = Some(dir),
                    Err(error) => this.location_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn account_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let dark = cx.theme().is_dark();
        let muted = cx.theme().muted_foreground;
        let active = self.accounts.read(cx).active().cloned();
        match active {
            Some(account) => {
                h_flex()
                    .id("onboarding-account-ready")
                    .test_support()
                    .gap_3()
                    .items_center()
                    .child(avatar(
                        account.id.as_str(),
                        &account.profile.name,
                        px(40.),
                        dark,
                    ))
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .font_semibold()
                                    .child(format!("Playing as {}", account.profile.name)),
                            )
                            .child(div().text_sm().text_color(muted).child(
                                "You can add or switch accounts any time from the sidebar.",
                            )),
                    )
                    .into_any_element()
            }
            None => v_flex()
                .gap_3()
                .child(self.sign_in.clone())
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("You can skip this and sign in later, when you first press Play."),
                )
                .into_any_element(),
        }
    }

    fn java_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let list: AnyElement = match &self.java {
            Java::Looking => div()
                .id("onboarding-java-looking")
                .test_support()
                .text_sm()
                .text_color(muted)
                .child("Looking for Java on this computer…")
                .into_any_element(),
            Java::Failed(message) => div()
                .id("onboarding-java-failed")
                .test_support()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(format!("Couldn't look for Java: {message}"))
                .into_any_element(),
            Java::Found(found) if found.is_empty() => div()
                .id("onboarding-java-none")
                .test_support()
                .text_sm()
                .text_color(muted)
                .child("No Java found on this computer. That's fine.")
                .into_any_element(),
            Java::Found(found) => v_flex()
                .id("onboarding-java-found")
                .test_support()
                .gap_1()
                .children(
                    found
                        .iter()
                        .map(|install| {
                            let source = match &install.source {
                                JavaSource::System => "found on this computer",
                                JavaSource::Mojang { .. } => "installed by Lodestone",
                                JavaSource::Adoptium => "installed by Lodestone (Temurin)",
                                _ => "found",
                            };
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(
                                    div()
                                        .font_semibold()
                                        .child(format!("Java {}", install.major)),
                                )
                                .child(div().flex_1().min_w_0().truncate().text_color(muted).child(
                                    format!(
                                        "{} · {} · {}",
                                        install.version,
                                        source,
                                        install.home.display()
                                    ),
                                ))
                        })
                        .collect::<Vec<_>>(),
                )
                .into_any_element(),
        };
        v_flex()
            .gap_3()
            .child(list)
            .child(
                div()
                    .id("onboarding-java-note")
                    .test_support()
                    .text_sm()
                    .child(
                        "Lodestone downloads the Java runtime each Minecraft version needs, \
                         automatically, the first time you play it. You don't need to install Java \
                         yourself.",
                    ),
            )
            .into_any_element()
    }

    fn location_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let locked = self.status.location_locked.clone();
        let mut col = v_flex().gap_3().child(
            v_flex()
                .gap_1()
                .child(div().text_xs().text_color(muted).child("Current folder"))
                .child(
                    div()
                        .id("onboarding-data-dir")
                        .test_support()
                        .text_sm()
                        .font_semibold()
                        .child(self.status.data_dir.display().to_string()),
                ),
        );
        col = match locked {
            Some(reason) => col.child(
                div()
                    .id("onboarding-location-locked")
                    .test_support()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("This folder can't be changed here. {reason}")),
            ),
            None => col
                .child(
                    div()
                        .text_sm()
                        .child(
                            "Game files, Java runtimes and your instances go here. To keep them \
                             elsewhere (another drive, say), choose now, before anything is downloaded.",
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.folder).small()))
                        .child(
                            Button::new("onboarding-browse")
                                .small()
                                .outline()
                                .icon(Icon::new(IconName::FolderOpen))
                                .label("Browse…")
                                .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                        )
                        .child(
                            Button::new("onboarding-apply-folder")
                                .small()
                                .primary()
                                .label("Use this folder")
                                .on_click(cx.listener(|this, _, _, cx| this.apply_folder(cx))),
                        ),
                )
                .when_some(self.next_dir.clone(), |col, dir| {
                    col.child(
                        div()
                            .id("onboarding-next-dir")
                            .test_support()
                            .text_sm()
                            .child(format!(
                                "Lodestone will use {} the next time it starts. Nothing is moved.",
                                dir.display()
                            )),
                    )
                })
                .when_some(self.location_error.clone(), |col, error| {
                    col.child(
                        div()
                            .id("onboarding-location-error")
                            .test_support()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error),
                    )
                }),
        };
        col.into_any_element()
    }
}

impl Render for OnboardingView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let body = match self.step {
            Step::Account => self.account_step(cx),
            Step::Java => self.java_step(cx),
            Step::Location => self.location_step(cx),
        };
        let index = self.step.index();
        let last = index + 1 == Step::ALL.len();
        v_flex()
            .id("onboarding")
            .test_support()
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id("onboarding-step")
                            .test_support()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("Step {} of {}", index + 1, Step::ALL.len())),
                    )
                    .child(div().text_lg().font_semibold().child(self.step.title())),
            )
            .child(div().min_h(px(150.)).child(body))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("onboarding-skip")
                            .ghost()
                            .label("Skip setup")
                            .on_click(cx.listener(|this, _, _, cx| this.finish(cx))),
                    )
                    .child(div().flex_1())
                    .when(index > 0, |row| {
                        row.child(
                            Button::new("onboarding-back")
                                .outline()
                                .label("Back")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.go(Step::ALL[index - 1], cx)
                                })),
                        )
                    })
                    .child(if last {
                        Button::new("onboarding-finish")
                            .primary()
                            .label("Finish")
                            .on_click(cx.listener(|this, _, _, cx| this.finish(cx)))
                    } else {
                        Button::new("onboarding-next")
                            .primary()
                            .label("Next")
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.go(Step::ALL[index + 1], cx)
                                }),
                            )
                    }),
            )
    }
}

/// Open onboarding as a dialog that only its own buttons close. No-op without a core.
pub fn open(app: &Entity<AppModel>, status: OnboardingStatus, window: &mut Window, cx: &mut App) {
    let Some(core) = app.read(cx).core().cloned() else {
        return;
    };
    let view = cx.new(|cx| OnboardingView::new(app.clone(), core, status, window, cx));
    window
        .subscribe(&view, cx, |_, _: &Done, window, cx| window.close_dialog(cx))
        .detach();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Welcome to Lodestone")
            .w(px(560.))
            .close_button(false)
            .overlay_closable(false)
            .keyboard(false)
            .child(view.clone())
    });
}
