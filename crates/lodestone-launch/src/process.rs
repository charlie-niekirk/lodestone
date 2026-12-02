//! Spawning the game, streaming its logs and reporting how it exited.

use crate::command::{LaunchPlan, redact_with};
use crate::log4j::{Log4jParser, LogLine, Stream};
use futures::Stream as FuturesStream;
use lodestone_instance::{EffectiveSettings, Instance};
use lodestone_types::{Error, Result, Secret};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Lines kept for a consumer that is not reading; older ones are dropped (and counted).
const LOG_BUFFER_LINES: usize = 20_000;
/// How long `wait` lets the log readers drain after the game exits (a wrapper's child may
/// keep the pipes open).
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Shell commands run around the game (the instance's `pre_launch_hook` / `post_exit_hook`).
///
/// They run through `sh -c` (`cmd /C` on Windows) in the game directory with `env` set, using
/// the MultiMC/Prism variable names (`INST_ID`, `INST_NAME`, `INST_DIR`, `INST_MC_DIR`,
/// `INST_JAVA`); the post-exit hook also gets `INST_EXIT_CODE`.
#[derive(Debug, Clone, Default)]
pub struct Hooks {
    pub pre_launch: Option<String>,
    pub post_exit: Option<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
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

/// Runs a hook to completion; its output goes to the launcher log.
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
        .kill_on_drop(true);
    if let Some(dir) = &hooks.cwd {
        cmd.current_dir(dir);
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| Error::Process(format!("could not run the {which} hook: {e}")))?;
    for line in String::from_utf8_lossy(&out.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&out.stderr).lines())
    {
        tracing::info!(hook = which, "{line}");
    }
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Process(format!(
            "the {which} hook failed ({})",
            out.status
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
    /// A crash report the game wrote during this run (`crash-reports/` in the game dir).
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
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\n', '\r']);
                if !text.trim().is_empty() {
                    buffer.push(redact_line(
                        &secrets,
                        LogLine::Raw {
                            stream: Stream::Stderr,
                            text: text.to_owned(),
                        },
                    ));
                }
            }
        }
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

/// Runs the pre-launch hook (a failing hook aborts the launch), then starts the game with
/// stdout/stderr captured. Logs are read continuously from here on, whether or not anyone
/// calls [`GameProcess::logs`]; the access token is redacted from them.
pub async fn spawn(plan: &LaunchPlan, hooks: &Hooks) -> Result<GameProcess> {
    if let Some(pre) = &hooks.pre_launch {
        run_hook("pre-launch", pre, hooks, &[]).await?;
    }
    std::fs::create_dir_all(&plan.cwd).map_err(|e| Error::io(&plan.cwd, e))?;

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
        .stderr(Stdio::piped());
    let started = Instant::now();
    let started_at = SystemTime::now();
    let mut child = cmd.spawn().map_err(|e| {
        Error::Process(format!(
            "could not start {}: {e}",
            plan.wrapper
                .as_ref()
                .and_then(|w| w.first().cloned())
                .unwrap_or_else(|| plan.program.display().to_string())
        ))
    })?;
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

    /// Ask the game to stop now (SIGKILL / TerminateProcess). [`wait`](Self::wait) still
    /// reports the exit; it will not count as abnormal.
    pub fn kill(&mut self) -> Result<()> {
        self.killed = true;
        match self.child.start_kill() {
            Ok(()) => Ok(()),
            // Already exited.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Ok(()),
            Err(e) => Err(Error::Process(format!("could not stop the game: {e}"))),
        }
    }

    /// Wait for the game to exit, let the log readers drain, look for a crash report, then run
    /// the post-exit hook (a failing hook is logged, not returned).
    pub async fn wait(mut self) -> Result<GameExit> {
        let status = self
            .child
            .wait()
            .await
            .map_err(|e| Error::Process(format!("waiting for the game failed: {e}")))?;
        let duration = self.started.elapsed();
        if tokio::time::timeout(DRAIN_TIMEOUT, &mut self.readers)
            .await
            .is_err()
        {
            self.readers.abort();
            self.buffer.close();
        }

        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;

        let crash_report = find_crash_report(&self.game_dir, self.started_at);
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

/// The newest file in `<game_dir>/crash-reports/` written since `since`.
fn find_crash_report(game_dir: &Path, since: SystemTime) -> Option<PathBuf> {
    // File times can be coarse; allow a little slack.
    let since = since.checked_sub(Duration::from_secs(2)).unwrap_or(since);
    std::fs::read_dir(game_dir.join("crash-reports"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified = meta.modified().ok()?;
            (meta.is_file() && modified >= since).then(|| (modified, e.path()))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}
