// SPDX-FileCopyrightText: 2026-Present Nils Andreas Svee mailto:contact@lochnair.net (github @Lochnair)
//
// SPDX-License-Identifier: MPL-2.0

pub(crate) mod status_file;

// Keep the writer watchdog independent of the control law’s cadence.
pub(crate) const MAX_SAMPLE_AGE: Duration = Duration::from_secs(1);

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use log::{error, warn};
use tokio::{sync::watch, time};

use crate::{
    metrics::{Metric, MetricsSender},
    platform::{InterfaceStats, Platform, PlatformOps, ShaperTarget},
    settings::NetworkSettings,
    time::{CLOCK_SAMPLE_INTERVAL, ClockStep, ClockTracker},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Download,
    Upload,
}

impl Direction {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Direction::Download => "download",
            Direction::Upload => "upload",
        }
    }
}

pub(crate) struct Shapers {
    traffic_interface: String,
    download: Option<Shaper>,
    upload: Option<Shaper>,
}

impl Shapers {
    pub(crate) async fn discover(
        platform: &Platform,
        network: &NetworkSettings,
    ) -> anyhow::Result<Self> {
        let traffic_interface = network
            .traffic_interface()
            .ok_or_else(|| anyhow::anyhow!("At least one shaping interface must be configured"))?
            .to_owned();
        Ok(Self {
            traffic_interface,
            download: Shaper::discover(platform, network, Direction::Download).await?,
            upload: Shaper::discover(platform, network, Direction::Upload).await?,
        })
    }
}

pub(crate) struct Shaper {
    target: ShaperTarget,

    pub(crate) base_kbps: f64,
    pub(crate) min_kbps: f64,
    pub(crate) max_kbps: Option<f64>,
    /// The largest packet on the wire, read from the interface and its CAKE
    /// qdisc at startup. `None` where the platform can't tell.
    #[cfg_attr(not(feature = "lua"), allow(dead_code))]
    pub(crate) wire_packet_bytes: Option<u32>,
    /// The last rate set, simulated in dry run.
    rate: watch::Sender<Option<f64>>,
    /// The law's delay reports.
    delay: watch::Sender<DelayReports>,
}

/// What a law last saw as delay for one direction: milliseconds above its
/// baseline, and the threshold it reacts to, if it has a single one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DelaySignal {
    pub(crate) reported_at: Instant,
    pub(crate) delay_ms: f64,
    pub(crate) threshold_ms: Option<f64>,
}

/// Every delay report a law has made for one direction. The running totals
/// let a reader that looks only now and then average all the reports since it
/// last looked, not just the ones it happened to see.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(not(all(feature = "ubus", unix)), allow(dead_code))]
pub(crate) struct DelayReports {
    pub(crate) latest: Option<DelaySignal>,
    pub(crate) total_ms: f64,
    pub(crate) count: u64,
}

impl ShaperTarget {
    pub(crate) fn resolve(network: &NetworkSettings, direction: Direction) -> Option<Self> {
        let (interface, pipe) = match direction {
            Direction::Download => (network.download_interface()?, network.download_pipe),
            Direction::Upload => (network.upload_interface()?, network.upload_pipe),
        };
        Some(Self {
            direction,
            interface: interface.to_owned(),
            pipe,
        })
    }
}

impl Shaper {
    async fn discover(
        platform: &Platform,
        network: &NetworkSettings,
        direction: Direction,
    ) -> anyhow::Result<Option<Self>> {
        let Some(target) = ShaperTarget::resolve(network, direction) else {
            return Ok(None);
        };
        let (base_kbps, min_kbps, max_kbps) = match direction {
            Direction::Download => (
                network.download_base_kbits,
                network.download_min_kbits(),
                network.download_max_kbits(),
            ),
            Direction::Upload => (
                network.upload_base_kbits,
                network.upload_min_kbits(),
                network.upload_max_kbits(),
            ),
        };
        #[cfg(target_os = "freebsd")]
        let device = &target;
        #[cfg(not(target_os = "freebsd"))]
        let device = target.interface.as_str();
        platform.validate_shaper(device).await?;
        let wire_packet_bytes = platform
            .wire_packet_bytes(device)
            .await
            .unwrap_or_else(|error| {
                warn!(
                    "Couldn't read the wire packet size of {}: {error}",
                    target.interface
                );
                None
            });
        Ok(Some(Self {
            target,
            base_kbps,
            min_kbps,
            max_kbps,
            wire_packet_bytes,
            rate: watch::channel(None).0,
            delay: watch::channel(DelayReports::default()).0,
        }))
    }

    #[cfg_attr(not(all(feature = "ubus", unix)), allow(dead_code))]
    pub(crate) fn interface(&self) -> &str {
        &self.target.interface
    }

    /// The rate last set, simulated in dry run, if any has been.
    pub(crate) fn rate_kbps(&self) -> Option<f64> {
        *self.rate.borrow()
    }

