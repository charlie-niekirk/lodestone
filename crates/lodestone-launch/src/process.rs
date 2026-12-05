//! Spawning the game, streaming its logs and reporting how it exited.

use crate::command::{LaunchPlan, redact_with};
use crate::log4j::{Log4jParser, LogLine, MAX_LINE, Stream};
use futures::Stream as FuturesStream;
use lodestone_instance::{EffectiveSettings, Instance};
use lodestone_types::{Error, Result, Secret};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Lines kept for a consumer that is not reading; older ones are dropped (and counted).
const LOG_BUFFER_LINES: usize = 20_000;
/// How long `wait` lets the log readers drain after the game exits (a wrapper's child may
/// keep the pipes open).
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long [`GameProcess::kill`]'s SIGTERM has before the game's process group gets SIGKILL.
pub const KILL_GRACE: Duration = Duration::from_secs(5);
/// How long a hook may run before it is killed and the launch fails.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a finished hook's output is still read (a process it left running in the
/// background may hold the pipes open forever).
const HOOK_DRAIN: Duration = Duration::from_millis(500);

/// Signals to a whole process group: the game, a wrapper and anything either of them started.
#[cfg(unix)]
mod group {
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

    fn pid(pgid: u32) -> Option<Pid> {
        i32::try_from(pgid).ok().and_then(Pid::from_raw)
    }

    pub fn terminate(pgid: u32) {
        if let Some(p) = pid(pgid) {
            let _ = kill_process_group(p, Signal::TERM);
        }
    }

    pub fn kill(pgid: u32) {
        if let Some(p) = pid(pgid) {
            let _ = kill_process_group(p, Signal::KILL);
        }
    }

    /// Whether any process is left in the group.
    pub fn alive(pgid: u32) -> bool {
        pid(pgid).is_some_and(|p| test_kill_process_group(p).is_ok())
    }
}

/// Shell commands run around the game (the instance's `pre_launch_hook` / `post_exit_hook`).
///
/// They run through `sh -c` (`cmd /C` on Windows) in the game directory with `env` set, using
/// the MultiMC/Prism variable names (`INST_ID`, `INST_NAME`, `INST_DIR`, `INST_MC_DIR`,
/// `INST_JAVA`); the post-exit hook also gets `INST_EXIT_CODE`. A hook that runs longer than
/// `timeout` is killed (with everything it started) and counts as failed. Output is logged;
/// processes a hook leaves running in the background are not waited for.
#[derive(Debug, Clone)]
pub struct Hooks {
    pub pre_launch: Option<String>,
    pub post_exit: Option<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            pre_launch: None,
            post_exit: None,
            env: BTreeMap::new(),
            cwd: None,
            timeout: HOOK_TIMEOUT,
        }
    }
}

impl Hooks {
    pub fn from_settings(settings: &EffectiveSettings, instance: &Instance, java: &Path) -> Self {
        let non_empty = |s: &Option<String>| s.clone().filter(|s| !s.trim().is_empty());
        let mut env = BTreeMap::new();
        env.insert("INST_ID".into(), instance.id.to_string());
        env.insert("INST_NAME".into(), instance.config.name.clone());
        env.insert(
            "INST_DIR".into(),
            instance.dir.to_string_lossy().into_owned(),
        );
        env.insert(
            "INST_MC_DIR".into(),
            instance.minecraft_dir().to_string_lossy().into_owned(),
        );
        env.insert("INST_JAVA".into(), java.to_string_lossy().into_owned());
        Self {
            pre_launch: non_empty(&settings.pre_launch_hook),
            post_exit: non_empty(&settings.post_exit_hook),
            env,
            cwd: Some(instance.minecraft_dir()),
            timeout: HOOK_TIMEOUT,
        }
    }
}

fn shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
}

