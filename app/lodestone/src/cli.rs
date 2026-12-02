//! Headless commands: `versions`, `create`, `launch`.

use futures::StreamExt;
use lodestone_auth::AccountManager;
use lodestone_instance::{InstanceManager, NewInstance, effective_settings};
use lodestone_launch::{
    Hooks, Installed, LaunchDeps, build_launch, install, is_render_ready, plan_install, spawn,
};
use lodestone_net::HttpClient;
use lodestone_store::DataDirs;
use lodestone_types::{
    Error, InstanceId, LaunchIdentity, Loader, McVersion, Platform, ProgressKind, ProgressSink,
    Result,
};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How old the cached manifest may be before `versions`/`create` refetch it.
const MANIFEST_MAX_AGE: Duration = Duration::from_secs(60 * 60);

fn data_dirs() -> Result<DataDirs> {
    let dirs = DataDirs::resolve()?;
    dirs.ensure()?;
    Ok(dirs)
}

pub async fn versions(snapshots: bool) -> Result<ExitCode> {
    let dirs = data_dirs()?;
    let deps = LaunchDeps::new(dirs, HttpClient::new()?);
    let manifest = deps.versions().manifest(MANIFEST_MAX_AGE).await?;
    for v in &manifest.versions {
        let kind = v.kind.as_str();
        if !snapshots && kind != "release" {
            continue;
        }
        let date = v.release_time.date();
        println!("{:<24} {:<10} {date}", v.id.as_str(), kind);
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn create(name: String, version: String, group: Option<String>) -> Result<ExitCode> {
    let dirs = data_dirs()?;
    let deps = LaunchDeps::new(dirs.clone(), HttpClient::new()?);
    let manifest = deps.versions().manifest(MANIFEST_MAX_AGE).await?;
    if manifest.find(&version).is_none() {
        return Err(Error::NotFound(format!(
            "Minecraft version `{version}` (see `lodestone versions --snapshots`)"
        )));
    }
    let instance = InstanceManager::new(dirs)
        .create(NewInstance {
            name,
            group,
            game_version: McVersion::new(version),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        })
        .await?;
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

async fn identity(
    dirs: &DataDirs,
    http: &HttpClient,
    dev_offline: Option<&str>,
) -> Result<LaunchIdentity> {
    let accounts = AccountManager::new(dirs.clone(), http.clone());
    let account = match dev_offline {
        #[cfg(debug_assertions)]
        Some(name) => accounts.add_dev_offline(name).await?,
        #[cfg(not(debug_assertions))]
        Some(_) => {
            return Err(Error::Unsupported(
                "--dev-offline is only available in debug builds".into(),
            ));
        }
        None => accounts.active().await?.ok_or_else(|| {
            Error::Auth(
                "no account selected: sign in from the launcher window \
                 (or pass --dev-offline <name> in a debug build)"
                    .into(),
            )
        })?,
    };
    accounts.launch_identity(&account.id).await
}

/// Prints install progress to stderr: stage names, then a throttled items/bytes line.
fn progress_printer() -> ProgressSink {
    struct State {
        last: Option<Instant>,
        items: (u64, u64),
    }
    let state = Arc::new(Mutex::new(State {
        last: None,
        items: (0, 0),
    }));
    ProgressSink::new(lodestone_types::JobId(1), move |event| {
        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
        match event.kind {
            ProgressKind::Stage { name } => {
                eprintln!("==> {name}");
                s.last = None;
                s.items = (0, 0);
            }
            ProgressKind::Items { done, total } => s.items = (done, total),
            ProgressKind::Bytes { done, total } => {
                let due = s.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
                let finished = total.is_some_and(|t| done >= t) && s.items.0 >= s.items.1;
                if (due || finished) && s.items.1 > 0 && (s.items.0 > 0 || done > 0) {
                    let mb = |b: u64| b as f64 / 1_048_576.0;
                    let total = total.map(|t| format!("{:.1}", mb(t))).unwrap_or("?".into());
                    eprintln!(
                        "    {}/{} files, {:.1}/{} MiB",
                        s.items.0,
                        s.items.1,
                        mb(done),
                        total
                    );
                    s.last = Some(Instant::now());
                }
            }
            ProgressKind::Message { text } => eprintln!("    {text}"),
            ProgressKind::Warning { text } => eprintln!("    warning: {text}"),
            _ => {}
        }
    })
}

pub async fn launch(args: LaunchArgs) -> Result<ExitCode> {
    let dirs = data_dirs()?;
    let instances = InstanceManager::new(dirs.clone());
    let instance = instances.get(&InstanceId::new(&args.id)).await?;
    if instance.config.loader != Loader::Vanilla {
        return Err(Error::Unsupported(format!(
            "{} instances cannot be launched yet (mod loaders arrive in Phase 2)",
            instance.config.loader
        )));
    }
    let global = instances.load_global().await?;
    let settings = effective_settings(&global, &instance.config.settings);
    let http = HttpClient::new()?;
    let deps = LaunchDeps::new(dirs.clone(), http.clone());

    let identity = identity(&dirs, &http, args.dev_offline.as_deref()).await?;

    eprintln!(
        "==> Resolving {} for {}",
        instance.config.game_version, instance.id
    );
    let mut plan = plan_install(
        &deps.versions(),
        instance.config.game_version.as_str(),
        &instance,
        Platform::current(),
    )
    .await?;
    plan.java_override = settings.java_path.clone();
    eprintln!(
        "    runs as {:?}/{:?} with Java {}{}",
        plan.platform.os,
        plan.platform.arch,
        plan.java.major,
        if plan.platform != Platform::current() {
            " (Rosetta)"
        } else {
            ""
        }
    );

    for lib in &plan.substituted {
        eprintln!("    substituted {lib} (known crash on this platform)");
    }

    if args.dry_run {
        let installed = Installed::assume(&plan, &dirs, Installed::placeholder_java(&plan));
        let launch = build_launch(&installed, &instance, &settings, &identity)?;
        println!("{}", launch.redacted());
        return Ok(ExitCode::SUCCESS);
    }

    let installed = install(&plan, &deps, &progress_printer()).await?;
    eprintln!(
        "    Java {} ({:?}) at {}",
        installed.java.version,
        installed.java.arch,
        installed.java.java.display()
    );
    let launch = build_launch(&installed, &instance, &settings, &identity)?;
    eprintln!("==> Starting: {}", launch.redacted());
    let hooks = Hooks::from_settings(&settings, &instance, &installed.java.java);
    let mut game = spawn(&launch, &hooks).await?;
    if let Err(err) = instances.touch_last_played(&instance.id).await {
        tracing::warn!(%err, "could not record last played time");
    }

    let mut logs = game.logs();
    let deadline = args.timeout.map(|t| tokio::time::Instant::now() + t);
    let sleep = async {
        match deadline {
            Some(d) => tokio::time::sleep_until(d).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(sleep);

    enum Outcome {
        RenderReady(String),
        TimedOut,
        Exited,
    }
    let outcome = loop {
        tokio::select! {
            line = logs.next() => match line {
                Some(line) => {
                    println!("{}", line.display());
                    if args.quit_after_render && is_render_ready(&line) {
                        break Outcome::RenderReady(line.text().to_owned());
                    }
                }
                None => break Outcome::Exited,
            },
            () = &mut sleep => break Outcome::TimedOut,
        }
    };

    match outcome {
        Outcome::RenderReady(text) => {
            eprintln!("==> Render-ready: {text:?}; stopping the game");
            game.kill()?;
            let exit = game.wait().await?;
            eprintln!("    stopped after {:.1}s", exit.duration.as_secs_f64());
            Ok(ExitCode::SUCCESS)
        }
        Outcome::TimedOut => {
            eprintln!("==> Timed out; stopping the game");
            game.kill()?;
            game.wait().await?;
            Ok(ExitCode::FAILURE)
        }
        Outcome::Exited => {
            let exit = game.wait().await?;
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
