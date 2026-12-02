//! Headless UI tests for the app shell. See `TESTING.md` for the helpers.

mod common;

use gpui_kit::component::ActiveTheme;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, px, size};
use lodestone_ui::model::{AppModel, InstanceState, SortOrder, mock};
use lodestone_ui::routes::Route;
use lodestone_ui::views::instance::InstanceTab;

fn card(key: &str) -> String {
    format!("card-{key}")
}

fn visible_card_count(h: &common::Harness, cx: &mut TestAppContext) -> usize {
    let keys: Vec<_> = mock::library().into_iter().map(|i| i.key).collect();
    keys.iter()
        .filter(|k| h.exists(cx, card(k.as_str())))
        .count()
}

#[gpui_kit::test]
fn grid_is_virtualised(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    let total = mock::library().len();
    assert_eq!(total, 40);

    let visible = visible_card_count(&h, cx);
    assert!(visible > 0, "the first rows must render");
    assert!(
        visible < total,
        "only visible rows are in the element tree ({visible} of {total})"
    );
    // The first card (Modpacks, A–Z) is there; the last group is not.
    assert!(h.exists(cx, card("all-the-mods-10")));
    assert!(!h.exists(cx, card("datapack-testing")));
    assert!(h.exists(cx, "library-grid"));
}

#[gpui_kit::test]
fn clicking_a_card_opens_overview_and_escape_returns(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    assert_eq!(h.route(cx), Route::Library);

    h.click(cx, card("all-the-mods-10"));
    assert_eq!(
        h.route(cx),
        Route::Instance("all-the-mods-10".into(), InstanceTab::OVERVIEW)
    );
    h.render(cx);
    assert!(h.exists(cx, "instance-detail"));
    assert!(h.exists(cx, "overview"));
    // The library is not the page any more.
    assert!(!h.exists(cx, "library-grid"));

    h.press(cx, "escape");
    assert_eq!(h.route(cx), Route::Library);
    h.render(cx);
    assert!(h.exists(cx, "library-grid"));
}

#[gpui_kit::test]
fn back_button_matches_escape(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.click(cx, card("better-minecraft"));
    h.render(cx);
    h.click(cx, "back");
    assert_eq!(h.route(cx), Route::Library);
}

#[gpui_kit::test]
fn escape_does_nothing_outside_an_instance(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.press(cx, "escape");
    assert_eq!(h.route(cx), Route::Library);
}

#[gpui_kit::test]
fn play_toggles_running_without_opening_the_instance(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    let key = "better-minecraft";
    let state = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            h.model
                .read(cx)
                .instance(&key.into())
                .unwrap()
                .state
                .clone()
        })
    };
    assert_eq!(state(cx), InstanceState::Idle);

    h.click(cx, format!("play-{key}"));
    assert_eq!(state(cx), InstanceState::Running);
    assert_eq!(
        h.route(cx),
        Route::Library,
        "play must not open the detail page"
    );

    h.click(cx, format!("play-{key}"));
    assert_eq!(state(cx), InstanceState::Idle);
}

#[gpui_kit::test]
fn installing_instances_cannot_be_played(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.click(cx, "play-modpack-draft-a");
    let state = cx.update(|cx| {
        h.model
            .read(cx)
            .instance(&"modpack-draft-a".into())
            .unwrap()
            .state
            .clone()
    });
    assert!(matches!(state, InstanceState::Installing { .. }));
}

#[gpui_kit::test]
fn instance_tabs_switch_in_place(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.click(cx, card("better-minecraft"));
    h.render(cx);

    h.with_window(cx, |window, cx| {
        window.within("instance-tabs").click(2usize, cx); // Overview, Content, Logs, …
    });
    assert_eq!(
        h.route(cx),
        Route::Instance("better-minecraft".into(), InstanceTab::LOGS)
    );
    // Switching tabs does not grow the back stack: one Esc leaves the instance.
    h.press(cx, "escape");
    assert_eq!(h.route(cx), Route::Library);
}

#[gpui_kit::test]
fn sidebar_switches_routes(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.click(cx, "nav-settings");
    assert_eq!(h.route(cx), Route::Settings);
    h.render(cx);
    assert!(h.exists(cx, "settings"));

    h.click(cx, "nav-browse");
    assert_eq!(h.route(cx), Route::Browse);

    h.click(cx, "nav-library");
    assert_eq!(h.route(cx), Route::Library);
}

#[gpui_kit::test]
fn sidebar_highlights_library_inside_an_instance(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.click(cx, card("better-minecraft"));
    assert_eq!(h.route(cx).section(), "library");
}

#[gpui_kit::test]
fn keyboard_shortcuts_switch_routes(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    h.press(cx, &common::secondary("2"));
    assert_eq!(h.route(cx), Route::Browse);
    h.press(cx, &common::secondary("1"));
    assert_eq!(h.route(cx), Route::Library);
    h.press(cx, &common::secondary(","));
    assert_eq!(h.route(cx), Route::Settings);
    // Out-of-range shortcuts are ignored.
    h.press(cx, &common::secondary("9"));
    assert_eq!(h.route(cx), Route::Settings);
}

#[gpui_kit::test]
fn sorting_reorders_cards(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::mock());
    let first_y = |h: &common::Harness, cx: &mut TestAppContext, key: &str| {
        h.with_window(cx, |w, _| w.try_find(card(key)).map(|e| e.bounds().top()))
    };
    // By name, "All the Mods 10" is first in Modpacks; "Create…" is not on the first row.
    let all = first_y(&h, cx, "all-the-mods-10").unwrap();
    let create = first_y(&h, cx, "create-above-and-beyond").unwrap();
    assert!(create > all);

    h.click(cx, "sort-last-played");
    assert_eq!(cx.update(|cx| h.model.read(cx).sort), SortOrder::LastPlayed);
    h.render(cx);
    // Last played: "Create…" (1 day ago) now precedes "All the Mods 10" (6 days).
    let all = first_y(&h, cx, "all-the-mods-10").unwrap();
    let create = first_y(&h, cx, "create-above-and-beyond").unwrap();
    assert!(create <= all);
}

#[gpui_kit::test]
fn empty_library_shows_the_empty_state(cx: &mut TestAppContext) {
    let h = common::open(cx, AppModel::empty());
    assert!(!h.exists(cx, "library-grid"));
    assert!(h.exists(cx, "library-empty"));
}

#[gpui_kit::test]
fn narrow_windows_use_fewer_columns(cx: &mut TestAppContext) {
    let wide = common::open(cx, AppModel::mock());
    let wide_count = visible_card_count(&wide, cx);
    let narrow = common::open_sized(cx, AppModel::mock(), size(px(780.), px(800.)));
    let narrow_count = visible_card_count(&narrow, cx);
    assert!(narrow_count < wide_count, "{narrow_count} < {wide_count}");
}

#[gpui_kit::test]
fn theme_toggle_changes_the_active_theme(cx: &mut TestAppContext) {
    let h = common::open(
        cx,
        AppModel::mock().with_theme(lodestone_ui::model::ThemePreference::Light),
    );
    assert!(!h.is_dark(cx));

    h.click(cx, "nav-settings");
    h.render(cx);
    // Appearance is the third settings page.
    h.with_window(cx, |window, cx| {
        window.within("settings-sidebar").click("0-2", cx);
    });
    h.render(cx);
    h.click(cx, "theme-dark");
    assert!(h.is_dark(cx));
    assert_eq!(
        cx.update(|cx| cx.theme().theme_name().to_string()),
        "Lodestone Dark"
    );

    h.click(cx, "theme-light");
    assert!(!h.is_dark(cx));
}
