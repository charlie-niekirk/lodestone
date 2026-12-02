//! The shell over a real [`lodestone_core::Core`]: a temp data dir seeded with instances and a
//! cached version manifest, offline, no network.

mod common;

use gpui_kit::TestAppContext;
use lodestone_core::testing::TestCore;
use lodestone_core::types::{ErrorKind, InstanceId};
use lodestone_core::{CoreEvent, Level, LogLine, OffsetDateTime, Stream};
use lodestone_ui::model::{AppModel, InstanceState, Notice};
use lodestone_ui::routes::Route;
use lodestone_ui::views::instance::InstanceTab;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn open(cx: &mut TestAppContext, tc: &TestCore) -> common::Harness {
    open_model(cx, AppModel::with_core(tc.core.clone()))
}

fn open_at(cx: &mut TestAppContext, tc: &TestCore, route: Route) -> common::Harness {
    open_model(cx, AppModel::with_core(tc.core.clone()).with_route(route))
}

fn open_model(cx: &mut TestAppContext, model: AppModel) -> common::Harness {
    // Core tasks complete on Tokio threads and wake the UI from there: tell the deterministic
    // test scheduler that this test does real (threaded) I/O.
    cx.executor().allow_parking();
    common::open(cx, model)
}

/// Core work runs on its own Tokio threads: let the UI settle, re-render and re-check until
/// `done` holds (or fail after a few seconds).
fn wait_until(
    cx: &mut TestAppContext,
    h: &common::Harness,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext, &common::Harness) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // The event pump waits a frame between batches; move the test clock past it.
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

fn notices(cx: &mut TestAppContext, h: &common::Harness) -> Rc<RefCell<Vec<Notice>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|cx| {
        cx.subscribe(&h.model, move |_, notice: &Notice, _| {
            sink.borrow_mut().push(notice.clone());
        })
        .detach();
    });
    seen
}

fn event(level: Level, message: &str) -> LogLine {
    LogLine::Event {
        time: OffsetDateTime::UNIX_EPOCH,
        level,
        thread: "Render thread".into(),
        logger: "net.minecraft.client.Minecraft".into(),
        message: message.into(),
        throwable: None,
    }
}

#[gpui_kit::test]
fn the_library_lists_the_cores_instances(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    tc.seed("Alpha", "1.21.1", None);
    tc.seed("Beta", "1.16.5", Some("Old"));
    let h = open(cx, &tc);

    wait_for(cx, &h, "card-alpha");
    assert!(h.exists(cx, "card-beta"));
    assert!(!h.exists(cx, "library-empty"));
}

#[gpui_kit::test]
fn the_library_refreshes_when_instances_change(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let h = open(cx, &tc);
    wait_for(cx, &h, "library-empty");

    // Created behind the UI's back (another window, the CLI): InstancesChanged refreshes.
    tc.seed("Gamma", "1.20.1", None);
    wait_for(cx, &h, "card-gamma");

    futures::executor::block_on(tc.core.instances().delete(&InstanceId::new("gamma")))
        .expect("delete");
    wait_until(cx, &h, "the card to go", |cx, h| {
        !h.exists(cx, "card-gamma")
    });
}

#[gpui_kit::test]
fn the_new_instance_dialog_creates_an_instance(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let h = open(cx, &tc);
    wait_for(cx, &h, "library-empty");

    h.click(cx, "new-instance");
    wait_for(cx, &h, "new-instance-dialog");
    // The version list loads from the core (the cached manifest); the latest release is chosen.
    wait_for(cx, &h, "version-list");
    assert!(h.exists(cx, "version-26.3"));
    h.click(cx, "version-1.21.1");
    h.click(cx, "create-instance");

    // With no name typed, the version id names it.
    wait_for(cx, &h, "card-1-21-1");
    wait_until(cx, &h, "the dialog to close", |cx, h| {
        !h.exists(cx, "new-instance-dialog")
    });
    let instances = futures::executor::block_on(tc.core.instances().list()).expect("list");
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].config.game_version.as_str(), "1.21.1");
}

#[gpui_kit::test]
fn the_logs_tab_streams_core_log_events(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let instance = tc.seed("Alpha", "1.21.1", None);
    let h = open_at(
        cx,
        &tc,
        Route::Instance(instance.id.clone(), InstanceTab::LOGS),
    );
    wait_for(cx, &h, "logs-empty");

    tc.emit(CoreEvent::GameStarted {
        instance: instance.id.clone(),
    });
    tc.log(&instance.id, event(Level::Info, "Setting user: Player"));
    tc.log(&instance.id, event(Level::Warn, "Missing sound for event"));
    tc.log(
        &instance.id,
        LogLine::Raw {
            stream: Stream::Stdout,
            text: "plain stdout line".into(),
        },
    );
    wait_for(cx, &h, "log-row-2");
    assert!(h.exists(cx, "log-row-0"));
    assert!(!h.exists(cx, "logs-empty"));

    // Other instances' lines don't show here.
    tc.log(&InstanceId::new("other"), event(Level::Error, "elsewhere"));
    tc.log(&instance.id, event(Level::Error, "boom"));
    wait_for(cx, &h, "log-row-3");
    assert!(!h.exists(cx, "log-row-4"));

    // Hiding info rows filters them out of the list.
    h.click(cx, "log-level-info");
    h.render(cx);
    assert!(!h.exists(cx, "log-row-0"), "info row hidden");
    assert!(h.exists(cx, "log-row-1"), "warn row still shown");
}

#[gpui_kit::test]
fn the_downloads_popover_opens_empty(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let h = open(cx, &tc);
    h.click(cx, lodestone_ui::title_bar::DOWNLOADS_ID);
    wait_for(cx, &h, "downloads-panel");
}

