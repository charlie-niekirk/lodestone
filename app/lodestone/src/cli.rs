//! Headless commands: `versions`, `create`, `launch`, all through [`lodestone_core::Core`].

use lodestone_core::types::{
    Error, InstanceId, JobId, Loader, McVersion, ProgressEvent, ProgressKind, Result,
};
use lodestone_core::{
    Activity, Core, CoreEvent, JobState, KILL_GRACE, NewInstance, PlayOptions, is_render_ready,
};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub async fn versions(core: Core, snapshots: bool) -> Result<ExitCode> {
    let list = core.versions().list().await?;
    for v in &list.versions {
        if !snapshots && !v.is_release() {
            continue;
        }
        println!(
            "{:<24} {:<10} {}",
            v.id.as_str(),
            v.kind.as_str(),
            v.release_date
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn create(
    core: Core,
    name: String,
    version: String,
    group: Option<String>,
) -> Result<ExitCode> {
    let instance = core
        .instances()
        .create(NewInstance {
            name,
            group,
            game_version: McVersion::new(&version),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        })
        .await
        .map_err(|e| match e {
            Error::NotFound(what) => {
                Error::NotFound(format!("{what} (see `lodestone versions --snapshots`)"))
            }
            e => e,
        })?;
    println!("{}", instance.id);
    Ok(ExitCode::SUCCESS)
}

pub struct LaunchArgs {
    pub id: String,
    pub dry_run: bool,
    pub dev_offline: Option<String>,
    pub quit_after_render: bool,
    pub timeout: Option<Duration>,
}

/// Prints a job's progress to stderr: stages, messages, and a throttled files/bytes line.
#[derive(Default)]
struct ProgressPrinter {
    last: Option<Instant>,
    items: (u64, u64),
}

impl ProgressPrinter {
    fn print(&mut self, event: &ProgressEvent) {
        match &event.kind {
            ProgressKind::Stage { name } => {
                eprintln!("==> {name}");
                self.last = None;
                self.items = (0, 0);
            }
            ProgressKind::Items { done, total } => self.items = (*done, *total),
            ProgressKind::Bytes { done, total } => {
                let due = self
                    .last
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
                let finished = total.is_some_and(|t| *done >= t) && self.items.0 >= self.items.1;
                if (due || finished) && self.items.1 > 0 && (self.items.0 > 0 || *done > 0) {
                    let mb = |b: u64| b as f64 / 1_048_576.0;
                    let total = total.map(|t| format!("{:.1}", mb(t))).unwrap_or("?".into());
                    eprintln!(
                        "    {}/{} files, {:.1}/{} MiB",
                        self.items.0,
                        self.items.1,
                        mb(*done),
                        total
                    );
                    self.last = Some(Instant::now());
                }
            }
            ProgressKind::Message { text } => eprintln!("    {text}"),
            ProgressKind::Warning { text } => eprintln!("    warning: {text}"),
            _ => {}
        }
    }
}

enum Outcome {
    RenderReady,
    TimedOut,
    Interrupted,
}

/// How long after a stop request `launch` waits for the game before giving up: the core
/// SIGKILLs it after [`KILL_GRACE`], so this only trips if even that fails.
const STOP_BACKSTOP: Duration = Duration::from_secs(KILL_GRACE.as_secs() + 15);

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Ask the game to stop (or cancel the install) and bound the wait for it.
fn stop(
    core: &Core,
    id: &InstanceId,
    job: JobId,
    stopping: &mut Option<Outcome>,
    why: Outcome,
    deadline: &mut Option<tokio::time::Instant>,
) {
    *stopping = Some(why);
    *deadline = Some(tokio::time::Instant::now() + STOP_BACKSTOP);
    if core.launch().kill(id).is_err() {
        // Not running (yet): cancel the launch job instead.
        core.cancel(job);
    }
}

/// After dropped events: if the launch job ended unseen, the exit code to return.
fn settle_after_lag(
    core: &Core,
    id: &InstanceId,
    job: JobId,
    started: bool,
) -> Result<Option<ExitCode>> {
    if started || !matches!(core.launch().activity(id), Activity::Idle) {
        return Ok(None);
    }
    match core.job(job).map(|j| j.state) {
        Some(JobState::Failed { message, .. }) => Err(Error::other(message)),
        Some(JobState::Cancelled) => {
            eprintln!("==> Cancelled");
            Ok(Some(ExitCode::from(130)))
        }
        // The job finished, so the game started and has already exited again.
        Some(JobState::Finished) => {
            eprintln!("==> Game exited (its exit status was among the dropped events)");
            Ok(Some(ExitCode::FAILURE))
        }
        _ => Ok(None),
    }
}

pub async fn launch(core: Core, args: LaunchArgs) -> Result<ExitCode> {
    let id = InstanceId::new(&args.id);
    if args.dry_run {
        let dry = core.launch().dry_run(&id, args.dev_offline).await?;
        for note in &dry.notes {
            eprintln!("    {note}");
        }
        println!("{}", dry.command);
        return Ok(ExitCode::SUCCESS);
    }

    // Subscribe first so nothing the job emits is missed.
    let mut events = core.subscribe();
    let job = core.launch().play_with(
        &id,
        PlayOptions {
            dev_offline: args.dev_offline,
        },
    )?;
    eprintln!("==> Launching {id}");

    // Every Ctrl-C, as a stream: the first stops the game (or cancels the install), a second
    // one force-kills it. The game runs in its own process group, so Ctrl-C only reaches us.
    let (interrupt_tx, mut interrupts) = tokio::sync::mpsc::unbounded_channel::<()>();
    let forward = tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            if interrupt_tx.send(()).is_err() {
                break;
            }
        }
    });
    let _forward = AbortOnDrop(forward);

    let mut printer = ProgressPrinter::default();
    // Counted from when the game starts (after any install), like before.
    let mut deadline: Option<tokio::time::Instant> = None;
    let mut stopping: Option<Outcome> = None;
    let mut started = false;

    let exit = loop {
        // Before a stop: the --timeout. After one: how long we wait for the game to go (the
        // core escalates to SIGKILL after KILL_GRACE; this is only a backstop).
        let timer = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            event = events.recv() => match event {
                Some(CoreEvent::Progress(p)) if p.job == job => {
                    printer.print(&p);
                    match p.kind {
                        ProgressKind::Failed { message, .. } => return Err(Error::other(message)),
                        ProgressKind::Cancelled => {
                            eprintln!("==> Cancelled");
                            return Ok(ExitCode::from(130));
                        }
                        _ => {}
                    }
                }
                Some(CoreEvent::GameStarted { instance }) if instance == id => {
                    eprintln!("==> Game started");
                    started = true;
                    if stopping.is_none() {
                        deadline = args.timeout.map(|t| tokio::time::Instant::now() + t);
                    }
                }
                Some(CoreEvent::Log { instance, line }) if instance == id => {
                    println!("{}", line.display());
                    if args.quit_after_render && stopping.is_none() && is_render_ready(&line) {
                        eprintln!("==> Render-ready: {:?}; stopping the game", line.text());
                        stop(&core, &id, job, &mut stopping, Outcome::RenderReady, &mut deadline);
                    }
                }
                Some(CoreEvent::GameExited { instance, exit }) if instance == id => break Some(exit),
                Some(CoreEvent::Lagged { missed }) => {
                    eprintln!("    warning: {missed} launcher events were dropped");
                    // The end of the launch may have been among them: ask the core.
                    if let Some(code) = settle_after_lag(&core, &id, job, started)? {
                        return Ok(code);
                    }
                    if matches!(core.launch().activity(&id), Activity::Idle) && started {
                        break None;
                    }
                }
                Some(_) => {}
                None => return Err(Error::other("the launcher core stopped")),
            },
            () = timer => {
                if stopping.is_none() {
                    eprintln!("==> Timed out; stopping the game");
                    stop(&core, &id, job, &mut stopping, Outcome::TimedOut, &mut deadline);
                } else {
                    return Err(Error::Process(format!(
                        "the game did not exit within {}s of being stopped",
                        STOP_BACKSTOP.as_secs()
                    )));
                }
            }
            Some(()) = interrupts.recv() => {
                if stopping.is_none() {
                    eprintln!("==> Interrupted; stopping the game (Ctrl-C again to kill it)");
                    stop(&core, &id, job, &mut stopping, Outcome::Interrupted, &mut deadline);
                } else {
                    eprintln!("==> Killing the game");
                    stopping = Some(Outcome::Interrupted);
                    // A second stop request force-kills (SIGKILL to the group).
                    let _ = core.launch().kill(&id);
                }
            }
        }
    };

    let Some(exit) = exit else {
        eprintln!("==> Game exited (its exit status was among the dropped events)");
        return Ok(match stopping {
            Some(Outcome::RenderReady) => ExitCode::SUCCESS,
            Some(Outcome::Interrupted) => ExitCode::from(130),
            _ => ExitCode::FAILURE,
        });
    };
    match stopping {
        Some(Outcome::RenderReady) => {
            eprintln!("    stopped after {:.1}s", exit.duration.as_secs_f64());
            Ok(ExitCode::SUCCESS)
        }
        Some(Outcome::TimedOut) => Ok(ExitCode::FAILURE),
        Some(Outcome::Interrupted) => Ok(ExitCode::from(130)),
        None => {
            eprintln!(
                "==> Game exited (code {:?}, signal {:?}) after {:.1}s",
                exit.code,
                exit.signal,
                exit.duration.as_secs_f64()
            );
            if let Some(report) = &exit.crash_report {
                eprintln!("    crash report: {}", report.display());
            }
            if args.quit_after_render {
                eprintln!("    the game exited before it was render-ready");
                return Ok(ExitCode::FAILURE);
            }
            Ok(if exit.abnormal {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}
