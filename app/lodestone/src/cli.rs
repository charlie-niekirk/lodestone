//! Headless commands: `versions`, `create`, `launch`, all through [`lodestone_core::Core`].

use lodestone_core::types::{
    Error, InstanceId, Loader, McVersion, ProgressEvent, ProgressKind, Result,
};
use lodestone_core::{Core, CoreEvent, NewInstance, PlayOptions, is_render_ready};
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

    enum Outcome {
        RenderReady,
        TimedOut,
        Interrupted,
    }
    let mut printer = ProgressPrinter::default();
    // Counted from when the game starts (after any install), like before.
    let mut deadline: Option<tokio::time::Instant> = None;
    let mut stopping: Option<Outcome> = None;
    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());

    let exit = loop {
        let timeout = async {
            match deadline {
                Some(d) if stopping.is_none() => tokio::time::sleep_until(d).await,
                _ => std::future::pending().await,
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
                    deadline = args.timeout.map(|t| tokio::time::Instant::now() + t);
                }
                Some(CoreEvent::Log { instance, line }) if instance == id => {
                    println!("{}", line.display());
                    if args.quit_after_render && stopping.is_none() && is_render_ready(&line) {
                        eprintln!("==> Render-ready: {:?}; stopping the game", line.text());
                        stopping = Some(Outcome::RenderReady);
                        core.launch().kill(&id)?;
                    }
                }
                Some(CoreEvent::GameExited { instance, exit }) if instance == id => break exit,
                Some(CoreEvent::Lagged { missed }) => {
                    eprintln!("    warning: {missed} launcher events were dropped");
                }
                Some(_) => {}
                None => return Err(Error::other("the launcher core stopped")),
            },
            () = timeout => {
                eprintln!("==> Timed out; stopping the game");
                stopping = Some(Outcome::TimedOut);
                core.launch().kill(&id)?;
            }
            // The game runs in its own process group, so Ctrl-C only reaches us: stop it
            // (or cancel the install), then wait for it to end.
            _ = &mut ctrl_c, if stopping.is_none() => {
                eprintln!("==> Interrupted; stopping the game");
                stopping = Some(Outcome::Interrupted);
                if core.launch().kill(&id).is_err() {
                    core.cancel(job);
                }
            }
        }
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
