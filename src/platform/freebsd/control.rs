// SPDX-License-Identifier: MPL-2.0
//! Experimental CAKE control for exclusively owned pipes. Ambiguous writes disarm the writer.
use super::dummynet::{Topology, topology};
use crate::platform::{Platform, ShaperTarget};
use crate::runtime::Direction;
use crate::settings::NetworkSettings;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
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
    minimum: [f64; 2],
    maximum: [f64; 2],
    base: [u32; 2],
    rates: [u32; 2],
    verified_commands_kbps: [Option<u32>; 2],
    seq: u64,
    phase: &'static str,
    law_start: Option<Instant>,
}

fn log(mut event: Value) {
    event["at_ms"] = json!(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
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

impl Platform {
    pub(crate) fn arm_writer(&self, network: &NetworkSettings) -> Result<()> {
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
        let _transaction = cake_transaction(false)?;
        let queues = [
            network
                .download_queue
                .ok_or_else(|| io::Error::other("missing download queue"))?,
            network
                .upload_queue
                .ok_or_else(|| io::Error::other("missing upload queue"))?,
        ];
        let layout = [
            topology(pipes[0], queues[0], base[0])?,
            topology(pipes[1], queues[1], base[1])?,
        ];
        ensure!(layout[0].child != layout[1].child, "shared queue");
        let w = Writer {
            _lock: lock,
            socket,
            pipes,
            queues,
            topology: layout,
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
            rates: base,
            verified_commands_kbps: [None; 2],
            seq: 0,
            phase: "startup",
            law_start: None,
        };
        w.verify()?;
        log(json!({"event":"start","verified_bps":w.pair()}));
        *self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned writer"))? = Some(w);
        Ok(())
    }
    pub(crate) fn control_status(&self) -> Result<([Option<u32>; 2], [u32; 2])> {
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
        Ok((
            writer.verified_commands_kbps,
            writer.rates.map(|rate| rate / 1000),
        ))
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
        max_age: Duration,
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
            if at.elapsed() > max_age {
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
        let _transaction = cake_transaction(true)?;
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
        self.verify()?;
        if rate == self.rates[i] {
            return Ok(());
        }
        // FreeBSD 15.1 netinet/ip_dummynet.h: DN_CMD_CONFIG and one DN_LINK.
        // The kernel replaces delay and burst too. topology() requires both zero.
        let mut b = [0u8; 40];
        b[..4].copy_from_slice(&[8, 0, 128, 0]);
        put(&mut b, 4, 12500000);
        b[8..12].copy_from_slice(&[32, 0, 1, 0]);
        put(&mut b, 16, pipe);
        put(&mut b, 20, rate);
        self.seq += 1;
        let mut e = json!({
            "event": "command",
            "direction": direction,
            "seq": self.seq,
            "phase": self.phase,
            "proposed_kbps": kbps,
            "commanded_bps": rate,
        });
        log(e.clone());
        // SAFETY: b contains the complete 40-byte request and the socket remains open.
        if unsafe { libc::setsockopt(self.socket.as_raw_fd(), 0, 49, b.as_ptr().cast(), 40) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        self.rates[i] = rate;
        self.verify()?;
        self.verified_commands_kbps[i] = Some(rate / 1000);
        e["event"] = json!("verified");
        e["verified_bps"] = self.pair();
        log(e);
        Ok(())
    }
    fn verify(&self) -> Result<()> {
        for (i, pipe) in self.pipes.iter().enumerate() {
            ensure!(
                topology(*pipe, self.queues[i], self.rates[i])? == self.topology[i],
                "pipe {pipe} changed"
            );
        }
        Ok(())
    }
}
