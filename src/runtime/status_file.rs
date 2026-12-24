// SPDX-License-Identifier: MPL-2.0

//! A read-only status snapshot for local consumers without ubus.

use super::{Direction, Runtime};
use crate::measurement::{model::MeasurementRole, plan::AppliedState};
use anyhow::{Context, ensure};
use rustix::{
    fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags},
    io::Errno,
};
use serde_json::{Value, json};
use std::{
    fs::{DirBuilder, File},
    io::Write,
    os::{fd::OwnedFd, unix::fs::DirBuilderExt},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::watch, time};

const PERIOD: Duration = Duration::from_secs(1);
const NAME: &str = "status.json";

fn snapshot(
    runtime: &Runtime,
    applied: &AppliedState,
    seq: u64,
    law_interval: Duration,
) -> anyhow::Result<Value> {
    let max_age = law_interval
        .saturating_mul(2)
        .clamp(PERIOD, Duration::from_secs(3));
    let (mode, commands, rates) = ("monitor", [None::<u32>; 2], [None::<u32>; 2]);
    #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
    let (mode, commands, rates, session) = if runtime.dry_run {
        (mode, commands, rates, None)
    } else {
        let status = runtime.platform.control_status()?;
        (
            "control",
            status.commands,
            status.rates.map(Some),
            Some(status.session),
        )
    };
    let traffic = runtime.traffic();
    let now = Instant::now();
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let direction = |dir| {
        let shaper = runtime.shaper(dir)?;
        let observed = traffic.map(|sample| match dir {
            Direction::Download => sample.rx_kbps,
            Direction::Upload => sample.tx_kbps,
        });
        // Rates can stay unchanged across evaluations. Delay reports show the law is still running.
        let delay = shaper
            .delay()
            .latest
            .filter(|d| now.saturating_duration_since(d.reported_at) <= max_age);
        // The writer commits a command only after exact kernel readback.
        let index = match dir {
            Direction::Download => 0,
            Direction::Upload => 1,
        };
        Some(json!({
            "observed_kbps": observed,
            "proposed_kbps": delay.and_then(|_| shaper.rate_kbps()),
            "commanded_kbps": commands[index],
            "verified_kbps": rates[index],
            "excess_delay_ms": delay.map(|d| d.delay_ms),
        }))
    };
    let total = (applied.revision != 0).then(|| {
        applied
            .targets
            .iter()
            .filter(|t| t.assignment.role == MeasurementRole::Active)
            .count()
    });
    let sample = json!({
        "version": 1, "instance": "unravel", "mode": mode, "seq": seq,
        "timestamp_ms": timestamp.as_millis(),
        "sample_age_ms": traffic.map(|t| now.duration_since(t.sampled_at).as_millis()),
        "reflectors_total": total,
        "reflectors_healthy": null,
        "download": direction(Direction::Download),
        "upload": direction(Direction::Upload),
        "reason": null, "last_error": null,
    });
    #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
    if let Some(ids) = session {
        let mut sample = sample;
        // Distinguish a brief missed evaluation from a sustained SQMA outage.
        sample["delay_outage"] = json!(
            seq >= 30
                && [Direction::Download, Direction::Upload]
                    .into_iter()
                    .all(|dir| runtime
                        .shaper(dir)
                        .and_then(|s| s.delay().latest)
                        .is_none_or(|d| now.saturating_duration_since(d.reported_at)
                            >= Duration::from_secs(30)))
        );
        sample["control_session"] = json!(format!("{:08x}{:08x}", ids[0], ids[1]));
        return Ok(sample);
    }
    Ok(sample)
}

#[derive(Debug)]
pub(crate) struct StatusFile {
    dir: OwnedFd,
    owner: (u32, u32),
    applied: watch::Receiver<AppliedState>,
    law_interval: Duration,
}

// The writer and any in-flight publish must both finish before unlinking.
#[derive(Debug)]
pub(crate) struct Publisher {
    file: StatusFile,
    pub(crate) clear: AtomicBool,
}

impl Drop for Publisher {
    fn drop(&mut self) {
        if self.clear.load(Ordering::Acquire)
            && let Err(err) = fs::unlinkat(&self.file.dir, NAME, AtFlags::empty())
            && err != Errno::NOENT
        {
            log::error!("Cannot clear control snapshot: {err}");
        }
    }
}

impl StatusFile {
    const FOLDER: &str = "/var/run/unravel";

