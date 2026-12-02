#![allow(clippy::unwrap_used)]
//! Integration tests against a temp data dir (the same path `LODESTONE_DATA_DIR` selects).

use lodestone_instance::{
    ICON_FILE, INSTANCE_FILE, InstanceConfig, InstanceManager, InstanceSettings, MINECRAFT_DIR,
    NewInstance, Resolution, SETTINGS_FILE, effective_settings,
};
use lodestone_store::DataDirs;
use lodestone_types::{ErrorKind, InstanceId, Loader, McVersion};
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;
use std::path::Path;
use time::macros::datetime;

const GOLDEN: &str = include_str!("fixtures/instance.toml");

fn setup() -> (tempfile::TempDir, InstanceManager) {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = DataDirs::resolve_with(Some(tmp.path().as_os_str().to_owned())).unwrap();
    assert_eq!(dirs.root, tmp.path());
    (tmp, InstanceManager::new(dirs))
}

fn new(name: &str) -> NewInstance {
    NewInstance {
        name: name.into(),
        group: None,
        game_version: McVersion::new("1.21.1"),
        loader: Loader::Fabric,
        loader_version: Some("0.16.9".into()),
        icon: None,
    }
}

fn id(s: &str) -> InstanceId {
    InstanceId::new(s)
}

fn write_png(path: &Path, w: u32, h: u32) {
    image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]))
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

fn golden_config() -> InstanceConfig {
    InstanceConfig {
        format: 1,
        name: "Skyblock Night".into(),
        group: Some("Modded".into()),
        icon: Some("icon.png".into()),
        game_version: McVersion::new("1.21.1"),
        loader: Loader::NeoForge,
        loader_version: Some("21.1.77".into()),
        created: datetime!(2026-03-14 09:26:53 UTC),
        last_played: Some(datetime!(2026-12-01 21:05:00 UTC)),
        settings: InstanceSettings {
            memory_max_mb: Some(6144),
            jvm_args: Some(vec!["-XX:+UseZGC".into(), "-Dfoo=bar baz".into()]),
            resolution: Some(Resolution {
                width: 1920,
                height: 1080,
                fullscreen: false,
            }),
            env: Some(BTreeMap::from([("MESA_GLTHREAD".into(), "true".into())])),
            wrapper_command: Some("mangohud --dlsym".into()),
            ..InstanceSettings::default()
        },
        extra: toml::Table::new(),
    }
}

#[test]
fn instance_toml_golden_roundtrip() {
    // Serialising the model gives exactly the committed file ...
    let text = toml::to_string_pretty(&golden_config()).unwrap();
    assert_eq!(text, GOLDEN);
    // ... and reading the file gives the model back.
    let parsed: InstanceConfig = toml::from_str(GOLDEN).unwrap();
    assert_eq!(parsed, golden_config());
    // Human friendly: unset overrides are omitted, never written as null/empty.
    assert!(!GOLDEN.contains("null"));
    assert!(!GOLDEN.contains("memory_min_mb"));
    assert!(!GOLDEN.contains("java_path"));
}

#[test]
fn minimal_file_gets_defaults() {
    let text = r#"
name = "Tiny"
game_version = "1.20.1"
loader = "vanilla"
created = "2026-01-01T00:00:00Z"
"#;
    let c: InstanceConfig = toml::from_str(text).unwrap();
    assert_eq!(c.format, 1);
    assert_eq!(c.settings, InstanceSettings::default());
    let out = toml::to_string_pretty(&c).unwrap();
    assert!(!out.contains("[settings]"), "{out}");
}