#[gpui_kit::test]
fn a_failed_play_notifies_with_the_error_kind_and_returns_to_idle(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let instance = tc.seed("Alpha", "1.21.1", None);
    let h = open(cx, &tc);
    let seen = notices(cx, &h);
    wait_for(cx, &h, "card-alpha");

    // Remove the instance on disk without telling the UI: the launch job fails to load it.
    std::fs::remove_dir_all(&instance.dir).expect("remove instance dir");
    h.click(cx, "play-alpha");

    wait_until(cx, &h, "an error notice", |_, _| {
        seen.borrow().iter().any(|n| {
            matches!(
                n,
                Notice::Error {
                    kind: ErrorKind::NotFound,
                    ..
                }
            )
        })
    });
    wait_until(cx, &h, "the card to return to idle", |cx, h| {
        cx.update(|cx| {
            h.model
                .read(cx)
                .instance(&instance.id)
                .is_none_or(|item| item.state == InstanceState::Idle)
        })
    });
    // The failed job is listed in the downloads popover.
    let failed = cx.update(|cx| {
        h.model
            .read(cx)
            .jobs()
            .any(|job| matches!(job.state, lodestone_core::JobState::Failed { .. }))
    });
    assert!(failed);
}

fn state_of(cx: &mut TestAppContext, h: &common::Harness, key: &InstanceId) -> InstanceState {
    cx.update(|cx| {
        h.model
            .read(cx)
            .instance(key)
            .map_or(InstanceState::Idle, |item| item.state.clone())
    })
}

fn log_len(cx: &mut TestAppContext, h: &common::Harness, key: &InstanceId) -> usize {
    cx.update(|cx| {
        let store = h.model.update(cx, |m, cx| m.log_store(cx));
        store.read(cx).buffer(key).map_or(0, |b| b.len())
    })
}

#[cfg(unix)]
#[gpui_kit::test]
fn quitting_with_a_running_game_asks_then_stops_it(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let id = tc.seed("Alpha", "1.21.1", None).id;
    let h = open(cx, &tc);
    wait_for(cx, &h, "card-alpha");
    tc.fake_game(&id, "echo started\nexec sleep 60\n");
    wait_until(cx, &h, "the game to run", |cx, h| {
        state_of(cx, h, &id) == InstanceState::Running
    });

    // Cancel keeps everything running.
    h.press(cx, &common::secondary("q"));
    wait_for(cx, &h, "quit-dialog");
    h.click(cx, "quit-cancel");
    wait_until(cx, &h, "the dialog to close", |cx, h| {
        !h.exists(cx, "quit-dialog")
    });
    assert_eq!(tc.core.launch().running().len(), 1);
    assert!(!cx.update(|cx| h.shell.read(cx).is_quitting()));

    // Confirm stops the game (SIGTERM ends `sleep` at once), then quits.
    h.press(cx, &common::secondary("q"));
    wait_for(cx, &h, "quit-dialog");
    h.click(cx, "quit-confirm");
    assert!(cx.update(|cx| h.shell.read(cx).is_quitting()));
    wait_until(cx, &h, "the game to stop", |_, _| {
        tc.core.launch().running().is_empty()
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn force_stop_kills_a_game_that_ignores_stop(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let id = tc.seed("Alpha", "1.21.1", None).id;
    let h = open(cx, &tc);
    wait_for(cx, &h, "card-alpha");
    tc.fake_game(&id, lodestone_core::testing::STUBBORN_GAME);
    wait_until(cx, &h, "the game to run", |cx, h| {
        state_of(cx, h, &id) == InstanceState::Running
    });

    h.click(cx, "play-alpha");
    assert_eq!(state_of(cx, &h, &id), InstanceState::Stopping);
    // Still clickable while stopping: "Force stop".
    let asked = Instant::now();
    h.click(cx, "play-alpha");
    wait_until(cx, &h, "the game to be killed", |cx, h| {
        state_of(cx, h, &id) == InstanceState::Idle
    });
    assert!(
        asked.elapsed() < lodestone_core::KILL_GRACE,
        "force stop waited for the grace period: {:?}",
        asked.elapsed()
    );
}

#[gpui_kit::test]
fn missed_events_resync_from_a_snapshot_without_replaying_stale_ones(cx: &mut TestAppContext) {
    let tc = TestCore::start();
    let a = tc.seed("Alpha", "1.21.1", None).id;
    let b = tc.seed("Beta", "1.21.1", None).id;
    let h = open(cx, &tc);
    wait_for(cx, &h, "card-alpha");

    // More events than the bus holds arrive before the UI looks: it lags. Among the events
    // still queued after the gap is B's GameStarted, which must not wipe B's resynced log.
    let flood = lodestone_core::EVENT_CAPACITY + 500;
    for n in 0..flood {
        tc.log(
            &a,
            LogLine::Raw {
                stream: Stream::Stdout,
                text: format!("a{n}"),
            },
        );
    }
    tc.emit(CoreEvent::GameStarted {
        instance: b.clone(),
    });
    for n in 0..10 {
        tc.log(
            &b,
            LogLine::Raw {
                stream: Stream::Stdout,
                text: format!("b{n}"),
            },
        );
    }
    wait_until(cx, &h, "the resync", |cx, h| log_len(cx, h, &a) == flood);
    assert_eq!(
        log_len(cx, &h, &b),
        10,
        "B's lines were wiped or duplicated"
    );

    // Later events flow normally (and once).
    tc.log(
        &b,
        LogLine::Raw {
            stream: Stream::Stdout,
            text: "after".into(),
        },
    );
    wait_until(cx, &h, "the next line", |cx, h| log_len(cx, h, &b) == 11);
    assert_eq!(log_len(cx, &h, &a), flood);
}