    pub(crate) fn open(
        applied: watch::Receiver<AppliedState>,
        law_interval: Duration,
    ) -> anyhow::Result<Self> {
        match DirBuilder::new().mode(0o700).create(Self::FOLDER) {
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        let dir = fs::open(
            Self::FOLDER,
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let file = Self {
            dir,
            owner: (0, 0),
            applied,
            law_interval,
        };
        file.claim()?;
        Ok(file)
    }

    fn claim(&self) -> anyhow::Result<()> {
        fs::flock(&self.dir, FlockOperation::NonBlockingLockExclusive)
            .context("Locking status directory")?;
        // Prevent a previous run's last sample from appearing during startup.
        if self.check_destination()? {
            fs::unlinkat(&self.dir, NAME, AtFlags::empty())?;
        }
        Ok(())
    }

    fn check_destination(&self) -> anyhow::Result<bool> {
        let dir = fs::fstat(&self.dir)?;
        ensure!(
            (dir.st_uid, dir.st_gid) == self.owner && dir.st_mode & 0o022 == 0,
            "Unsafe status directory ownership or permissions"
        );
        match fs::statat(&self.dir, NAME, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => Ok(false),
            Err(err) => Err(err.into()),
            Ok(stat) => {
                ensure!(self.private_file(&stat), "Unsafe status file");
                Ok(true)
            }
        }
    }

    fn private_file(&self, stat: &fs::Stat) -> bool {
        (stat.st_uid, stat.st_gid) == self.owner
            && stat.st_nlink == 1
            && FileType::from_raw_mode(stat.st_mode).is_file()
            && stat.st_mode & 0o7777 == 0o600
    }

    fn publish(&self, bytes: &[u8]) -> anyhow::Result<()> {
        ensure!(bytes.len() <= 16 * 1024, "Status exceeds 16 KiB");
        self.check_destination()?;
        let tmp = format!(".status.{:016x}", fastrand::u64(..));
        let mut file = File::from(fs::openat(
            &self.dir,
            &tmp,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let result = (|| {
            ensure!(
                self.private_file(&fs::fstat(&file)?),
                "Unsafe temporary status file"
            );
            file.write_all(bytes)?;
            fs::renameat(&self.dir, &tmp, &self.dir, NAME)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&self.dir, &tmp, AtFlags::empty());
        }
        result
    }

    pub(crate) async fn run(self, runtime: Arc<Runtime>) -> anyhow::Result<()> {
        let mut publisher = Arc::new(Publisher {
            file: self,
            clear: AtomicBool::new(runtime.native_control()),
        });
        #[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
        if runtime.native_control() {
            runtime.platform.attach_publisher(Arc::clone(&publisher))?;
        }
        let mut ticker = time::interval(PERIOD);
        ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut seq = 0;
        loop {
            ticker.tick().await;
            let sample = snapshot(
                &runtime,
                &publisher.file.applied.borrow(),
                seq,
                publisher.file.law_interval,
            )?;
            let bytes = serde_json::to_vec(&sample)?;
            // Only one write in flight. Aborting the worker never waits on disk
            // or leaves the runtime's metrics sender in the blocking pool.
            publisher = tokio::task::spawn_blocking(move || {
                publisher.file.publish(&bytes).map(|()| publisher)
            })
            .await??;
            seq += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        metrics::MetricsSender,
        platform::{Platform, ShaperTarget},
        runtime::{Shaper, Shapers, TrafficRates},
    };
    use std::{
        fs as disk,
        io::Read,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };

    #[test]
    fn monitor_distinguishes_samples_proposals_and_unknowns() {
        let shaper = Shaper {
            target: ShaperTarget {
                direction: Direction::Upload,
                interface: "private0".into(),
                pipe: None,
            },
            min_kbps: 1000.0,
            base_kbps: 8000.0,
            max_kbps: None,
            wire_packet_bytes: None,
            rate: watch::channel(Some(4200.0)).0,
            delay: watch::channel(Default::default()).0,
        };
        let sample = TrafficRates {
            sampled_at: Instant::now() - Duration::from_millis(3500),
            _generation: 1,
            rx_kbps: 77.0,
            tx_kbps: 28.5,
        };
        let runtime = Runtime::new(
            Arc::new(Platform::default()),
            Shapers {
                traffic_interface: "private0".into(),
                download: None,
                upload: Some(shaper),
            },
            true,
            PERIOD,
            watch::channel(Some(sample)).0,
            MetricsSender::disabled(),
        );
        let state = AppliedState::default();
        let tick = Duration::from_secs(1);
        let startup = snapshot(&runtime, &state, 9, tick).unwrap();
        assert!(startup["upload"]["proposed_kbps"].is_null());

        runtime.report_delay(Direction::Upload, -2.1, None).unwrap();
        let delay = &runtime.shaper(Direction::Upload).unwrap().delay;
        let age_report = |age| {
            delay.send_modify(|d| d.latest.as_mut().unwrap().reported_at = Instant::now() - age);
        };
        age_report(Duration::from_millis(1250));
        let unix_ms = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis()
        };
        let before = unix_ms();
        let age = sample.sampled_at.elapsed().as_millis();
        let value = snapshot(&runtime, &state, 10, tick).unwrap();
        let elapsed = sample.sampled_at.elapsed().as_millis();
        assert!(
            (before..=unix_ms()).contains(&u128::from(value["timestamp_ms"].as_u64().unwrap()))
        );
        assert!((age..=elapsed).contains(&u128::from(value["sample_age_ms"].as_u64().unwrap())));
        assert_eq!(
            value,
            json!({
                "version": 1, "instance": "unravel", "mode": "monitor", "seq": 10,
                "timestamp_ms": value["timestamp_ms"], "sample_age_ms": value["sample_age_ms"],
                "reflectors_healthy": null, "reflectors_total": null,
                "download": null, "upload": {
                    "observed_kbps": 28.5, "proposed_kbps": 4200.0,
                    "commanded_kbps": null, "verified_kbps": null, "excess_delay_ms": -2.1
                }, "reason": null, "last_error": null
            })
        );

        runtime.traffic_tx.send_replace(None);
        let missing = snapshot(&runtime, &state, 11, tick).unwrap();
        assert!(missing["sample_age_ms"].is_null());
        assert!(missing["upload"]["observed_kbps"].is_null());
        assert_eq!(missing["upload"]["excess_delay_ms"], -2.1);
        assert_eq!(missing["upload"]["proposed_kbps"], 4200.0);

        runtime.traffic_tx.send_replace(Some(TrafficRates {
            sampled_at: Instant::now(),
            ..sample
        }));
        age_report(Duration::from_millis(2250));
        let stale = snapshot(&runtime, &state, 12, tick).unwrap();
        assert_eq!(stale["upload"]["observed_kbps"], 28.5);
        assert!(stale["upload"]["excess_delay_ms"].is_null());
        assert!(stale["upload"]["proposed_kbps"].is_null());

        age_report(Duration::from_millis(3100));
        let slow = snapshot(&runtime, &state, 13, Duration::MAX).unwrap();
        assert!(slow["upload"]["proposed_kbps"].is_null());
        assert!(slow["upload"]["excess_delay_ms"].is_null());
    }

    #[test]
    fn private_replacement_rejects_links_and_competing_writers() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join(format!("unravel-{:016x}", fastrand::u64(..)));
        DirBuilder::new().mode(0o700).create(&path)?;
        let meta = path.metadata()?;
        let writer = || StatusFile {
            dir: File::open(&path).unwrap().into(),
            owner: (meta.uid(), meta.gid()),
            applied: watch::channel(AppliedState::default()).1,
            law_interval: PERIOD,
        };
        let file = writer();
        file.claim()?;
        let dest = path.join(NAME);
        file.publish(b"old")?;
        assert!(writer().claim().is_err());
        let mut old = File::open(&dest)?;
        file.publish(b"new")?;
        let mut bytes = Vec::new();
        old.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"old");
        assert_eq!(disk::read(&dest)?, b"new");
        assert_eq!(dest.metadata()?.mode() & 0o7777, 0o600);

        drop(file);
        assert!(dest.exists());
        let file = writer();
        file.claim()?;
        assert!(!dest.try_exists()?);
        file.publish(b"new")?;
        disk::set_permissions(&dest, disk::Permissions::from_mode(0o644))?;
        assert!(file.publish(b"oops").is_err());
        drop(file);
        assert!(writer().claim().is_err());
        assert_eq!(disk::read(&dest)?, b"new");
        assert_eq!(dest.metadata()?.mode() & 0o7777, 0o644);

        disk::remove_file(&dest)?;
        let file = writer();
        file.claim()?;
        file.publish(b"new")?;
        let other = path.join("other");
        disk::hard_link(&dest, &other)?;
        assert!(file.publish(b"oops").is_err());
        disk::remove_file(&dest)?;
        symlink(&other, &dest)?;
        assert!(file.publish(b"oops").is_err());
        assert!(dest.is_symlink());
        assert_eq!(disk::read(&other)?, b"new");
        disk::remove_file(&dest)?;
        disk::set_permissions(&path, disk::Permissions::from_mode(0o770))?;
        assert!(file.publish(b"oops").is_err());
        disk::remove_dir_all(&path)?;
        Ok(())
    }
}
