//! Accounts UI and first-run onboarding over a real core whose Microsoft/Xbox/Minecraft
//! services are a fake (wiremock) backend. No real account, network or launcher data is touched.

mod common;

use gpui_kit::TestAppContext;
use lodestone_core::testing::{
    FAKE_CLIENT_ID, FAKE_PLAYER_NAME, FAKE_USER_CODE, FakeAuth, TestCore, XERR_CHILD_ACCOUNT,
};
use lodestone_core::types::AccountId;
use lodestone_ui::model::AppModel;
use lodestone_ui::routes::Route;
use lodestone_ui::views::accounts::accounts_for;
use std::time::{Duration, Instant};

fn open_model(cx: &mut TestAppContext, model: AppModel) -> common::Harness {
    // Core tasks complete on Tokio threads and wake the UI from there.
    cx.executor().allow_parking();
    common::open(cx, model)
}

fn open(cx: &mut TestAppContext, tc: &TestCore) -> common::Harness {
    open_model(cx, AppModel::with_core(tc.core.clone()))
}

/// Core work runs on its own Tokio threads: let the UI settle, re-render and re-check until
/// `done` holds (or fail after a while).
fn wait_until(
    cx: &mut TestAppContext,
    h: &common::Harness,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext, &common::Harness) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        h.render(cx);
        if done(cx, h) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for(cx: &mut TestAppContext, h: &common::Harness, id: &str) {
    wait_until(cx, h, id, |cx, h| h.exists(cx, id.to_owned()));
}

fn wait_gone(cx: &mut TestAppContext, h: &common::Harness, id: &str) {
    wait_until(cx, h, &format!("{id} to go"), |cx, h| {
        !h.exists(cx, id.to_owned())
    });
}

/// Names of the saved accounts as the UI sees them, in order.
fn names(cx: &mut TestAppContext, h: &common::Harness) -> Vec<String> {
    cx.update(|cx| {
        let accounts = accounts_for(&h.model, cx);
        accounts
            .read(cx)
            .accounts()
            .iter()
            .map(|a| a.profile.name.clone())
            .collect()
    })
}

fn active_name(cx: &mut TestAppContext, h: &common::Harness) -> Option<String> {
    cx.update(|cx| {
        let accounts = accounts_for(&h.model, cx);
        accounts.read(cx).active().map(|a| a.profile.name.clone())
    })
}

/// The core's own view of the active account (what Play would use).
fn core_active(tc: &TestCore) -> Option<String> {
    futures::executor::block_on(tc.core.accounts().active())
        .expect("active")
        .map(|a| a.profile.name)
}

fn open_add_account(cx: &mut TestAppContext, h: &common::Harness) {
    h.click(cx, "nav-accounts");
    wait_for(cx, h, "accounts-panel");
    h.click(cx, "add-account");
    wait_for(cx, h, "sign-in");
}

fn dev_account(tc: &TestCore, name: &str) -> AccountId {
    futures::executor::block_on(tc.core.accounts().add_dev_offline(name.to_owned()))
        .expect("dev account")
        .id
}

#[gpui_kit::test]
fn the_device_code_dialog_shows_the_code_and_signs_in(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    auth.mount_sign_in();
    let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), false);
    let h = open(cx, &tc);
    open_add_account(cx, &h);

    // Both ways in are offered; no development profile shortcut hides the real ones.
    assert!(h.exists(cx, "sign-in-browser"));
    assert!(!h.exists(cx, "sign-in-unavailable"));
    h.click(cx, "sign-in-code");

    wait_for(cx, &h, &format!("device-code-{FAKE_USER_CODE}"));
    assert!(h.exists(cx, "copy-code"));
    assert!(h.exists(cx, "open-verification"));
    assert!(h.exists(cx, "code-countdown"));
    assert!(h.exists(cx, "sign-in-cancel"));

    // The poll completes against the fake backend: the dialog closes and the account is in.
    wait_gone(cx, &h, "sign-in");
    wait_until(cx, &h, "the account to show", |cx, h| {
        active_name(cx, h).as_deref() == Some(FAKE_PLAYER_NAME)
    });
    assert_eq!(names(cx, &h), [FAKE_PLAYER_NAME]);
    assert_eq!(core_active(&tc).as_deref(), Some(FAKE_PLAYER_NAME));
}