/// Runs a hook to completion (or until `hooks.timeout`); its output goes to the launcher log.
async fn run_hook(
    which: &str,
    command: &str,
    hooks: &Hooks,
    extra_env: &[(&str, String)],
) -> Result<()> {
    let mut cmd = shell(command);
    cmd.envs(&hooks.env)
        .envs(extra_env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    if let Some(dir) = &hooks.cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Process(format!("could not run the {which} hook: {e}")))?;
    let pgid = child.id();
    let mut readers = {
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let which = which.to_owned();
        tokio::spawn(async move {
            let log = |line: String| tracing::info!(hook = %which, "{line}");
            tokio::join!(
                async {
                    if let Some(p) = out {
                        read_lines(p, log).await;
                    }
                },
                async {
                    if let Some(p) = err {
                        read_lines(p, log).await;
                    }
                },
            );
        })
    };

    let status = match tokio::time::timeout(hooks.timeout, child.wait()).await {
        Ok(status) => {
            status.map_err(|e| Error::Process(format!("the {which} hook failed: {e}")))?
        }
        Err(_) => {
            #[cfg(unix)]
            if let Some(pgid) = pgid {
                group::kill(pgid);
            }
            #[cfg(not(unix))]
            let _ = pgid;
            let _ = child.start_kill();
            let _ = child.wait().await;
            readers.abort();
            return Err(Error::Process(format!(
                "the {which} hook did not finish within {}s",
                hooks.timeout.as_secs()
            )));
        }
    };
    if tokio::time::timeout(HOOK_DRAIN, &mut readers)
        .await
        .is_err()
    {
        readers.abort();
    }
    if status.success() {
        Ok(())
    } else {
        Err(Error::Process(format!(
            "the {which} hook failed ({status})"
        )))
    }
}

/// How the game ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameExit {
    pub code: Option<i32>,
    /// The signal that ended it (Unix).
    pub signal: Option<i32>,
    /// Exited unsuccessfully without being asked to ([`GameProcess::kill`]).
    pub abnormal: bool,
    /// The newest crash report the game wrote during this run: `crash-reports/*` or a JVM
    /// fatal error log (`hs_err_pid*.log`), both in the game dir.
    pub crash_report: Option<PathBuf>,
    pub duration: Duration,
    /// Ended by [`GameProcess::kill`].
    pub killed: bool,
}

#[derive(Default)]
struct BufferState {
    lines: VecDeque<LogLine>,
    closed: bool,
    dropped: u64,
}

/// Single-consumer queue between the pipe readers and [`GameProcess::logs`]. Bounded: the
/// readers never block (a game whose output nobody reads must not stall on a full pipe).
#[derive(Default)]
struct LogBuffer {
    state: Mutex<BufferState>,
    notify: Notify,
}

impl LogBuffer {
    fn lock(&self) -> std::sync::MutexGuard<'_, BufferState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, line: LogLine) {
        {
            let mut s = self.lock();
            if s.lines.len() >= LOG_BUFFER_LINES {
                s.lines.pop_front();
                s.dropped += 1;
            }
            s.lines.push_back(line);
        }
        self.notify.notify_one();
    }

    fn close(&self) {
        self.lock().closed = true;
        self.notify.notify_one();
    }

    async fn next(&self) -> Option<LogLine> {
        loop {
            {
                let mut s = self.lock();
                if s.dropped > 0 {
                    let n = std::mem::take(&mut s.dropped);
                    return Some(LogLine::Raw {
                        stream: Stream::Stderr,
                        text: format!("[Lodestone] {n} log lines were dropped (not read in time)"),
                    });
                }
                if let Some(line) = s.lines.pop_front() {
                    return Some(line);
                }
                if s.closed {
                    // Leave a permit so another waiting consumer also sees the end.
                    self.notify.notify_one();
                    return None;
                }
            }
            self.notify.notified().await;
        }
    }
}

fn redact_line(secrets: &[Secret], line: LogLine) -> LogLine {
    if secrets.is_empty() {
        return line;
    }
    match line {
        LogLine::Event {
            time,
            level,
            thread,
            logger,
            message,
            throwable,
        } => LogLine::Event {
            time,
            level,
            thread,
            logger,
            message: redact_with(secrets, &message),
            throwable: throwable.map(|t| redact_with(secrets, &t)),
        },
        LogLine::Raw { stream, text } => LogLine::Raw {
            stream,
            text: redact_with(secrets, &text),
        },
    }
}

async fn read_stdout(
    mut pipe: impl AsyncRead + Unpin,
    buffer: Arc<LogBuffer>,
    secrets: Vec<Secret>,
) {
    let mut parser = Log4jParser::new();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for line in parser.push(&chunk[..n]) {
                    buffer.push(redact_line(&secrets, line));
                }
            }
        }
    }
    for line in parser.finish() {
        buffer.push(redact_line(&secrets, line));
    }
}

