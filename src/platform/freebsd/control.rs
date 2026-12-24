// SPDX-License-Identifier: MPL-2.0
//! Experimental CAKE control for exclusively owned pipes. Ambiguous writes disarm the writer.
use super::dummynet::{Topology, topology};
use crate::platform::{Platform, ShaperTarget};
use crate::runtime::{Direction, status_file::Publisher};
use crate::settings::{NetworkSettings, Settings};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{
    fs::File,
    io,
    num::NonZeroU16,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::OpenOptionsExt,
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub(in crate::platform) struct Writer {
    _lock: File,
    socket: OwnedFd,
    pipes: [NonZeroU16; 2],
    queues: [NonZeroU16; 2],
    topology: [Topology; 2],
    session: [u32; 2],
    minimum: [f64; 2],
    maximum: [f64; 2],
    base: [u32; 2],
    rates: [u32; 2],
    verified_commands_kbps: [Option<u32>; 2],
    seq: u64,
    phase: &'static str,
    law_start: Option<Instant>,
    publisher: Option<Arc<Publisher>>,
}

fn log(event: Value) {
    log_at(event, SystemTime::now());
}

fn log_at(mut event: Value, at: SystemTime) {
    event["at_ms"] = json!(
        at.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    eprintln!("dummynet {event}");
}

// Exclude the wrapper during one transaction. Readers share this lock.
// Stock IPFW and route changes still require separate coordination.
fn cake_transaction(restoring: bool) -> Result<File> {
    let lock = File::options()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open("/var/run/cake-dnctl.lock")?;
    let start = Instant::now();
    loop {
        match lock.try_lock_shared() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock)
                if restoring && start.elapsed() < Duration::from_millis(200) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(lock)
}

pub(crate) struct ControlStatus {
    pub commands: [Option<u32>; 2],
    pub rates: [u32; 2],
    pub session: [u32; 2],
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery {
    session: String,
    delay_ms: [u32; 2],
}

impl Platform {
    pub(crate) fn arm_writer(&self, network: &NetworkSettings) -> Result<()> {
        self.arm_at(network, None)
    }

    pub(super) fn recover(config: &std::path::Path, request: &str) -> Result<()> {
        let settings = Settings::load(config)?;
        settings.validate()?;
        ensure!(
            settings.network.dummynet_control && !settings.dry_run,
            "control disabled"
        );
        let platform = Self::default();
        platform.arm_at(&settings.network, Some(serde_json::from_str(request)?))?;
        platform.drain_writer();
        platform.restore_base()
    }

    fn arm_at(&self, network: &NetworkSettings, recovery: Option<Recovery>) -> Result<()> {
        // SAFETY: geteuid takes no arguments.
        ensure!(
            unsafe { libc::geteuid() } == 0
                && cfg!(target_arch = "x86_64")
                && rustix::system::uname()
                    .release()
                    .to_bytes()
                    .starts_with(b"15.1-"),
            "CAKE control requires root on FreeBSD 15.1 amd64"
        );
        // DN_LINK exports whole milliseconds, truncating fractions of a tick.
        let mut hz = 0i32;
        let mut len = std::mem::size_of_val(&hz);
        // SAFETY: hz is a writable int and no new value is supplied.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.hz".as_ptr(),
                (&raw mut hz).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        ensure!(
            rc == 0 && len == 4 && hz == 1000,
            "CAKE control requires kern.hz=1000"
        );
        let lock = File::options()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open("/var/run/unravel-writer.lock")?;
        lock.try_lock()?;
        // SAFETY: socket receives only integer constants and returns a new descriptor.
        let fd = unsafe {
            libc::socket(
                libc::AF_INET,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                libc::IPPROTO_RAW,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: checked success above. Take ownership before fallible checks.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        let pipes = [
            network
                .download_pipe
                .ok_or_else(|| io::Error::other("missing download pipe"))?,
            network
                .upload_pipe
                .ok_or_else(|| io::Error::other("missing upload pipe"))?,
        ];
        let base =
            [network.download_base_kbits, network.upload_base_kbits].map(|rate| rate as u32 * 1000);
        let _transaction = cake_transaction(recovery.is_some())?;
        let queues = [
            network
                .download_queue
                .ok_or_else(|| io::Error::other("missing download queue"))?,
            network
                .upload_queue
                .ok_or_else(|| io::Error::other("missing upload queue"))?,
        ];
        // A command may have been verified after the last published snapshot.
        // Read both rates under the writer and CAKE locks, then verify their markers.
        let (rates, session) = if let Some(request) = &recovery {
            ensure!(request.session.len() == 16, "invalid session");
            let id = u64::from_str_radix(&request.session, 16)?;
            let rates = [
                super::dummynet::inspect(pipes[0])?.bandwidth,
                super::dummynet::inspect(pipes[1])?.bandwidth,
            ];
            (rates, [(id >> 32) as u32, id as u32])
        } else {
            (base, std::array::from_fn(|_| fastrand::u32(..) | 1))
        };
        let layout = [
            topology(pipes[0], queues[0], rates[0])?,
            topology(pipes[1], queues[1], rates[1])?,
        ];
        ensure!(layout[0].child != layout[1].child, "shared queue");
        for (i, link) in layout.iter().enumerate() {
            ensure!(
                link.link_id == link_id(session[i], rates[i], base[i]),
                "unexpected link ID"
            );
            if let Some(request) = &recovery {
                ensure!(
                    session[i] % 2 == 1
                        && rates[i].is_multiple_of(1000)
                        && request.delay_ms[i] == link.delay_ms,
                    "invalid recovery pair"
                );
            }
        }
        let w = Writer {
            _lock: lock,
            socket,
            pipes,
            queues,
            topology: layout,
            session,
            minimum: [network.download_min_kbits(), network.upload_min_kbits()],
            maximum: [
                network
                    .download_max_kbits()
                    .ok_or_else(|| io::Error::other("missing download maximum"))?,
                network
                    .upload_max_kbits()
                    .ok_or_else(|| io::Error::other("missing upload maximum"))?,
            ],
            base,
            rates,
            verified_commands_kbps: [None; 2],
            seq: 0,
            phase: "startup",
            law_start: None,
            publisher: None,
        };
        for (i, rate) in rates.into_iter().enumerate() {
            ensure!(
                rate == base[i]
                    || (w.minimum[i].round()..=w.maximum[i].round())
                        .contains(&f64::from(rate / 1000)),
                "recovery rate outside configured range"
            );
        }
        w.verify()?;
        log(json!({"event":"start","verified_bps":w.pair()}));
        *self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))? = Some(w);
        Ok(())
    }
    pub(crate) fn attach_publisher(&self, publisher: Arc<Publisher>) -> Result<()> {
        let mut slot = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))?;
        slot.as_mut()
            .ok_or_else(|| io::Error::other("disarmed"))?
            .publisher = Some(publisher);
        Ok(())
    }

    pub(crate) fn control_status(&self) -> Result<ControlStatus> {
        let mut slot = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))?;
        let writer = slot.as_ref().ok_or_else(|| io::Error::other("disarmed"))?;
        // Idle laws may skip proposals indefinitely. Verify the pair before
        // reporting it. A busy lock still permits a rechecked restore.
        let _transaction = cake_transaction(false)
            .inspect_err(|_| self.stopping.store(true, Ordering::Release))?;
        if let Err(error) = writer.verify() {
            self.stopping.store(true, Ordering::Release);
            *slot = None;
            log(json!({"event":"abort","error":error.to_string()}));
            return Err(error);
        }
        Ok(ControlStatus {
            commands: writer.verified_commands_kbps,
            rates: writer.rates.map(|rate| rate / 1000),
            session: writer.session,
        })
    }

    pub(crate) fn start_writer(&self) -> Result<()> {
        let mut slot = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))?;
        let w = slot.as_mut().ok_or_else(|| io::Error::other("disarmed"))?;
        ensure!(w.phase == "startup", "invalid transition");
        w.phase = "law";
        w.law_start = Some(Instant::now());
        Ok(())
    }

    pub(crate) fn drain_writer(&self) {
        let first = !self.stopping.swap(true, Ordering::AcqRel);
        // The same mutex spans the whole synchronous change and its readback.
        let slot = self.writer.lock();
        if first {
            eprintln!(
                "Native CAKE writer drained seq={:?}",
                slot.as_ref().ok().and_then(|s| s.as_ref()).map(|w| w.seq)
            );
        }
    }

    pub(crate) fn apply(
        &self,
        t: &ShaperTarget,
        kbps: f64,
        sampled: Option<Instant>,
    ) -> Result<bool> {
        let mut slot = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))?;
        let current = slot.as_ref().ok_or_else(|| io::Error::other("disarmed"))?;
        if self.stopping.load(Ordering::Acquire) {
            return Ok(false);
        }
        if current.phase == "law" {
            // Both laws initialize before the sampler's first interval completes.
            let at = sampled
                .or(current.law_start)
                .ok_or_else(|| io::Error::other("law clock"))?;
            if at.elapsed() > crate::runtime::MAX_SAMPLE_AGE {
                self.stopping.store(true, Ordering::Release);
                eprintln!("Native CAKE writer drained seq=Some({}) stall", current.seq);
                anyhow::bail!("traffic sampler stalled");
            }
        }
        let index = usize::from(t.direction == Direction::Upload);
        ensure!(t.pipe == Some(current.pipes[index]), "unexpected pipe");
        // A rejected proposal or busy wrapper has not touched the pipes.
        // Keep the writer for a separately locked, revalidated restore.
        let _transaction = cake_transaction(false)
            .inspect_err(|_| self.stopping.store(true, Ordering::Release))?;
        if !(current.minimum[index]..=current.maximum[index]).contains(&kbps) {
            self.stopping.store(true, Ordering::Release);
            anyhow::bail!("invalid requested rate");
        }
        let mut w = slot.take().ok_or_else(|| io::Error::other("disarmed"))?;
        if let Err(e) = w.change(t.direction, kbps) {
            self.stopping.store(true, Ordering::Release);
            log(json!({"event":"abort","error":e.to_string()}));
            return Err(e);
        }
        *slot = Some(w);
        Ok(true)
    }

    // Only this path may write after stop_law. No law can borrow the writer
    // while it restores, even if shutdown has to cancel an unresponsive worker.
    pub(crate) fn restore_base(&self) -> Result<()> {
        ensure!(self.stopping.load(Ordering::Acquire), "law still active");
        let mut slot = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))?;
        let mut w = slot.take().ok_or_else(|| io::Error::other("disarmed"))?;
        // A busy wrapper prevented even the first restore write. Leave evidence
        // for the guard. Ambiguous writes and ownership failures still clear it.
        let _transaction = cake_transaction(true).inspect_err(|_| {
            if let Some(publisher) = &w.publisher {
                publisher.clear.store(false, Ordering::Release);
            }
        })?;
        w.phase = "restore";
        for (i, direction) in [Direction::Download, Direction::Upload]
            .into_iter()
            .enumerate()
        {
            w.change(direction, f64::from(w.base[i] / 1000))?;
        }
        ensure!(w.rates == w.base, "restore incomplete");
        w.verify()?;
        log(json!({"event":"done","verified_bps":w.pair(),"writes":w.seq}));
        Ok(())
    }
}