#[gpui_kit::test]
fn cancelling_the_code_dialog_stops_the_sign_in(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    auth.mount_device_code(); // no token endpoint: the user never finishes
    let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), false);
    let h = open(cx, &tc);
    open_add_account(cx, &h);
    h.click(cx, "sign-in-code");
    wait_for(cx, &h, &format!("device-code-{FAKE_USER_CODE}"));

    h.click(cx, "sign-in-cancel");
    wait_gone(cx, &h, "sign-in");
    assert!(names(cx, &h).is_empty());
    assert_eq!(core_active(&tc), None);
}

#[gpui_kit::test]
fn a_child_account_gets_a_clear_error_and_can_try_again(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    auth.mount_device_code();
    auth.mount_token();
    auth.mount_xsts_error(XERR_CHILD_ACCOUNT);
    let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), false);
    let h = open(cx, &tc);
    open_add_account(cx, &h);
    h.click(cx, "sign-in-code");

    wait_for(cx, &h, "sign-in-error");
    assert!(h.exists(cx, "sign-in-retry"));
    assert!(names(cx, &h).is_empty(), "nothing is saved on failure");

    h.click(cx, "sign-in-retry");
    wait_for(cx, &h, "sign-in-code");
    assert!(!h.exists(cx, "sign-in-error"));
}

#[gpui_kit::test]
fn without_a_client_id_it_explains_and_offers_a_dev_profile(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, false);
    let h = open(cx, &tc);
    open_add_account(cx, &h);

    assert!(h.exists(cx, "sign-in-unavailable"));
    assert!(!h.exists(cx, "sign-in-browser"));
    assert!(!h.exists(cx, "sign-in-code"));

    if tc.core.accounts().dev_profiles_available() {
        assert!(h.exists(cx, "add-dev-profile"));
        h.click(cx, "add-dev-profile");
        wait_gone(cx, &h, "sign-in");
        wait_until(cx, &h, "the dev profile", |cx, h| {
            active_name(cx, h).as_deref() == Some("Player")
        });
        assert_eq!(core_active(&tc).as_deref(), Some("Player"));
    } else {
        assert!(
            !h.exists(cx, "add-dev-profile"),
            "release builds have no dev profiles"
        );
    }
}

#[gpui_kit::test]
fn switching_accounts_updates_the_app_and_what_play_uses(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, false);
    if !tc.core.accounts().dev_profiles_available() {
        return;
    }
    let alex = dev_account(&tc, "Alex");
    let steve = dev_account(&tc, "Steve");
    let h = open(cx, &tc);
    wait_until(cx, &h, "both accounts", |cx, h| names(cx, h).len() == 2);
    assert_eq!(active_name(cx, &h).as_deref(), Some("Alex"));

    h.click(cx, "nav-accounts");
    wait_for(cx, &h, &format!("account-row-{steve}"));
    assert!(h.exists(cx, format!("account-active-{alex}")));
    assert!(!h.exists(cx, format!("account-active-{steve}")));

    h.click(cx, format!("account-row-{steve}"));
    wait_for(cx, &h, &format!("account-active-{steve}"));
    assert!(!h.exists(cx, format!("account-active-{alex}")));
    assert_eq!(active_name(cx, &h).as_deref(), Some("Steve"));
    wait_until(cx, &h, "the core to switch", |_, _| {
        core_active(&tc).as_deref() == Some("Steve")
    });
}