#[tokio::test]
async fn create_get_list_roundtrip_on_disk() {
    let (tmp, mgr) = setup();
    let mut n = new("My Pack");
    n.group = Some("  Modded ".into());
    let inst = mgr.create(n).await.unwrap();
    assert_eq!(inst.id.as_str(), "my-pack");
    assert_eq!(inst.dir, tmp.path().join("instances/my-pack"));
    assert_eq!(inst.minecraft_dir(), inst.dir.join(MINECRAFT_DIR));
    assert!(inst.minecraft_dir().is_dir());
    assert!(inst.dir.join(INSTANCE_FILE).is_file());
    assert_eq!(inst.icon_path(), None);
    assert_eq!(inst.config.group.as_deref(), Some("Modded"));
    assert_eq!(inst.config.loader, Loader::Fabric);

    assert_eq!(mgr.get(&inst.id).await.unwrap(), inst);
    assert_eq!(mgr.list().await.unwrap(), vec![inst]);
    // No temp files left behind by atomic writes.
    let names: Vec<_> = std::fs::read_dir(tmp.path().join("instances/my-pack"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
}

#[tokio::test]
async fn slugs_are_unique_case_insensitive_and_ascii() {
    let (tmp, mgr) = setup();
    let a = mgr.create(new("My Pack")).await.unwrap();
    let b = mgr.create(new("My Pack")).await.unwrap();
    let c = mgr.create(new("MY PACK")).await.unwrap();
    assert_eq!(
        [a.id.as_str(), b.id.as_str(), c.id.as_str()],
        ["my-pack", "my-pack-2", "my-pack-3"]
    );

    // A directory someone made by hand with different casing still counts as taken.
    std::fs::create_dir(tmp.path().join("instances/Cool-Pack")).unwrap();
    let d = mgr.create(new("cool pack")).await.unwrap();
    assert_eq!(d.id.as_str(), "cool-pack-2");

    let e = mgr.create(new("Café Münster ✨")).await.unwrap();
    assert_eq!(e.id.as_str(), "cafe-munster-sparkles");
    assert_eq!(
        e.config.name, "Café Münster ✨",
        "display name is untouched"
    );

    let f = mgr.create(new("我的世界")).await.unwrap();
    assert!(!f.id.as_str().is_empty());
    assert!(
        f.id.as_str()
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    );

    let g = mgr.create(new("???")).await.unwrap();
    assert_eq!(g.id.as_str(), "instance");
    assert!(mgr.create(new("   ")).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_with_the_same_name_get_distinct_ids() {
    let (_tmp, mgr) = setup();
    let tasks: Vec<_> = (0..12)
        .map(|_| {
            let mgr = mgr.clone();
            tokio::spawn(async move { mgr.create(new("Same")).await.unwrap().id })
        })
        .collect();
    let mut ids = Vec::new();
    for t in tasks {
        ids.push(t.await.unwrap().to_string());
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 12);
    assert_eq!(mgr.list().await.unwrap().len(), 12);
}

#[tokio::test]
async fn rename_keeps_id_and_directory() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Old Name")).await.unwrap();
    let renamed = mgr.rename(&inst.id, "  Brand New  ").await.unwrap();
    assert_eq!(renamed.id, inst.id);
    assert_eq!(renamed.dir, inst.dir);
    assert_eq!(renamed.config.name, "Brand New");
    assert_eq!(mgr.get(&inst.id).await.unwrap().config.name, "Brand New");
    assert!(mgr.rename(&inst.id, "").await.is_err());
    assert_eq!(mgr.get(&inst.id).await.unwrap().config.name, "Brand New");
}

#[tokio::test]
async fn duplicate_copies_the_game_dir_and_starts_fresh() {
    let (_tmp, mgr) = setup();
    let src = mgr.create(new("Original")).await.unwrap();
    mgr.touch_last_played(&src.id).await.unwrap();
    mgr.update(&src.id, |c| c.settings.memory_max_mb = Some(2048))
        .await
        .unwrap();
    let mc = src.minecraft_dir();
    std::fs::create_dir_all(mc.join("saves/World/region")).unwrap();
    std::fs::write(mc.join("saves/World/level.dat"), b"level").unwrap();
    std::fs::write(mc.join("saves/World/region/r.0.0.mca"), vec![7u8; 4096]).unwrap();
    std::fs::write(mc.join("options.txt"), b"fov:90").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("options.txt", mc.join("link.txt")).unwrap();

    let copy = mgr.duplicate(&src.id, "Original Copy").await.unwrap();
    assert_eq!(copy.id.as_str(), "original-copy");
    assert_ne!(copy.dir, src.dir);
    let cmc = copy.minecraft_dir();
    assert_eq!(
        std::fs::read(cmc.join("saves/World/level.dat")).unwrap(),
        b"level"
    );
    assert_eq!(
        std::fs::read(cmc.join("saves/World/region/r.0.0.mca")).unwrap(),
        vec![7u8; 4096]
    );
    assert_eq!(std::fs::read(cmc.join("options.txt")).unwrap(), b"fov:90");
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_link(cmc.join("link.txt")).unwrap(),
        Path::new("options.txt")
    );

    assert_eq!(copy.config.name, "Original Copy");
    assert_eq!(copy.config.last_played, None);
    assert_eq!(copy.config.settings.memory_max_mb, Some(2048));
    // The copy is independent of the source.
    std::fs::write(cmc.join("options.txt"), b"changed").unwrap();
    assert_eq!(std::fs::read(mc.join("options.txt")).unwrap(), b"fov:90");
    assert!(mgr.get(&src.id).await.unwrap().config.last_played.is_some());
    assert_eq!(mgr.list().await.unwrap().len(), 2);
    assert_eq!(
        mgr.duplicate(&id("missing"), "x").await.unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn delete_moves_to_trash() {
    let (tmp, mgr) = setup();
    let inst = mgr.create(new("Doomed")).await.unwrap();
    std::fs::write(inst.minecraft_dir().join("keep.txt"), b"precious").unwrap();
    mgr.delete(&inst.id).await.unwrap();

    assert!(!inst.dir.exists());
    assert_eq!(
        mgr.get(&inst.id).await.unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert!(mgr.list().await.unwrap().is_empty());
    let trashed: Vec<_> = std::fs::read_dir(tmp.path().join("trash"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(trashed.len(), 1);
    let name = trashed[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("doomed-2"), "{name}");
    assert_eq!(
        std::fs::read(trashed[0].join(".minecraft/keep.txt")).unwrap(),
        b"precious"
    );

    // Same id again after deletion: no clash with the trashed copy.
    let again = mgr.create(new("Doomed")).await.unwrap();
    assert_eq!(again.id.as_str(), "doomed");
    mgr.delete(&again.id).await.unwrap();
    assert_eq!(
        std::fs::read_dir(tmp.path().join("trash")).unwrap().count(),
        2
    );
    assert_eq!(
        mgr.delete(&again.id).await.unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn ids_cannot_escape_the_instances_dir() {
    let (tmp, mgr) = setup();
    std::fs::create_dir(tmp.path().join("victim")).unwrap();
    for bad in ["../victim", "..", "a/b", ""] {
        assert!(mgr.get(&id(bad)).await.is_err(), "{bad}");
        assert!(mgr.delete(&id(bad)).await.is_err(), "{bad}");
    }
    assert!(tmp.path().join("victim").is_dir());
}

#[tokio::test]
async fn unknown_keys_survive_rewrites() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Future")).await.unwrap();
    let path = inst.dir.join(INSTANCE_FILE);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text = format!(
        "future_top = \"keep me\"\n{text}\n[settings]\nmemory_max_mb = 3000\nfuture_override = 7\n"
    );
    std::fs::write(&path, text).unwrap();

    mgr.rename(&inst.id, "Future 2").await.unwrap();
    mgr.touch_last_played(&inst.id).await.unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("future_top = \"keep me\""), "{after}");
    assert!(after.contains("future_override = 7"), "{after}");
    let got = mgr.get(&inst.id).await.unwrap();
    assert_eq!(got.config.name, "Future 2");
    assert_eq!(got.config.settings.memory_max_mb, Some(3000));
}

#[tokio::test]
async fn newer_format_is_refused_not_rewritten() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Newer")).await.unwrap();
    let path = inst.dir.join(INSTANCE_FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("format = 1", "format = 2");
    std::fs::write(&path, &text).unwrap();
    assert_eq!(
        mgr.get(&inst.id).await.unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    assert!(mgr.rename(&inst.id, "x").await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[tokio::test]
async fn list_skips_broken_dirs_and_sorts_by_name() {
    let (tmp, mgr) = setup();
    mgr.create(new("beta")).await.unwrap();
    mgr.create(new("Alpha")).await.unwrap();
    let root = tmp.path().join("instances");
    std::fs::create_dir(root.join("garbage")).unwrap();
    std::fs::write(
        root.join("garbage").join(INSTANCE_FILE),
        "this is = = not toml",
    )
    .unwrap();
    std::fs::create_dir(root.join("empty")).unwrap();
    std::fs::create_dir(root.join(".hidden")).unwrap();
    std::fs::write(root.join("stray-file"), b"x").unwrap();
    let names: Vec<_> = mgr
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.config.name)
        .collect();
    assert_eq!(names, ["Alpha", "beta"]);
    assert_eq!(
        mgr.get(&id("garbage")).await.unwrap_err().kind(),
        ErrorKind::Parse
    );
}

#[tokio::test]
async fn list_on_fresh_data_dir_is_empty() {
    let (_tmp, mgr) = setup();
    assert!(mgr.list().await.unwrap().is_empty());
    assert!(mgr.groups().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_updates_do_not_lose_writes() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Busy")).await.unwrap();
    let n = 40;
    let tasks: Vec<_> = (0..n)
        .map(|i| {
            let mgr = mgr.clone();
            let id = inst.id.clone();
            tokio::spawn(async move {
                mgr.update(&id, move |c| {
                    c.settings
                        .env
                        .get_or_insert_with(BTreeMap::new)
                        .insert(format!("K{i}"), i.to_string());
                })
                .await
                .unwrap();
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    let env = mgr
        .get(&inst.id)
        .await
        .unwrap()
        .config
        .settings
        .env
        .unwrap();
    assert_eq!(env.len(), n, "lost updates: {env:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn updates_race_with_touch_and_rename() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Mixed")).await.unwrap();
    let (a, b, c) = (mgr.clone(), mgr.clone(), mgr.clone());
    let (ia, ib, ic) = (inst.id.clone(), inst.id.clone(), inst.id.clone());
    let t1 = tokio::spawn(async move { a.touch_last_played(&ia).await.unwrap() });
    let t2 = tokio::spawn(async move { b.rename(&ib, "Renamed").await.unwrap() });
    let t3 =
        tokio::spawn(async move { c.update(&ic, |c| c.group = Some("G".into())).await.unwrap() });
    t1.await.unwrap();
    t2.await.unwrap();
    t3.await.unwrap();
    let got = mgr.get(&inst.id).await.unwrap().config;
    assert_eq!(got.name, "Renamed");
    assert_eq!(got.group.as_deref(), Some("G"));
    assert!(got.last_played.is_some());
}

#[tokio::test]
async fn groups_are_distinct_and_sorted() {
    let (_tmp, mgr) = setup();
    for (name, group) in [
        ("a", Some("Zeta")),
        ("b", Some("alpha")),
        ("c", Some("Zeta")),
        ("d", None),
        ("e", Some("  ")),
    ] {
        let mut n = new(name);
        n.group = group.map(str::to_owned);
        mgr.create(n).await.unwrap();
    }
    assert_eq!(mgr.groups().await.unwrap(), ["alpha", "Zeta"]);
}

#[tokio::test]
async fn icons_are_resized_and_recorded() {
    let (tmp, mgr) = setup();
    let big = tmp.path().join("big.png");
    write_png(&big, 1024, 512);
    let mut n = new("Iconic");
    n.icon = Some(big.clone());
    let inst = mgr.create(n).await.unwrap();
    assert_eq!(inst.config.icon.as_deref(), Some(ICON_FILE));
    let icon = inst.icon_path().unwrap();
    assert_eq!(icon, inst.dir.join("icon.png"));
    let img = image::open(&icon).unwrap();
    assert_eq!(
        (img.width(), img.height()),
        (256, 128),
        "aspect kept, ≤ 256 px"
    );

    // Small images are not enlarged; replacing works and is persisted.
    let small = tmp.path().join("small.png");
    write_png(&small, 32, 32);
    mgr.set_icon(&inst.id, &small).await.unwrap();
    let img = image::open(&icon).unwrap();
    assert_eq!((img.width(), img.height()), (32, 32));
    assert_eq!(
        mgr.get(&inst.id).await.unwrap().config.icon.as_deref(),
        Some(ICON_FILE)
    );
}

#[tokio::test]
async fn bad_icon_fails_cleanly() {
    let (tmp, mgr) = setup();
    let junk = tmp.path().join("junk.png");
    std::fs::write(&junk, b"definitely not a png").unwrap();
    let mut n = new("Broken Icon");
    n.icon = Some(junk.clone());
    assert!(mgr.create(n).await.is_err());
    assert!(mgr.list().await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(tmp.path().join("instances"))
            .map(|d| d.count())
            .unwrap_or(0),
        0
    );

    let inst = mgr.create(new("Fine")).await.unwrap();
    assert!(mgr.set_icon(&inst.id, &junk).await.is_err());
    assert!(
        mgr.set_icon(&inst.id, &tmp.path().join("missing.png"))
            .await
            .is_err()
    );
    assert_eq!(mgr.get(&inst.id).await.unwrap().config.icon, None);
    assert!(!inst.dir.join(ICON_FILE).exists());
}

#[tokio::test]
async fn builtin_and_hostile_icon_values() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Built In")).await.unwrap();
    let got = mgr
        .update(&inst.id, |c| c.icon = Some("builtin:grass".into()))
        .await
        .unwrap();
    assert_eq!(got.icon_path(), None);
    let got = mgr
        .update(&inst.id, |c| c.icon = Some("../../etc/passwd".into()))
        .await
        .unwrap();
    assert_eq!(got.icon_path(), None);
}

#[tokio::test]
async fn global_settings_roundtrip_and_precedence() {
    let (tmp, mgr) = setup();
    let mut g = mgr.load_global().await.unwrap();
    assert_eq!((g.memory_min_mb, g.memory_max_mb), (512, 4096));
    assert_eq!((g.resolution.width, g.resolution.height), (854, 480));
    assert!(
        !tmp.path().join(SETTINGS_FILE).exists(),
        "loading must not write"
    );

    g.memory_max_mb = 8192;
    g.wrapper_command = Some("gamemoderun".into());
    g.env.insert("A".into(), "1".into());
    mgr.save_global(&g).await.unwrap();
    assert_eq!(mgr.load_global().await.unwrap(), g);

    let inst = mgr.create(new("Merged")).await.unwrap();
    let inst = mgr
        .update(&inst.id, |c| {
            c.settings.memory_max_mb = Some(2048);
            c.settings.wrapper_command = Some(String::new());
        })
        .await
        .unwrap();
    let eff = effective_settings(&mgr.load_global().await.unwrap(), &inst.config.settings);
    assert_eq!(eff.memory_max_mb, 2048, "instance beats global");
    assert_eq!(eff.memory_min_mb, 512, "global beats built-in default");
    assert_eq!(eff.wrapper_command, None, "empty instance value opts out");
    assert_eq!(eff.env["A"], "1");
}

#[tokio::test]
async fn corrupt_global_settings_are_an_error_and_left_alone() {
    let (tmp, mgr) = setup();
    let path = tmp.path().join(SETTINGS_FILE);
    std::fs::write(&path, "memory_max_mb = \"lots\"").unwrap();
    assert_eq!(
        mgr.load_global().await.unwrap_err().kind(),
        ErrorKind::Parse
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "memory_max_mb = \"lots\""
    );
}

#[tokio::test]
async fn touch_last_played_sets_a_recent_time() {
    let (_tmp, mgr) = setup();
    let inst = mgr.create(new("Played")).await.unwrap();
    assert_eq!(inst.config.last_played, None);
    mgr.touch_last_played(&inst.id).await.unwrap();
    let t = mgr.get(&inst.id).await.unwrap().config.last_played.unwrap();
    let age = time::OffsetDateTime::now_utc() - t;
    assert!(age.whole_seconds().abs() < 60, "{age}");
    assert_eq!(
        mgr.touch_last_played(&id("nope")).await.unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

// ---- review follow-ups ----

fn instance_dirs(tmp: &Path) -> Vec<String> {
    let mut v: Vec<_> = std::fs::read_dir(tmp.join("instances"))
        .map(|rd| {
            rd.map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Wait until no instance directory is half-built. A dropped operation finishes or cleans up
/// on the blocking pool after its future is gone, and may not have claimed its directory yet,
/// so "settled" means: no half-built directory for a whole quiet period.
async fn wait_until_settled(tmp: &Path) {
    let mut quiet = 0;
    for _ in 0..2000 {
        let unsettled = instance_dirs(tmp)
            .iter()
            .any(|d| !tmp.join("instances").join(d).join(INSTANCE_FILE).exists());
        quiet = if unsettled { 0 } else { quiet + 1 };
        if quiet >= 30 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("instance dirs never settled: {:?}", instance_dirs(tmp));
}

#[tokio::test]
async fn hand_edited_datetimes_native_or_quoted_are_accepted() {
    let (tmp, mgr) = setup();
    let root = tmp.path().join("instances");
    std::fs::create_dir_all(&root).unwrap();
    let body = |created: &str, played: &str| {
        format!(
            "name = \"X\"\ngame_version = \"1.21.1\"\nloader = \"vanilla\"\ncreated = {created}\n{played}\nfuture_stamp = 2030-01-01T00:00:00Z\n"
        )
    };
    for (dir, text) in [
        (
            "native",
            body(
                "2026-12-02T14:44:58Z",
                "last_played = 2026-12-03T01:02:03+02:00",
            ),
        ),
        (
            "quoted",
            body(
                "\"2026-12-02T14:44:58Z\"",
                "last_played = \"2026-12-03T01:02:03Z\"",
            ),
        ),
        ("fractional", body("2026-12-02T14:44:58.250Z", "")),
    ] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(INSTANCE_FILE), text).unwrap();
    }
    let all = mgr.list().await.unwrap();
    assert_eq!(all.len(), 3, "{all:?}");
    let native = mgr.get(&id("native")).await.unwrap();
    assert_eq!(native.config.created, datetime!(2026-12-02 14:44:58 UTC));
    assert_eq!(
        native.config.last_played,
        Some(datetime!(2026-12-03 01:02:03 +2))
    );
    let quoted = mgr.get(&id("quoted")).await.unwrap();
    assert_eq!(quoted.config.created, native.config.created);

    // A rewrite keeps native datetimes (also in unknown keys) and does not quote them.
    mgr.rename(&id("quoted"), "Y").await.unwrap();
    let text = std::fs::read_to_string(root.join("quoted").join(INSTANCE_FILE)).unwrap();
    assert!(text.contains("created = 2026-12-02T14:44:58Z"), "{text}");
    assert!(
        text.contains("future_stamp = 2030-01-01T00:00:00Z"),
        "{text}"
    );

    // A date-time without an offset is a clear error for that one instance only.
    std::fs::create_dir(root.join("local")).unwrap();
    std::fs::write(
        root.join("local").join(INSTANCE_FILE),
        body("2026-12-02T14:44:58", ""),
    )
    .unwrap();
    assert_eq!(
        mgr.get(&id("local")).await.unwrap_err().kind(),
        ErrorKind::Parse
    );
    assert_eq!(mgr.list().await.unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_then_recreate_keeps_updates_serialised() {
    let (_tmp, mgr) = setup();
    for round in 0..10 {
        let first = mgr.create(new("Phoenix")).await.unwrap();
        // Updaters queue on the instance while it is being deleted.
        let early: Vec<_> = (0..4)
            .map(|i| {
                let (mgr, id) = (mgr.clone(), first.id.clone());
                tokio::spawn(async move {
                    let _ = mgr
                        .update(&id, move |c| {
                            c.settings
                                .env
                                .get_or_insert_with(BTreeMap::new)
                                .insert(format!("E{i}"), "x".into());
                        })
                        .await;
                })
            })
            .collect();
        let deleter = {
            let (mgr, id) = (mgr.clone(), first.id.clone());
            tokio::spawn(async move { mgr.delete(&id).await })
        };
        let _ = deleter.await.unwrap();
        for t in early {
            t.await.unwrap();
        }
        // Same slug again, then two more concurrent updates: neither may be lost.
        let again = mgr.create(new("Phoenix")).await.unwrap();
        assert_eq!(again.id, first.id, "round {round}");
        let tasks: Vec<_> = (0..2)
            .map(|i| {
                let (mgr, id) = (mgr.clone(), again.id.clone());
                tokio::spawn(async move {
                    mgr.update(&id, move |c| {
                        c.settings
                            .env
                            .get_or_insert_with(BTreeMap::new)
                            .insert(format!("L{i}"), "x".into());
                    })
                    .await
                    .unwrap();
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        let env = mgr
            .get(&again.id)
            .await
            .unwrap()
            .config
            .settings
            .env
            .unwrap();
        assert!(
            env.contains_key("L0") && env.contains_key("L1"),
            "round {round}: {env:?}"
        );
        mgr.delete(&again.id).await.unwrap();
    }
}

/// Root ignores permission bits, so the failure injection below cannot work for it.
#[cfg(unix)]
fn permissions_are_enforced() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let probe = tempfile::tempdir().unwrap();
    std::fs::set_permissions(probe.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
    let enforced = std::fs::read_dir(probe.path()).is_err();
    std::fs::set_permissions(probe.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    enforced
}

#[cfg(unix)]
#[tokio::test]
async fn failed_duplicate_leaves_nothing_behind() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, mgr) = setup();
    let src = mgr.create(new("Source")).await.unwrap();
    let mc = src.minecraft_dir();
    // Copied (in name order) before the failure; read-only, like some mod caches.
    std::fs::create_dir_all(mc.join("a_ro/inner")).unwrap();
    std::fs::write(mc.join("a_ro/inner/file.txt"), b"x").unwrap();
    std::fs::set_permissions(
        mc.join("a_ro/inner"),
        std::fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    std::fs::set_permissions(mc.join("a_ro"), std::fs::Permissions::from_mode(0o555)).unwrap();
    // Unreadable: the copy fails after `a_ro` is done.
    std::fs::create_dir_all(mc.join("z_bad")).unwrap();
    std::fs::set_permissions(mc.join("z_bad"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let restore = || {
        for p in ["a_ro", "a_ro/inner", "z_bad"] {
            let _ = std::fs::set_permissions(mc.join(p), std::fs::Permissions::from_mode(0o755));
        }
    };
    if !permissions_are_enforced() {
        restore();
        return;
    }

    let err = mgr.duplicate(&src.id, "Source Copy").await;
    assert!(err.is_err());
    assert_eq!(
        instance_dirs(tmp.path()),
        ["source"],
        "no partial directory left"
    );
    assert_eq!(mgr.list().await.unwrap().len(), 1);

    // The slug is not blocked: once the problem is gone the same name works.
    restore();
    let ok = mgr.duplicate(&src.id, "Source Copy").await.unwrap();
    assert_eq!(ok.id.as_str(), "source-copy");
}

#[cfg(unix)]
#[tokio::test]
async fn duplicate_applies_directory_permissions_after_copying() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, mgr) = setup();
    let src = mgr.create(new("Perms")).await.unwrap();
    let ro = src.minecraft_dir().join("ro");
    std::fs::create_dir_all(ro.join("sub")).unwrap();
    std::fs::write(ro.join("sub/f"), b"data").unwrap();
    std::fs::set_permissions(ro.join("sub"), std::fs::Permissions::from_mode(0o555)).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();

    let copy = mgr.duplicate(&src.id, "Perms Copy").await;
    let copied = copy.as_ref().map(|c| c.minecraft_dir().join("ro")).ok();
    // Make everything deletable again before asserting so the temp dir can be removed.
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(ro.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let copied = copied.expect("copy of read-only dirs succeeds");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&copied), 0o555);
    assert_eq!(mode(&copied.join("sub")), 0o555);
    assert_eq!(std::fs::read(copied.join("sub/f")).unwrap(), b"data");
    for p in [copied.join("sub"), copied.clone()] {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_duplicate_stops_copying_and_cleans_up() {
    let (tmp, mgr) = setup();
    let src = mgr.create(new("Big")).await.unwrap();
    for d in 0..30 {
        let dir = src.minecraft_dir().join(format!("d{d:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..200 {
            std::fs::write(dir.join(format!("f{f}")), b"0123456789").unwrap();
        }
    }
    // Poll the duplicate once so it is under way, then drop it.
    {
        let fut = mgr.duplicate(&src.id, "Big Copy");
        tokio::pin!(fut);
        tokio::select! {
            biased;
            r = &mut fut => { r.unwrap(); }
            _ = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
        }
    }
    wait_until_settled(tmp.path()).await;
    // Either it was already finished (a complete copy) or nothing is left; never a ghost.
    let dirs = instance_dirs(tmp.path());
    assert!(dirs == ["big"] || dirs == ["big", "big-copy"], "{dirs:?}");
    let listed = mgr.list().await.unwrap().len();
    assert_eq!(listed, dirs.len());
    // And the name is usable straight away.
    let again = mgr.duplicate(&src.id, "Big Copy").await.unwrap();
    assert!(again.id.as_str().starts_with("big-copy"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_create_leaves_no_ghost() {
    let (tmp, mgr) = setup();
    let icon = tmp.path().join("big.png");
    write_png(&icon, 2000, 2000);
    for round in 0..12 {
        let mut n = new("Fleeting");
        n.icon = (round % 2 == 0).then(|| icon.clone());
        {
            // Poll once, then drop the future (end of this block) while the work is in flight.
            let fut = mgr.create(n);
            tokio::pin!(fut);
            tokio::select! {
                biased;
                r = &mut fut => { r.unwrap(); }
                _ = tokio::task::yield_now() => {}
            }
        }
        wait_until_settled(tmp.path()).await;
        let dirs = instance_dirs(tmp.path());
        assert_eq!(
            mgr.list().await.unwrap().len(),
            dirs.len(),
            "round {round}: {dirs:?}"
        );
        // Tidy for the next round.
        for inst in mgr.list().await.unwrap() {
            mgr.delete(&inst.id).await.unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn duplicate_retargets_absolute_symlinks_into_the_copy() {
    let (_tmp, mgr) = setup();
    let src = mgr.create(new("Links")).await.unwrap();
    let mc = src.minecraft_dir();
    std::fs::write(mc.join("real.txt"), b"original").unwrap();
    std::os::unix::fs::symlink(mc.join("real.txt"), mc.join("abs.txt")).unwrap();
    std::os::unix::fs::symlink("real.txt", mc.join("rel.txt")).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", mc.join("outside.txt")).unwrap();

    let copy = mgr.duplicate(&src.id, "Links Copy").await.unwrap();
    let cmc = copy.minecraft_dir();
    assert_eq!(
        std::fs::read_link(cmc.join("abs.txt")).unwrap(),
        cmc.join("real.txt")
    );
    assert_eq!(
        std::fs::read_link(cmc.join("rel.txt")).unwrap(),
        Path::new("real.txt")
    );
    assert_eq!(
        std::fs::read_link(cmc.join("outside.txt")).unwrap(),
        Path::new("/etc/hosts")
    );

    // Writing through the copy's link must not touch the source.
    std::fs::write(cmc.join("abs.txt"), b"changed").unwrap();
    assert_eq!(std::fs::read(mc.join("real.txt")).unwrap(), b"original");
    assert_eq!(std::fs::read(cmc.join("real.txt")).unwrap(), b"changed");
}

#[tokio::test]
async fn list_never_returns_ids_the_other_calls_reject() {
    let (tmp, mgr) = setup();
    let ok = mgr.create(new("Fine")).await.unwrap();
    let root = tmp.path().join("instances");
    for odd in ["odd.", "has space ", "semi:colon"] {
        std::fs::create_dir(root.join(odd)).unwrap();
        std::fs::write(
            root.join(odd).join(INSTANCE_FILE),
            "name = \"Odd\"\ngame_version = \"1\"\nloader = \"vanilla\"\ncreated = 2026-01-01T00:00:00Z\n",
        )
        .unwrap();
    }
    let listed = mgr.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, ok.id);
    for inst in listed {
        mgr.get(&inst.id).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn updates_to_the_source_are_not_blocked_by_a_running_duplicate() {
    let (_tmp, mgr) = setup();
    let src = mgr.create(new("Busy Source")).await.unwrap();
    for d in 0..20 {
        let dir = src.minecraft_dir().join(format!("d{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..200 {
            std::fs::write(dir.join(format!("f{f}")), b"x").unwrap();
        }
    }
    let dup = {
        let (mgr, id) = (mgr.clone(), src.id.clone());
        tokio::spawn(async move { mgr.duplicate(&id, "Busy Copy").await })
    };
    // Give the copy a head start, then update the source while it is (probably) still copying.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    for i in 0..20 {
        mgr.update(&src.id, move |c| c.group = Some(format!("g{i}")))
            .await
            .unwrap();
    }
    let copy = dup.await.unwrap().unwrap();
    assert!(copy.minecraft_dir().join("d19/f199").is_file());
    assert_eq!(
        mgr.get(&src.id).await.unwrap().config.group.as_deref(),
        Some("g19")
    );
}