async fn read_stderr(pipe: impl AsyncRead + Unpin, buffer: Arc<LogBuffer>, secrets: Vec<Secret>) {
    read_lines(pipe, |text| {
        if !text.trim().is_empty() {
            buffer.push(redact_line(
                &secrets,
                LogLine::Raw {
                    stream: Stream::Stderr,
                    text,
                },
            ));
        }
    })
    .await;
}

/// Calls `f` with each line of `pipe` (without its line ending). A line longer than
/// [`MAX_LINE`] is split, so a writer that never sends a newline cannot grow memory.
async fn read_lines(mut pipe: impl AsyncRead + Unpin, mut f: impl FnMut(String)) {
    let mut emit = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        f(text.trim_end_matches(['\n', '\r']).to_owned());
    };
    let mut chunk = vec![0u8; 16 * 1024];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut start = 0;
                for (i, b) in chunk[..n].iter().enumerate() {
                    if *b == b'\n' {
                        append_capped(&mut pending, &chunk[start..i], &mut emit);
                        emit(&pending);
                        pending.clear();
                        start = i + 1;
                    }
                }
                append_capped(&mut pending, &chunk[start..n], &mut emit);
            }
        }
    }
    if !pending.is_empty() {
        emit(&pending);
    }
}

/// Appends `bytes` to the line in progress, emitting [`MAX_LINE`]-sized pieces while it is
/// longer than that (what is left is at most `MAX_LINE`).
fn append_capped(pending: &mut Vec<u8>, bytes: &[u8], emit: &mut impl FnMut(&[u8])) {
    pending.extend_from_slice(bytes);
    while pending.len() > MAX_LINE {
        let rest = pending.split_off(MAX_LINE);
        emit(pending);
        *pending = rest;
    }
}

/// A running game.
pub struct GameProcess {
    child: Child,
    buffer: Arc<LogBuffer>,
    readers: JoinHandle<()>,
    hooks: Hooks,
    started: Instant,
    started_at: SystemTime,
    game_dir: PathBuf,
    killed: bool,
    /// The game's process group (Unix): it leads its own group, so a wrapper's children are
    /// stopped with it.
    pgid: Option<u32>,
    /// When [`GameProcess::kill`] sent SIGTERM (the grace period runs from here).
    term_sent: Option<Instant>,
    /// SIGKILL already sent to the group.
    forced: bool,
    /// Nothing is left in the group; dropping must not signal it any more.
    group_ended: bool,
}

impl std::fmt::Debug for GameProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameProcess")
            .field("pid", &self.child.id())
            .field("game_dir", &self.game_dir)
            .field("killed", &self.killed)
            .finish_non_exhaustive()
    }
}

/// Spawn attempts when the kernel answers `ETXTBSY` ("Text file busy").
const SPAWN_ATTEMPTS: u32 = 20;