#[gpui_kit::test]
fn the_sidebar_follows_changes_made_elsewhere(cx: &mut TestAppContext) {
    // E.g. the CLI or another window signs in: the core announces it and the UI catches up.
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, false);
    if !tc.core.accounts().dev_profiles_available() {
        return;
    }
    let h = open(cx, &tc);
    wait_until(cx, &h, "the accounts to load", |cx, h| {
        cx.update(|cx| accounts_for(&h.model, cx).read(cx).is_loaded())
    });
    assert_eq!(active_name(cx, &h), None);
    dev_account(&tc, "Alex");
    wait_until(cx, &h, "Alex to appear", |cx, h| {
        active_name(cx, h).as_deref() == Some("Alex")
    });
}

#[gpui_kit::test]
fn removing_an_account_takes_a_second_click(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, false);
    if !tc.core.accounts().dev_profiles_available() {
        return;
    }
    let alex = dev_account(&tc, "Alex");
    let steve = dev_account(&tc, "Steve");
    let h = open(cx, &tc);
    h.click(cx, "nav-accounts");
    wait_for(cx, &h, &format!("account-row-{steve}"));

    h.click(cx, format!("remove-account-{steve}"));
    h.render(cx);
    assert_eq!(names(cx, &h).len(), 2, "the first click only asks");
    h.click(cx, format!("remove-account-{steve}"));
    wait_gone(cx, &h, &format!("account-row-{steve}"));
    assert_eq!(names(cx, &h), ["Alex"]);
    assert!(h.exists(cx, format!("account-row-{alex}")));
}

#[gpui_kit::test]
fn manage_opens_settings_with_the_accounts_page(cx: &mut TestAppContext) {
    let auth = FakeAuth::start().with_file_secrets();
    let tc = TestCore::with_auth(&auth, None, false);
    let h = open(cx, &tc);
    h.click(cx, "nav-accounts");
    wait_for(cx, &h, "manage-accounts");
    h.click(cx, "manage-accounts");
    assert_eq!(h.route(cx), Route::Settings);

    h.render(cx);
    h.with_window(cx, |window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window
            .within("settings-sidebar")
            .click(common::settings_page_id("accounts"), cx);
    });
    wait_for(cx, &h, "settings-accounts");
    // The fake store is the plain-file fallback: warn about it.
    wait_for(cx, &h, "secret-fallback-warning");
    assert!(h.exists(cx, "settings-add-account"));
}

#[gpui_kit::test]
fn secure_secret_storage_shows_no_warning(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, false);
    let h = open_model(
        cx,
        AppModel::with_core(tc.core.clone()).with_route(Route::Settings),
    );
    h.with_window(cx, |window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window
            .within("settings-sidebar")
            .click(common::settings_page_id("accounts"), cx);
    });
    wait_for(cx, &h, "settings-accounts");
    // Give the (negative) answer time to arrive before checking nothing shows.
    wait_until(cx, &h, "the secret store check", |cx, h| {
        cx.update(|cx| accounts_for(&h.model, cx).read(cx).secret_fallback()) == Some(false)
    });
    assert!(!h.exists(cx, "secret-fallback-warning"));
}

#[gpui_kit::test]
fn play_without_an_account_asks_to_sign_in(cx: &mut TestAppContext) {
    use lodestone_core::types::ErrorKind;
    use lodestone_ui::model::Notice;
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), false);
    let h = open(cx, &tc);
    wait_for(cx, &h, "nav-accounts");
    wait_until(cx, &h, "the accounts to load", |cx, h| {
        cx.update(|cx| accounts_for(&h.model, cx).read(cx).is_loaded())
    });
    // What the shell receives when a launch fails for want of an account (release builds).
    cx.update(|cx| {
        h.model.update(cx, |_, cx| {
            cx.emit(Notice::Error {
                title: "Couldn't launch Alpha".into(),
                kind: ErrorKind::Auth,
                message: "no account selected: sign in with a Microsoft account to play".into(),
            })
        })
    });
    wait_for(cx, &h, "sign-in");
}

