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
        ..Hooks::default()
    }
}

fn write_script(path: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

fn pid_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

/// Polls until `pid` is gone (an orphan is reaped by init shortly after it dies).
async fn gone(pid: i32) -> bool {
    for _ in 0..100 {
        if !pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A game behind a wrapper that forks it (no `exec`), so the game is the wrapper's child.
/// `setup` runs before the game reports `started`; returns the game's pid once it has.
async fn forked_game(
    dir: &Path,
    setup: &str,
    game_body: &str,
) -> (lodestone_launch::GameProcess, i32) {
    let pid_file = dir.join("game.pid");
    let java = write_script(
        &dir.join("fake-java"),
        &format!(
            "{setup}echo $$ > '{}'\necho started\n{game_body}",
            pid_file.display()
        ),
    );
    let wrapper = write_script(&dir.join("wrapper"), "\"$@\"\necho wrapper-exiting\n");
    let mut p = plan(java, dir.join("g"), &[]);
    p.wrapper = Some(vec![wrapper.display().to_string()]);
    let mut game = spawn(&p, &Hooks::default()).await.unwrap();
    let mut logs = game.logs();
    let first = tokio::time::timeout(Duration::from_secs(10), logs.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.text(), "started");
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid_alive(pid));
    (game, pid)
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
    assert_eq!(exit.signal, Some(15), "SIGTERM first");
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

#[tokio::test]
async fn kill_stops_a_game_forked_by_its_wrapper() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut game, pid) = forked_game(tmp.path(), "", "exec sleep 60\n").await;
    game.kill().unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(10), game.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(exit.killed && !exit.abnormal);
    assert!(gone(pid).await, "the wrapper's child must be stopped too");
}

#[tokio::test]
async fn kill_escalates_to_sigkill_when_sigterm_is_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    // The trap is in place before the game says it started (an ignored signal stays ignored
    // in the `sleep` children too).
    let (mut game, pid) = forked_game(
        tmp.path(),
        "trap '' TERM\n",
        "while :; do sleep 0.1; done\n",
    )
    .await;
    let asked = std::time::Instant::now();
    game.kill().unwrap();
    let waiter = tokio::spawn(game.wait());
    // Halfway through the grace period SIGTERM has been ignored and SIGKILL not yet sent.
    tokio::time::sleep(lodestone_launch::KILL_GRACE / 2).await;
    assert!(
        pid_alive(pid),
        "the game should survive SIGTERM until the grace period ends"
    );
    let exit = tokio::time::timeout(
        lodestone_launch::KILL_GRACE + Duration::from_secs(10),
        waiter,
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(exit.killed);
    // The wrapper dies on SIGTERM; `wait` returns only once its stubborn child is gone too.
    assert!(!pid_alive(pid) || gone(pid).await);
    assert!(asked.elapsed() >= lodestone_launch::KILL_GRACE);
}

#[tokio::test]
async fn dropping_a_running_game_stops_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (game, pid) = forked_game(tmp.path(), "", "exec sleep 60\n").await;
    drop(game);
    assert!(
        gone(pid).await,
        "dropping the GameProcess must not orphan the game"
    );
}

#[tokio::test]
async fn post_exit_hook_runs_after_leftover_processes_are_stopped() {
    // The wrapper exits by itself while a process it started in the background lives on.
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("bg.pid");
    let java = write_script(
        &tmp.path().join("fake-java"),
        &format!(
            "sleep 60 >/dev/null 2>&1 &\necho $! > '{}'\necho done\n",
            pid_file.display()
        ),
    );
    let seen = tmp.path().join("bg-alive-in-hook");
    let post = format!(
        "kill -0 $(cat '{}') 2>/dev/null && touch '{}'; true",
        pid_file.display(),
        seen.display()
    );
    let game = spawn(
        &plan(java, tmp.path().join("g"), &[]),
        &hooks(tmp.path(), None, Some(&post)),
    )
    .await
    .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(20), game.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(exit.code, Some(0));
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(gone(pid).await);
    assert!(
        !seen.exists(),
        "the post-exit hook ran while a game process was alive"
    );
}

#[tokio::test]
async fn a_hook_that_never_finishes_times_out() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("game-ran");
    let java = script(tmp.path(), &format!("touch '{}'\n", marker.display()));
    let mut h = hooks(tmp.path(), Some("sleep 30"), None);
    h.timeout = Duration::from_secs(1);
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        spawn(&plan(java, tmp.path().join("g"), &[]), &h),
    )
    .await
    .expect("the hook timeout must bound the launch")
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Process);
    assert!(err.to_string().contains("did not finish"), "{err}");
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_hook_that_backgrounds_a_process_does_not_hang_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let java = script(tmp.path(), "echo ok\n");
    let h = hooks(tmp.path(), Some("echo from-hook; sleep 20 &"), None);
    let game = tokio::time::timeout(
        Duration::from_secs(10),
        spawn(&plan(java, tmp.path().join("g"), &[]), &h),
    )
    .await
    .expect("a backgrounded child must not keep the hook running")
    .unwrap();
    assert_eq!(game.wait().await.unwrap().code, Some(0));
}

#[tokio::test]
async fn a_jvm_fatal_error_log_is_reported_as_the_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let java = script(
        tmp.path(),
        "echo '# A fatal error has been detected' > hs_err_pid4242.log\nexit 134\n",
    );
    let game = spawn(&plan(java, tmp.path().join("g"), &[]), &Hooks::default())
        .await
        .unwrap();
    let exit = game.wait().await.unwrap();
    assert!(exit.abnormal);
    assert_eq!(
        exit.crash_report.unwrap(),
        tmp.path().join("g").join("hs_err_pid4242.log")
    );
}

#[tokio::test]
async fn overlong_stderr_lines_are_split() {
    let tmp = tempfile::tempdir().unwrap();
    let java = script(
        tmp.path(),
        "head -c 200000 /dev/zero | tr '\\0' x >&2\necho >&2\necho tail >&2\n",
    );
    let mut game = spawn(&plan(java, tmp.path().join("g"), &[]), &Hooks::default())
        .await
        .unwrap();
    let lines = collect(&mut game).await;
    game.wait().await.unwrap();
    let xs: Vec<&LogLine> = lines.iter().filter(|l| l.text().starts_with('x')).collect();
    assert!(xs.len() >= 4, "{}", xs.len());
    assert!(xs.iter().all(|l| l.text().len() <= 64 * 1024));
    assert_eq!(xs.iter().map(|l| l.text().len()).sum::<usize>(), 200_000);
    assert_eq!(lines.last().unwrap().text(), "tail");
}
