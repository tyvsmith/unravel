// SPDX-FileCopyrightText: 2022-Present Charles Corrigan mailto:chas-iot@runegate.org (github @chas-iot)
// SPDX-FileCopyrightText: 2022-Present Daniel Lakeland mailto:dlakelan@street-artists.org (github @dlakelan)
// SPDX-FileCopyrightText: 2022-Present Mark Baker mailto:mark@vpost.net (github @Fail-Safe)
// SPDX-FileCopyrightText: 2022-Present Nils Andreas Svee mailto:contact@lochnair.net (github @Lochnair)
//
// SPDX-License-Identifier: MPL-2.0

use crate::diagnostics::{self, CsvWriter};
use crate::error::ChannelClosed;
use crate::law::{self, Law, LawContext, LawStore};
use crate::measurement::{
    engine::MeasurementEngine,
    plan::{AppliedState, MeasurementPlan},
};
use crate::metrics::{Metric, Metrics, MetricsSender};
use crate::platform::{Platform, PlatformOps};
use crate::reflector_manager::{self, ReflectorManager};
use crate::runtime::{Direction, Runtime, Shapers, status_file::StatusFile};
use crate::settings::Settings;
use ::log::{error, info};
use anyhow::Context;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::time::Duration;
use tokio::{
    sync::{broadcast, mpsc, watch},
    task::{JoinError, JoinSet},
};

const SINK_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
type TaskResult = (&'static str, anyhow::Result<()>);

struct PreparedWorkers {
    engine: MeasurementEngine,
    engine_done: watch::Sender<bool>,
    manager: ReflectorManager,
    law: Box<dyn Law>,
    law_ctx: LawContext,
    status_file: Option<StatusFile>,
    #[cfg(all(feature = "ubus", unix))]
    status: Option<crate::status::Status>,
}

pub(crate) struct App {
    runtime: Arc<Runtime>,
    prepared: PreparedWorkers,
    exporter: Option<Metrics>,
    csv_writer: Option<CsvWriter>,
    metrics: MetricsSender,
    dry_run: bool,
    measurement_stop: watch::Sender<bool>,
    measurement_done: watch::Receiver<bool>,
}

/// Configuration shared by daemon startup and the configuration-only CLI check.
pub(crate) struct ValidatedConfig<'a> {
    instance: &'a str,
    settings: Settings,
    inventory: Vec<crate::measurement::model::MeasurementTarget>,
    law: Box<dyn Law>,
    cadence: law::Cadence,
    records: Option<mpsc::Receiver<diagnostics::DiagnosticRecord>>,
}

impl<'a> ValidatedConfig<'a> {
    pub(crate) fn new(mut settings: Settings, instance: &'a str) -> anyhow::Result<Self> {
        settings.validate()?;
        if settings.output.status_file {
            anyhow::ensure!(
                settings.dry_run || Platform::SKIP_RATE_OPERATIONS,
                "output.status_file requires monitoring mode or FreeBSD"
            );
            anyhow::ensure!(
                instance == "unravel",
                "output.status_file requires instance unravel"
            );
        }
        // Move the inventory out so settings copies do not carry the pool.
        let inventory =
            reflector_manager::inventory::build(std::mem::take(&mut settings.reflectors.entries))?;

        // The law is built first: it decides the probing and sampling cadence
        // the rest of the pipeline runs at. Its configuration is checked here,
        // before the CSV files of the previous run are replaced.
        let (diagnostics, records) = (!settings.output.suppress_statistics)
            .then(diagnostics::channel)
            .unzip();
        let law = law::build(&settings, diagnostics)?;
        // A law that kept no sender writes no statistics.
        let records = records.filter(|records| !records.is_closed());
        let cadence = law.cadence();
        #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
        if settings.network.dummynet_control && !settings.dry_run {
            anyhow::ensure!(
                cadence.traffic <= Duration::from_millis(500),
                "active traffic interval exceeds 500 ms"
            );
        }
        // Both periods drive timers that panic on a zero or unrepresentable
        // interval, so a law returning one is rejected here.
        for (name, period) in [("probe", cadence.probe), ("traffic", cadence.traffic)] {
            anyhow::ensure!(
                !period.is_zero() && std::time::Instant::now().checked_add(period).is_some(),
                "Law {:?} requested an unusable {name} period: {period:?}",
                settings.law.name.as_str(),
            );
        }
        Ok(Self {
            instance,
            settings,
            inventory,
            law,
            cadence,
            records,
        })
    }
}