#[gpui_kit::test]
fn onboarding_shows_on_the_first_run_only(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, true);
    let h = open(cx, &tc);
    wait_for(cx, &h, "onboarding");
    assert!(h.exists(cx, "onboarding-step"));
    assert!(h.exists(cx, "onboarding-skip"));

    // Walk the three steps.
    h.click(cx, "onboarding-next");
    h.render(cx);
    wait_for(cx, &h, "onboarding-java-note");
    wait_until(cx, &h, "Java discovery", |cx, h| {
        !h.exists(cx, "onboarding-java-looking".to_owned())
    });
    h.click(cx, "onboarding-next");
    wait_for(cx, &h, "onboarding-data-dir");
    assert!(h.exists(cx, "onboarding-finish"));
    h.click(cx, "onboarding-back");
    h.render(cx);
    assert!(h.exists(cx, "onboarding-java-note"));
    h.click(cx, "onboarding-next");
    wait_for(cx, &h, "onboarding-finish");

    h.click(cx, "onboarding-finish");
    wait_gone(cx, &h, "onboarding");
    let status = futures::executor::block_on(tc.core.onboarding().status()).expect("status");
    assert!(!status.needed);

    // A new window over the same core (a restart) doesn't show it again.
    let again = open(cx, &tc);
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    again.render(cx);
    assert!(!again.exists(cx, "onboarding"));
}

#[gpui_kit::test]
fn skipping_onboarding_is_remembered(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, true);
    let h = open(cx, &tc);
    wait_for(cx, &h, "onboarding-skip");
    h.click(cx, "onboarding-skip");
    wait_gone(cx, &h, "onboarding");
    assert!(
        !futures::executor::block_on(tc.core.onboarding().status())
            .expect("status")
            .needed
    );
}

#[gpui_kit::test]
fn onboarding_signs_in_on_its_first_step(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    auth.mount_sign_in();
    let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), true);
    let h = open(cx, &tc);
    wait_for(cx, &h, "sign-in-code");
    h.click(cx, "sign-in-code");
    wait_for(cx, &h, "onboarding-account-ready");
    assert_eq!(core_active(&tc).as_deref(), Some(FAKE_PLAYER_NAME));
}

#[gpui_kit::test]
fn onboarding_lets_you_choose_the_data_folder_before_anything_downloads(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, true);
    // Pretend this core runs on the platform default location, with its pointer in a temp dir.
    let pointer_root = tc.dir.path().join("pointer-root");
    tc.core.onboarding().use_pointer_root(pointer_root.clone());
    let h = open(cx, &tc);
    wait_for(cx, &h, "onboarding-next");
    h.click(cx, "onboarding-next");
    wait_for(cx, &h, "onboarding-java-note");
    h.click(cx, "onboarding-next");
    wait_for(cx, &h, "onboarding-apply-folder");
    assert!(!h.exists(cx, "onboarding-location-locked"));

    // The text field starts with the current folder; applying it is accepted and remembered.
    h.click(cx, "onboarding-apply-folder");
    wait_for(cx, &h, "onboarding-next-dir");
    assert!(!h.exists(cx, "onboarding-location-error"));
    assert!(
        pointer_root.join("location").is_file(),
        "the choice is saved for the next start"
    );
}

#[gpui_kit::test]
fn an_explicit_data_dir_cannot_be_changed_in_onboarding(cx: &mut TestAppContext) {
    let auth = FakeAuth::start();
    let tc = TestCore::with_auth(&auth, None, true);
    let h = open(cx, &tc);
    wait_for(cx, &h, "onboarding-next");
    h.click(cx, "onboarding-next");
    wait_for(cx, &h, "onboarding-java-note");
    h.click(cx, "onboarding-next");
    wait_for(cx, &h, "onboarding-location-locked");
    assert!(!h.exists(cx, "onboarding-apply-folder"));
}

#[gpui_kit::test]
fn mock_data_has_a_harmless_accounts_button(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.click(cx, "nav-accounts");
    wait_for(cx, &h, "accounts-panel");
    assert!(h.exists(cx, "accounts-empty"));
    assert!(!h.exists(cx, "onboarding"));
    // Without a core there is nothing to sign in to: the dialog does not open.
    h.click(cx, "add-account");
    h.render(cx);
    assert!(!h.exists(cx, "sign-in"));
}
