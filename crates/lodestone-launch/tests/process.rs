//! Spawning, log streaming, hooks and exit reporting, with a shell script standing in for Java.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use futures::StreamExt;
use lodestone_launch::{
    Hooks, LaunchPlan, Level, LogLine, REDACTED, Stream, is_render_ready, spawn,
};
use lodestone_types::{ErrorKind, Secret};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const TOKEN: &str = "very-secret-token-value";

fn script(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-java");
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn plan(program: PathBuf, cwd: PathBuf, args: &[&str]) -> LaunchPlan {
    LaunchPlan::new(
        program,
        args.iter().map(|s| (*s).to_owned()).collect(),
        cwd,
        BTreeMap::from([("FAKE_ENV".to_owned(), "from-plan".to_owned())]),
        None,
        vec![Secret::new(TOKEN)],
    )
}

fn hooks(dir: &Path, pre: Option<&str>, post: Option<&str>) -> Hooks {
    Hooks {
        pre_launch: pre.map(str::to_owned),
        post_exit: post.map(str::to_owned),
        env: BTreeMap::from([("INST_DIR".to_owned(), dir.display().to_string())]),
        cwd: Some(dir.to_path_buf()),
    }
}

async fn collect(game: &mut lodestone_launch::GameProcess) -> Vec<LogLine> {
    tokio::time::timeout(Duration::from_secs(20), game.logs().collect::<Vec<_>>())
        .await
        .expect("log stream should end when the game exits")
}

#[tokio::test]
async fn logs_are_parsed_redacted_and_exit_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let game_dir = tmp.path().join(".minecraft");
    let body = r#"
test -f "$INST_DIR_CHECK/pre.txt" && echo "pre hook ran first"
echo "args: $*"
echo "cwd: $(pwd)"
echo "env: $FAKE_ENV"
cat <<'EOF'
<log4j:Event logger="net.minecraft.client.Minecraft" timestamp="1700000000000" level="INFO" thread="main">
  <log4j:Message><![CDATA[(Session ID is token:very-secret-token-value:0123)]]></log4j:Message>
</log4j:Event>
EOF
echo "stderr says very-secret-token-value" >&2
printf '<log4j:Event logger="snd" timestamp="1700000000001" level="WARN" thread="Sound">'
sleep 0.2
printf '<log4j:Message><![CDATA[Sound engine started]]></log4j:Message></log4j:Event>\n'
mkdir -p crash-reports && echo boom > crash-reports/crash-2026-01-01_00.00.00-client.txt
exit 3
"#;
    let java = script(tmp.path(), body);
    let mut p = plan(java, game_dir.clone(), &["--accessToken", TOKEN, "--demo"]);
    p.env
        .insert("INST_DIR_CHECK".into(), tmp.path().display().to_string());
    let h = hooks(
        tmp.path(),
        Some(r#"echo pre > "$INST_DIR/pre.txt""#),
        Some(r#"echo "$INST_EXIT_CODE" > "$INST_DIR/post.txt""#),
    );

    let mut game = spawn(&p, &h).await.unwrap();
    let lines = collect(&mut game).await;
    let exit = game.wait().await.unwrap();

    let texts: Vec<String> = lines.iter().map(|l| l.text().to_owned()).collect();
    assert!(
        texts.contains(&"pre hook ran first".to_owned()),
        "{texts:?}"
    );
    assert!(
        texts.contains(&format!("args: --accessToken {REDACTED} --demo")),
        "{texts:?}"
    );
    assert!(
        texts.contains(&format!(
            "cwd: {}",
            game_dir.canonicalize().unwrap().display()
        )) || texts.contains(&format!("cwd: {}", game_dir.display())),
        "{texts:?}"
    );
    assert!(texts.contains(&"env: from-plan".to_owned()), "{texts:?}");
    assert!(texts.iter().all(|t| !t.contains(TOKEN)), "{texts:?}");

    let session = lines
        .iter()
        .find(|l| l.text().contains("Session ID"))
        .unwrap();
    match session {
        LogLine::Event {
            level,
            thread,
            logger,
            message,
            ..
        } => {
            assert_eq!(*level, Level::Info);
            assert_eq!(thread, "main");
            assert_eq!(logger, "net.minecraft.client.Minecraft");
            assert_eq!(message, &format!("(Session ID is token:{REDACTED}:0123)"));
        }
        other => panic!("expected an event, got {other:?}"),
    }
    assert!(lines.iter().any(|l| matches!(
        l,
        LogLine::Raw { stream: Stream::Stderr, text } if text == &format!("stderr says {REDACTED}")
    )));
    // The event split across two writes arrives whole.
    let ready = lines.iter().find(|l| is_render_ready(l)).unwrap();
    assert!(matches!(
        ready,
        LogLine::Event {
            level: Level::Warn,
            ..
        }
    ));

    assert_eq!(exit.code, Some(3));
    assert!(exit.abnormal);
    assert!(!exit.killed);
    assert!(
        exit.crash_report
            .as_ref()
            .unwrap()
            .ends_with("crash-reports/crash-2026-01-01_00.00.00-client.txt")
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("post.txt"))
            .unwrap()
            .trim(),
        "3"
    );
}

#[tokio::test]
async fn kill_stops_the_game_and_is_not_abnormal() {
    let tmp = tempfile::tempdir().unwrap();
    let java = script(tmp.path(), "echo started\nexec sleep 30\n");
    let mut game = spawn(&plan(java, tmp.path().join("g"), &[]), &Hooks::default())
        .await
        .unwrap();
    let mut logs = game.logs();
    let first = tokio::time::timeout(Duration::from_secs(10), logs.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.text(), "started");
    game.kill().unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(10), game.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(exit.killed);
    assert!(!exit.abnormal);
    assert_eq!(exit.signal, Some(9));
    assert!(exit.duration < Duration::from_secs(10));
    assert!(exit.crash_report.is_none());
    // The stream ends once the game is gone.
    assert!(logs.next().await.is_none());
}

#[tokio::test]
async fn failing_pre_launch_hook_prevents_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("game-ran");
    let java = script(tmp.path(), &format!("touch '{}'\n", marker.display()));
    let err = spawn(
        &plan(java, tmp.path().join("g"), &[]),
        &hooks(tmp.path(), Some("exit 7"), None),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Process, "{err}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!marker.exists());
}

#[tokio::test]
async fn unread_output_never_blocks_the_game() {
    // ~1.3 MB of output, far more than a pipe buffer, with nobody reading the stream.
    let tmp = tempfile::tempdir().unwrap();
    let java = script(
        tmp.path(),
        "i=0; while [ $i -lt 30000 ]; do echo \"line $i padding-padding-padding\"; i=$((i+1)); done\n",
    );
    let mut game = spawn(&plan(java, tmp.path().join("g"), &[]), &Hooks::default())
        .await
        .unwrap();
    // Take the stream but do not read it until the game has exited.
    let logs = game.logs();
    let exit = tokio::time::timeout(Duration::from_secs(60), game.wait())
        .await
        .expect("the game must not stall on a full pipe")
        .unwrap();
    let lines: Vec<LogLine> = logs.collect().await;
    assert_eq!(exit.code, Some(0));
    // The oldest lines were dropped (and that is reported), the newest are all there.
    assert!(
        lines[0].text().contains("log lines were dropped"),
        "{:?}",
        lines[0]
    );
    assert_eq!(
        lines.last().unwrap().text(),
        "line 29999 padding-padding-padding"
    );
    assert!(lines.len() <= 20_001);
}

#[tokio::test]
async fn wrapper_command_runs_the_game() {
    let tmp = tempfile::tempdir().unwrap();
    let java = script(tmp.path(), "echo \"wrapped: $WRAPPED $1\"\n");
    let mut p = plan(java, tmp.path().join("g"), &["arg1"]);
    p.wrapper = Some(vec!["env".into(), "WRAPPED=yes".into()]);
    let mut game = spawn(&p, &Hooks::default()).await.unwrap();
    let lines = collect(&mut game).await;
    assert_eq!(lines[0].text(), "wrapped: yes arg1");
    assert_eq!(game.wait().await.unwrap().code, Some(0));
}