    /// The law's delay reports so far.
    pub(crate) fn delay(&self) -> DelayReports {
        *self.delay.borrow()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TrafficRates {
    pub sampled_at: Instant,
    pub _generation: u16,
    pub rx_kbps: f64,
    pub tx_kbps: f64,
}

pub struct Runtime {
    pub(crate) platform: Arc<Platform>,

    sample_interval: Duration,
    traffic_tx: watch::Sender<Option<TrafficRates>>,
    clock_steps_tx: watch::Sender<Option<ClockStep>>,

    shapers: Shapers,
    dry_run: bool,
    metrics: MetricsSender,
}

impl Runtime {
    pub(super) fn new(
        platform: Arc<Platform>,
        shapers: Shapers,
        dry_run: bool,
        sample_interval: Duration,
        traffic_tx: watch::Sender<Option<TrafficRates>>,
        metrics: MetricsSender,
    ) -> Self {
        Runtime {
            sample_interval,
            traffic_tx,
            clock_steps_tx: watch::channel(None).0,
            shapers,
            platform,
            metrics,
            dry_run,
        }
    }

    pub(crate) fn native_control(&self) -> bool {
        Platform::MONITOR_BY_DEFAULT && !self.dry_run
    }

    pub(super) async fn run(self: Arc<Self>) -> anyhow::Result<()> {
        let mut generation = 0u16;
        let mut clock = ClockTracker::default();
        clock.sample();
        let mut clock_ticker = time::interval(CLOCK_SAMPLE_INTERVAL);
        clock_ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

        let mut previous = self
            .platform
            .read_stats(&self.shapers.traffic_interface)
            .await
            .ok()
            .map(|stats| (Instant::now(), stats));

        if self.native_control() && previous.is_none() {
            self.platform.stop_law();
            anyhow::bail!("initial traffic counters unavailable");
        }

        let mut ticker = time::interval_at(
            time::Instant::now() + self.sample_interval,
            self.sample_interval,
        );

        ticker.set_missed_tick_behavior(time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = clock_ticker.tick() => {
                    if let Some(step) = clock.sample() {
                        warn!("Local clock stepped by {:.3} seconds", step.delta_secs);
                        if self.native_control() {
                            self.platform.stop_law();
                            anyhow::bail!("clock discontinuity during control");
                        }
                        self.clock_steps_tx.send_replace(Some(step));
                    }
                }
                _ = ticker.tick() => {
                    self.sample_traffic(&mut previous, &mut generation).await;
                    if self.native_control() && self.traffic().is_none() {
                        anyhow::bail!("traffic sample invalid during control");
                    }
                },
            }
        }
    }

    pub(crate) fn clock_steps(&self) -> watch::Receiver<Option<ClockStep>> {
        let mut receiver = self.clock_steps_tx.subscribe();
        // A late subscriber must also handle an already-detected discontinuity.
        if receiver.borrow().is_some() {
            receiver.mark_changed();
        }
        receiver
    }

    pub async fn restore_shaper(&self) -> anyhow::Result<()> {
        #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
        if self.native_control() {
            return self.platform.restore_base();
        }
        let mut failures = Vec::new();
        for direction in [Direction::Download, Direction::Upload] {
            let Some(shaper) = self.shaper(direction) else {
                continue;
            };

            if let Err(e) = self.set_rate(direction, shaper.base_kbps).await {
                error!("Unable to restore shaper for {direction:?}: {e:?}");
                failures.push(format!("{direction:?}: {e:#}"));
            }
        }

        anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    }

    fn invalidate_traffic(&self) {
        if self.native_control() {
            self.platform.stop_law();
        }
        self.traffic_tx.send_replace(None);
    }

    async fn sample_traffic(
        &self,
        previous: &mut Option<(Instant, InterfaceStats)>,
        generation: &mut u16,
    ) {
        let stats = match self
            .platform
            .read_stats(&self.shapers.traffic_interface)
            .await
        {
            Ok(stats) => stats,
            Err(err) => {
                log::warn!("Failed to read interface statistics: {err}");

                if previous.take().is_some() {
                    *generation = generation.wrapping_add(1);
                }

                self.invalidate_traffic();
                return;
            }
        };

        let now = Instant::now();

        let Some((last_at, last_stats)) = previous.replace((now, stats)) else {
            self.invalidate_traffic();
            return;
        };

        if stats.rx_bytes < last_stats.rx_bytes || stats.tx_bytes < last_stats.tx_bytes {
            *generation = generation.wrapping_add(1);
            self.invalidate_traffic();
            return;
        }

        let elapsed = now.duration_since(last_at).as_secs_f64();

        if elapsed <= 0.0 || (self.native_control() && elapsed > MAX_SAMPLE_AGE.as_secs_f64()) {
            self.invalidate_traffic();
            return;
        }

        const KBITS_PER_BYTE: f64 = 8.0 / 1_000.0;

        let rates = TrafficRates {
            sampled_at: now,
            _generation: *generation,
            rx_kbps: (stats.rx_bytes - last_stats.rx_bytes) as f64 * KBITS_PER_BYTE / elapsed,
            tx_kbps: (stats.tx_bytes - last_stats.tx_bytes) as f64 * KBITS_PER_BYTE / elapsed,
        };

        self.traffic_tx.send_replace(Some(rates));

        for (direction, traffic_kbps) in [
            (Direction::Download, rates.rx_kbps),
            (Direction::Upload, rates.tx_kbps),
        ] {
            self.metrics.send(Metric::traffic(direction, traffic_kbps));
        }
    }

    /// The latest traffic sample, if the last one succeeded.
    pub(crate) fn traffic(&self) -> Option<TrafficRates> {
        *self.traffic_tx.borrow()
    }

    /// Every traffic sample, `None` after a failed one.
    #[cfg_attr(not(all(feature = "ubus", unix)), allow(dead_code))]
    pub(crate) fn traffic_updates(&self) -> watch::Receiver<Option<TrafficRates>> {
        self.traffic_tx.subscribe()
    }

    pub(crate) fn shaper(&self, direction: Direction) -> Option<&Shaper> {
        match direction {
            Direction::Download => self.shapers.download.as_ref(),
            Direction::Upload => self.shapers.upload.as_ref(),
        }
    }

    /// Publishes the law's delay signal for `direction`. Only status readers
    /// see it; it changes nothing about shaping.
    pub(crate) fn report_delay(
        &self,
        direction: Direction,
        delay_ms: f64,
        threshold_ms: Option<f64>,
    ) -> anyhow::Result<()> {
        let shaper = self
            .shaper(direction)
            .ok_or_else(|| anyhow::anyhow!("No shaper configured for {direction:?}"))?;
        anyhow::ensure!(delay_ms.is_finite(), "Invalid delay: {delay_ms}");
        anyhow::ensure!(
            threshold_ms.is_none_or(f64::is_finite),
            "Invalid delay threshold: {threshold_ms:?}"
        );
        shaper.delay.send_modify(|reports| {
            reports.latest = Some(DelaySignal {
                reported_at: Instant::now(),
                delay_ms,
                threshold_ms,
            });
            reports.total_ms += delay_ms;
            reports.count += 1;
        });
        Ok(())
    }

    pub(super) async fn set_rate(
        &self,
        direction: Direction,
        rate_kbps: f64,
    ) -> anyhow::Result<()> {
        let shaper = self
            .shaper(direction)
            .ok_or_else(|| anyhow::anyhow!("No shaper configured for {direction:?}"))?;

        anyhow::ensure!(
            rate_kbps.is_finite() && rate_kbps >= 0.0,
            "Invalid requested shaper rate: {rate_kbps}"
        );

        let mut rate_kbps = rate_kbps;
        if let Some(max_kbps) = shaper.max_kbps
            && rate_kbps > max_kbps
        {
            warn!(
                "Law requested {direction:?} rate above configured maximum: \
                 {rate_kbps} > {max_kbps} kbps, using the maximum"
            );
            rate_kbps = max_kbps;
        }

        if rate_kbps < shaper.min_kbps {
            warn!(
                "Law requested {direction:?} rate below configured minimum: \
                 {rate_kbps} < {} kbps{}",
                shaper.min_kbps,
                if self.native_control() {
                    ", using the minimum"
                } else {
                    ""
                }
            );
            if self.native_control() {
                rate_kbps = shaper.min_kbps;
            }
        }

        #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
        if self.native_control()
            && !self.platform.set_control_rate(
                &shaper.target,
                rate_kbps,
                self.traffic().map(|r| r.sampled_at),
            )?
        {
            return Ok(());
        }
        #[cfg(not(target_os = "freebsd"))]
        self.platform
            .set_rate(shaper.interface(), rate_kbps.round() as u64, self.dry_run)
            .await?;
        shaper.rate.send_replace(Some(rate_kbps));
        self.metrics.send(Metric::rate(direction, rate_kbps));

        Ok(())
    }
}

#[cfg(all(test, target_os = "freebsd"))]
#[tokio::test]
async fn freebsd_simulates_without_calling_the_unsupported_setter() {
    let network: NetworkSettings = serde_json::from_str(
        r#"{
        "download_interface":"wan0","upload_interface":"none","download_base_kbits":50000
    }"#,
    )
    .unwrap();
    let platform = Arc::new(Platform::default());
    for dry_run in [false, true] {
        let shapers = Shapers::discover(&platform, &network).await.unwrap();
        let runtime = Runtime::new(
            platform.clone(),
            shapers,
            dry_run,
            Duration::from_secs(1),
            watch::channel(None).0,
            MetricsSender::disabled(),
        );
        assert!(runtime.shaper(Direction::Upload).is_none());
        let result = runtime.set_rate(Direction::Download, 25000.0).await;
        if cfg!(feature = "dummynet-control") && !dry_run {
            assert!(result.is_err(), "an unarmed writer must reject control");
            continue;
        }
        result.unwrap();
        assert_eq!(
            runtime.shaper(Direction::Download).unwrap().rate_kbps(),
            Some(25000.0)
        );
    }
}