impl App {
    pub(crate) async fn prepare(config: ValidatedConfig<'_>) -> anyhow::Result<Self> {
        let ValidatedConfig {
            instance,
            settings,
            inventory,
            law,
            cadence,
            records,
        } = config;
        let dry_run = settings.dry_run
            || (Platform::SKIP_RATE_OPERATIONS && !settings.network.dummynet_control);
        if dry_run {
            info!("Monitoring mode active. Shaper rates are simulated.");
        }

        let platform = Arc::new(Platform::default());
        #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
        if !dry_run {
            platform.arm(&settings.network)?;
        }
        let shapers = Shapers::discover(&platform, &settings.network).await?;

        let (applied_tx, applied_rx) = watch::channel(AppliedState::default());
        let status_file = settings
            .output
            .status_file
            .then(|| {
                let mut interval = cadence.probe.max(cadence.traffic);
                if settings.law.name == law::LawKind::Sqma {
                    // SQMA can evaluate less often than it samples.
                    interval = interval.max(Duration::from_secs_f64(
                        settings.law.sqma.min_change_interval,
                    ));
                }
                StatusFile::open(applied_rx.clone(), interval)
            })
            .transpose()
            .context("Preparing status file")?;
        let folder = Path::new(settings.output.folder.trim()).join(instance);
        let store = LawStore::new(&folder, law.name())?;
        let csv_writer = match records {
            Some(records) => {
                tokio::fs::create_dir_all(&folder)
                    .await
                    .with_context(|| format!("Creating output folder {}", folder.display()))?;
                Some(CsvWriter::open(&folder, records).await?)
            }
            None => None,
        };

        let (plan_tx, plan_rx) = watch::channel(MeasurementPlan {
            revision: 0,
            active_interval: cadence.probe,
            assignments: Vec::new(),
        });
        let (measurement_stop, stop_rx) = watch::channel(false);
        let (engine_done, measurement_done) = watch::channel(false);
        let (measurement_tx, measurement_rx) = broadcast::channel(256);
        let manager_measurements = measurement_tx.subscribe();
        #[cfg(all(feature = "ubus", unix))]
        let status_measurements = measurement_tx.subscribe();
        let (traffic_tx, traffic_rx) = watch::channel(None);

        let (metrics, exporter) = if settings.observability.enabled {
            let dropped = Arc::new(AtomicU32::new(0));
            let (tx, rx) = mpsc::channel(1000);
            let exporter = Metrics::new(
                settings.clone(),
                instance,
                law.name(),
                rx,
                Arc::clone(&dropped),
            )
            .await?;
            (
                MetricsSender::new(tx, dropped, &settings.observability),
                Some(exporter),
            )
        } else {
            (MetricsSender::disabled(), None)
        };

        let runtime = Arc::new(Runtime::new(
            platform,
            shapers,
            dry_run,
            cadence.traffic,
            traffic_tx,
            metrics.clone(),
        ));

        let engine = MeasurementEngine::new(
            &settings.network,
            plan_rx,
            applied_tx,
            measurement_tx,
            stop_rx,
            runtime.clock_steps(),
            metrics.clone(),
        )?;

        let law_ctx = LawContext::new(
            measurement_rx,
            metrics.clone(),
            Arc::clone(&runtime),
            applied_rx.clone(),
            traffic_rx,
            settings.reflectors.num_reflectors as usize,
            store,
        );
        #[cfg(all(feature = "ubus", unix))]
        let status = crate::status::Status::new(
            Arc::clone(&runtime),
            applied_rx.clone(),
            status_measurements,
            instance,
            settings.law.name.as_str(),
            dry_run,
        );
        let manager = ReflectorManager::new(
            inventory,
            &settings.reflectors,
            cadence.probe,
            plan_tx,
            applied_rx,
            manager_measurements,
            metrics.clone(),
        )?;

        Ok(Self {
            runtime,
            prepared: PreparedWorkers {
                engine,
                engine_done,
                manager,
                law,
                law_ctx,
                status_file,
                #[cfg(all(feature = "ubus", unix))]
                status,
            },
            exporter,
            csv_writer,
            metrics,
            dry_run,
            measurement_stop,
            measurement_done,
        })
    }