/// `cmd.spawn()`, retrying briefly on `ETXTBSY`.
///
/// Linux refuses to `exec` a file while any process still holds it open for writing, for
/// example a runtime that was only just extracted or written, whose writer fd leaked into a
/// concurrently forked child that has not `exec`ed yet. That clears within milliseconds. Bounded
/// (20 attempts, ~1.5 s at most); other errors, and a file that stays busy, are returned as is.
async fn spawn_retrying_busy(cmd: &mut Command) -> std::io::Result<Child> {
    let mut delay = Duration::from_millis(5);
    let mut attempt = 1;
    loop {
        match cmd.spawn() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < SPAWN_ATTEMPTS =>
            {
                tracing::debug!(attempt, "program is busy (ETXTBSY); retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_millis(100));
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// Runs the pre-launch hook (a failing hook aborts the launch), then starts the game with
/// stdout/stderr captured. Logs are read continuously from here on, whether or not anyone
/// calls [`GameProcess::logs`]; the access token is redacted from them.
pub async fn spawn(plan: &LaunchPlan, hooks: &Hooks) -> Result<GameProcess> {
    if let Some(pre) = &hooks.pre_launch {
        run_hook("pre-launch", pre, hooks, &[]).await?;
    }
    tokio::fs::create_dir_all(&plan.cwd)
        .await
        .map_err(|e| Error::io(&plan.cwd, e))?;

    let mut cmd = match plan.wrapper.as_deref() {
        Some([first, rest @ ..]) => {
            let mut c = Command::new(first);
            c.args(rest).arg(&plan.program);
            c
        }
        _ => Command::new(&plan.program),
    };
    cmd.args(&plan.args)
        .current_dir(&plan.cwd)
        .envs(&plan.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The game leads a new process group, so stopping it also stops whatever a wrapper
    // forked. (Ctrl-C in a terminal no longer reaches it directly; the caller stops it.)
    // TODO(windows): put the game in a job object so a wrapper's children are stopped too.
    #[cfg(unix)]
    cmd.process_group(0);
    let started = Instant::now();
    let started_at = SystemTime::now();
    let mut child = spawn_retrying_busy(&mut cmd).await.map_err(|e| {
        Error::Process(format!(
            "could not start {}: {e}",
            plan.wrapper
                .as_ref()
                .and_then(|w| w.first().cloned())
                .unwrap_or_else(|| plan.program.display().to_string())
        ))
    })?;
    let pgid = if cfg!(unix) { child.id() } else { None };
    tracing::info!(pid = child.id(), "game started");
    tracing::debug!(command = %plan.redacted(), "game command line");

    let buffer = Arc::new(LogBuffer::default());
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let secrets = plan.secrets().to_vec();
    let readers = {
        let buffer = buffer.clone();
        tokio::spawn(async move {
            let out = async {
                if let Some(p) = stdout {
                    read_stdout(p, buffer.clone(), secrets.clone()).await;
                }
            };
            let err = async {
                if let Some(p) = stderr {
                    read_stderr(p, buffer.clone(), secrets.clone()).await;
                }
            };
            tokio::join!(out, err);
            buffer.close();
        })
    };

    Ok(GameProcess {
        child,
        buffer,
        readers,
        hooks: hooks.clone(),
        started,
        started_at,
        game_dir: plan.cwd.clone(),
        killed: false,
        pgid,
        term_sent: None,
        forced: false,
        group_ended: false,
    })
}

impl GameProcess {
    /// OS process id (while running).
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// The game's output as [`LogLine`]s: log4j events parsed incrementally from stdout,
    /// other stdout lines and stderr as raw lines. Ends when both pipes close.
    ///
    /// There is one queue: lines produced before the first call are kept (up to a bound) and
    /// each line goes to whichever stream reads it first.
    pub fn logs(&mut self) -> impl FuturesStream<Item = LogLine> + Send + Unpin + 'static + use<> {
        let buffer = self.buffer.clone();
        Box::pin(futures::stream::unfold(buffer, |b| async move {
            let line = b.next().await?;
            Some((line, b))
        }))
    }

    /// Ask the game to stop. On Unix the game's whole process group (the game, a wrapper and
    /// anything they started) gets SIGTERM, then SIGKILL [`KILL_GRACE`] later while
    /// [`wait`](Self::wait) runs; calling `kill` again sends SIGKILL at once. On Windows the
    /// game process is terminated. [`wait`](Self::wait) still reports the exit; it will not
    /// count as abnormal. Dropping a running `GameProcess` kills the group too.
    pub fn kill(&mut self) -> Result<()> {
        self.killed = true;
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            if self.term_sent.is_none() {
                self.term_sent = Some(Instant::now());
                group::terminate(pgid);
            } else {
                self.force_kill();
            }
            return Ok(());
        }
        match self.child.start_kill() {
            Ok(()) => Ok(()),
            // Already exited.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Ok(()),
            Err(e) => Err(Error::Process(format!("could not stop the game: {e}"))),
        }
    }

    fn force_kill(&mut self) {
        self.forced = true;
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            group::kill(pgid);
        }
        let _ = self.child.start_kill();
    }

    /// Make sure nothing is left of the game's process group: anything still running (a
    /// wrapper's child that outlived it) gets SIGTERM, then SIGKILL after [`KILL_GRACE`].
    async fn end_group(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            let give_up = Instant::now() + KILL_GRACE + Duration::from_secs(5);
            while group::alive(pgid) {
                match self.term_sent {
                    None => {
                        tracing::info!(pgid, "stopping processes the game left running");
                        self.term_sent = Some(Instant::now());
                        group::terminate(pgid);
                    }
                    Some(t) if t.elapsed() >= KILL_GRACE => group::kill(pgid),
                    Some(_) => {}
                }
                if Instant::now() >= give_up {
                    tracing::warn!(pgid, "processes in the game's group did not stop");
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        self.group_ended = true;
    }

    /// Wait for the game to exit, let the log readers drain, make sure nothing it started is
    /// left running, look for a crash report, then run the post-exit hook (a failing hook is
    /// logged, not returned).
    pub async fn wait(mut self) -> Result<GameExit> {
        let status = loop {
            let escalate_at = match self.term_sent {
                Some(t) if !self.forced => Some(tokio::time::Instant::from_std(t + KILL_GRACE)),
                _ => None,
            };
            let escalate = async {
                match escalate_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                status = self.child.wait() => break status
                    .map_err(|e| Error::Process(format!("waiting for the game failed: {e}")))?,
                () = escalate => {
                    tracing::warn!("the game did not stop after SIGTERM; killing it");
                    self.force_kill();
                }
            }
        };
        let duration = self.started.elapsed();
        if self.killed {
            self.end_group().await;
        }
        if tokio::time::timeout(DRAIN_TIMEOUT, &mut self.readers)
            .await
            .is_err()
        {
            self.readers.abort();
            self.buffer.close();
        }
        self.end_group().await;

        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;

        let crash_report = {
            let (dir, since) = (self.game_dir.clone(), self.started_at);
            tokio::task::spawn_blocking(move || find_crash_report(&dir, since))
                .await
                .unwrap_or(None)
        };
        let exit = GameExit {
            code: status.code(),
            signal,
            abnormal: !self.killed && !status.success(),
            crash_report,
            duration,
            killed: self.killed,
        };
        tracing::info!(code = ?exit.code, signal = ?exit.signal, abnormal = exit.abnormal, "game exited");

        if let Some(post) = &self.hooks.post_exit {
            let code = exit.code.map(|c| c.to_string()).unwrap_or_default();
            if let Err(err) =
                run_hook("post-exit", post, &self.hooks, &[("INST_EXIT_CODE", code)]).await
            {
                tracing::warn!(%err, "post-exit hook failed");
            }
        }
        Ok(exit)
    }
}

impl Drop for GameProcess {
    /// A game nobody waits for any more is not left running: its process group is killed.
    /// (The group leader is not reaped until `wait`, so its id cannot have been reused.)
    fn drop(&mut self) {
        if self.group_ended {
            return;
        }
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            group::kill(pgid);
        }
        // `kill_on_drop` covers the game process itself (and Windows).
    }
}

/// The newest crash report written since `since`: `<game_dir>/crash-reports/*` or a JVM
/// fatal error log `<game_dir>/hs_err_pid*.log` (the JVM writes it to its working directory).
fn find_crash_report(game_dir: &Path, since: SystemTime) -> Option<PathBuf> {
    // File times can be coarse; allow a little slack.
    let since = since.checked_sub(Duration::from_secs(2)).unwrap_or(since);
    let entries = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten();
    let reports = entries(game_dir.join("crash-reports"));
    let hs_err = entries(game_dir.to_path_buf()).filter(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        name.starts_with("hs_err_pid") && name.ends_with(".log")
    });
    reports
        .chain(hs_err)
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified = meta.modified().ok()?;
            (meta.is_file() && modified >= since).then(|| (modified, e.path()))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn lines_of(input: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        read_lines(input, |l| out.push(l)).await;
        out
    }

    #[tokio::test]
    async fn long_lines_are_capped_whichever_read_brings_the_newline() {
        // A slice reader returns 16 KiB per read: the line reaches exactly MAX_LINE, then the
        // read with its last bytes also carries the newline.
        for extra in [0, 1, 100, MAX_LINE, 3 * MAX_LINE + 7] {
            let mut input = vec![b'x'; MAX_LINE + extra];
            input.extend_from_slice(b"\nnext\n");
            let lines = lines_of(&input).await;
            assert!(lines.iter().all(|l| l.len() <= MAX_LINE), "extra {extra}");
            let xs: usize = lines
                .iter()
                .filter(|l| l.starts_with('x'))
                .map(String::len)
                .sum();
            assert_eq!(xs, MAX_LINE + extra);
            assert_eq!(lines.last().map(String::as_str), Some("next"));
        }
        assert_eq!(lines_of(b"a\r\n\nb").await, ["a", "", "b"]);
    }
}