fn put(b: &mut [u8], i: usize, n: u32) {
    b[i..i + 4].copy_from_slice(&n.to_le_bytes());
}

// Each direction has an odd session marker. Whole kbit/s rates are even
// in bit/s, so XOR always leaves a nonzero ID away from base. A crash
// between status ticks can still be checked against the live rate.
fn link_id(marker: u32, rate: u32, base: u32) -> u32 {
    if rate == base { 0 } else { marker ^ rate }
}

impl Writer {
    fn pair(&self) -> Value {
        json!({"download":self.rates[0],"upload":self.rates[1]})
    }
    fn change(&mut self, direction: Direction, kbps: f64) -> Result<()> {
        let i = usize::from(direction == Direction::Upload);
        let direction = direction.as_str();
        ensure!(
            (self.minimum[i]..=self.maximum[i]).contains(&kbps),
            "invalid pipe or requested rate"
        );
        let pipe = u32::from(self.pipes[i].get());
        let rate = (kbps.round() as u32)
            .checked_mul(1000)
            .filter(|n| *n > 0)
            .ok_or_else(|| io::Error::other("unsupported link bandwidth"))?;
        if rate == self.rates[i] {
            return self.verify();
        }
        // FreeBSD 15.1 netinet/ip_dummynet.h: DN_CMD_CONFIG and one DN_LINK.
        let mut b = [0u8; 40];
        b[..4].copy_from_slice(&[8, 0, 128, 0]);
        put(&mut b, 4, 12500000);
        b[8..12].copy_from_slice(&[32, 0, 1, 0]);
        // FreeBSD copies dn_link.oid.id to both links. Stock dnctl writes zero
        // even on a same-rate replacement. This detects drift, not concurrent writes.
        let link_id = link_id(self.session[i], rate, self.base[i]);
        put(&mut b, 12, link_id);
        put(&mut b, 16, pipe);
        put(&mut b, 20, rate);
        put(&mut b, 24, self.topology[i].delay_ms);
        // Check the target last. Keep blocking log I/O outside the gap between
        // inspection and the unconditional stock dummynet update.
        self.verify_pipe(1 - i)?;
        self.verify_pipe(i)?;
        let attempted = SystemTime::now();
        // SAFETY: b contains the complete 40-byte request and the socket remains open.
        let result =
            if unsafe { libc::setsockopt(self.socket.as_raw_fd(), 0, 49, b.as_ptr().cast(), 40) }
                == 0
            {
                self.topology[i].link_id = link_id;
                self.rates[i] = rate;
                self.verify()
            } else {
                Err(io::Error::last_os_error().into())
            };
        self.seq += 1;
        let mut e = json!({
            "event": "command",
            "direction": direction,
            "seq": self.seq,
            "phase": self.phase,
            "proposed_kbps": kbps,
            "commanded_bps": rate,
        });
        log_at(e.clone(), attempted);
        result?;
        self.verified_commands_kbps[i] = Some(rate / 1000);
        e["event"] = json!("verified");
        e["verified_bps"] = self.pair();
        log(e);
        Ok(())
    }
    fn verify_pipe(&self, i: usize) -> Result<()> {
        let pipe = self.pipes[i];
        ensure!(
            topology(pipe, self.queues[i], self.rates[i])? == self.topology[i],
            "pipe {pipe} changed"
        );
        Ok(())
    }

    fn verify(&self) -> Result<()> {
        self.verify_pipe(0)?;
        self.verify_pipe(1)
    }
}