    pub(crate) async fn run(self) -> anyhow::Result<()> {
        // Register both handlers eagerly: ctrl_c() alone registers only when polled.
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

        let Self {
            runtime,
            prepared,
            exporter,
            csv_writer,
            metrics,
            dry_run,
            measurement_stop,
            mut measurement_done,
        } = self;
        let mut workers = JoinSet::new();
        let mut sinks = JoinSet::new();
        if let Some(exporter) = exporter {
            sinks.spawn(async move { ("metrics exporter", exporter.run().await) });
        }
        if let Some(writer) = csv_writer {
            sinks.spawn(async move { ("CSV diagnostics", writer.run().await) });
        }
        let starting = Metric::event("starting", "", None);
        metrics.send(if dry_run {
            starting.tag("dry_run", "true")
        } else {
            starting
        });

        let mut restore_required = false;
        let result = tokio::select! {
            biased;
            signal = sigint.recv() => signal.context("SIGINT stream closed").map(|_| {
                #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
                if !dry_run {
                    eprintln!("Native CAKE signal INT");
                }
            }),
            signal = sigterm.recv() => signal.context("SIGTERM stream closed").map(|_| {
                #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
                if !dry_run {
                    eprintln!("Native CAKE signal TERM");
                }
            }),
            _ = async {
                #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
                runtime.platform.write_failed.notified().await;
                #[cfg(not(all(target_os = "freebsd", feature = "dummynet-control")))]
                std::future::pending::<()>().await;
            } => Err(anyhow::anyhow!("Native rate control stopped after writer error")),
            result = async {
                restore_required = !Platform::SKIP_RATE_OPERATIONS;
                for direction in [Direction::Download, Direction::Upload] {
                    let Some(shaper) = runtime.shaper(direction) else {
                        continue;
                    };
                    let rate = shaper.min_kbps;
                    info!("Requesting minimum {direction:?} shaper rate: {rate}");
                    runtime
                        .set_rate(direction, rate)
                        .await
                        .with_context(|| format!("Initializing {direction:?} shaping"))?;
                }
                info!("Sleeping for 2 seconds to give the shaper a chance to control existing bloat");
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                    completed = sinks.join_next(), if !sinks.is_empty() => {
                        return unexpected_completion(completed);
                    }
                }
                #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
                if !dry_run {
                    runtime.platform.begin_law()?;
                }
                prepared.start(Arc::clone(&runtime), &mut workers);
                tokio::select! {
                    completed = workers.join_next() => unexpected_completion(completed),
                    completed = sinks.join_next(), if !sinks.is_empty() => unexpected_completion(completed),
                }
            } => result,
        };
        #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
        if !dry_run {
            runtime.platform.stop_law();
        }
        measurement_stop.send_replace(true);
        // Allow the single measurement task to close its live sessions.
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            measurement_done.wait_for(|done| *done),
        )
        .await;
        let cleanup = shutdown(
            runtime,
            workers,
            sinks,
            metrics,
            restore_required || (cfg!(target_os = "freebsd") && !dry_run),
            result.is_ok(),
        )
        .await;
        match (result, cleanup) {
            (Err(primary), Err(cleanup)) => {
                Err(primary.context(format!("Shutdown also failed: {cleanup:#}")))
            }
            (Err(primary), Ok(())) => Err(primary),
            (Ok(()), cleanup) => cleanup,
        }
    }
}

impl PreparedWorkers {
    fn start(self, runtime: Arc<Runtime>, workers: &mut JoinSet<TaskResult>) {
        let PreparedWorkers {
            engine,
            engine_done,
            manager,
            law,
            law_ctx,
            status_file,
            #[cfg(all(feature = "ubus", unix))]
            status,
        } = self;
        if let Some(file) = status_file {
            let runtime = Arc::clone(&runtime);
            workers.spawn(async move { ("status file", file.run(runtime).await) });
        }
        #[cfg(all(feature = "ubus", unix))]
        if let Some(status) = status {
            workers.spawn(async move { ("ubus status", status.run().await) });
        }
        workers.spawn(async move { ("runtime sampler", runtime.run().await) });
        workers.spawn(async move {
            let result = engine.run().await;
            engine_done.send_replace(true);
            ("measurement engine", result)
        });
        workers.spawn(async move { ("control law", law.run(law_ctx).await) });
        workers.spawn(async move { ("reflector manager", manager.run().await) });
    }
}

async fn shutdown(
    runtime: Arc<Runtime>,
    mut workers: JoinSet<TaskResult>,
    mut sinks: JoinSet<TaskResult>,
    metrics: MetricsSender,
    restore_required: bool,
    signal_teardown: bool,
) -> anyhow::Result<()> {
    let mut failures = Vec::new();
    workers.abort_all();
    while let Some(completed) = workers.join_next().await {
        if let Err(error) = shutdown_completion(completed, signal_teardown) {
            error!("Worker shutdown failed: {error:#}");
            failures.push(format!("{error:#}"));
        }
    }

    if restore_required {
        info!("Restoring shapers to configured base rates");
        if let Err(error) = runtime.restore_shaper().await {
            failures.push(format!("Restoring shapers: {error:#}"));
        }
    }

    let reason = if signal_teardown { "signal" } else { "error" };
    metrics.send(Metric::event("stopping", reason, None));
    // The exporter stops once every sender is gone. The workers' senders went
    // with their tasks; the runtime's goes with the last Arc, held here.
    drop(metrics);
    drop(runtime);
    let drained = tokio::time::timeout(SINK_DRAIN_TIMEOUT, async {
        while let Some(completed) = sinks.join_next().await {
            if let Err(error) = shutdown_completion(completed, false) {
                error!("Output shutdown failed: {error:#}");
                failures.push(format!("{error:#}"));
            }
        }
    })
    .await;
    if drained.is_err() {
        error!("Output sinks did not drain within {SINK_DRAIN_TIMEOUT:?}; aborting");
        failures.push(format!(
            "Output sinks did not drain within {SINK_DRAIN_TIMEOUT:?}"
        ));
        sinks.abort_all();
        while let Some(completed) = sinks.join_next().await {
            if let Err(error) = shutdown_completion(completed, false) {
                failures.push(format!("{error:#}"));
            }
        }
    }
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
    Ok(())
}

fn unexpected_completion(completed: Option<Result<TaskResult, JoinError>>) -> anyhow::Result<()> {
    match completed {
        Some(Ok((name, result))) => {
            result.with_context(|| format!("{name} failed"))?;
            anyhow::bail!("{name} exited unexpectedly");
        }
        Some(Err(error)) => Err(error).context("Supervised task failed"),
        None => anyhow::bail!("No supervised tasks remaining"),
    }
}

fn shutdown_completion(
    completed: Result<TaskResult, JoinError>,
    signal_teardown: bool,
) -> anyhow::Result<()> {
    match completed {
        Ok((_, Err(error)))
            if signal_teardown && error.chain().any(|cause| cause.is::<ChannelClosed>()) =>
        {
            Ok(())
        }
        Ok((name, result)) => result.with_context(|| format!("{name} failed")),
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error).context("Joining task during shutdown"),
    }
}
