// SPDX-FileCopyrightText: 2026-Present Nils Andreas Svee mailto:contact@lochnair.net (github @Lochnair)
//
// SPDX-License-Identifier: MPL-2.0

use std::ffi::CString;
use std::io;
use std::mem::{MaybeUninit, size_of};
use std::ptr;

use log::{info, warn};

use crate::platform::{InterfaceStats, PlatformOps, ShaperTarget};

#[path = "freebsd/routes.rs"]
mod routes;
#[path = "freebsd/watchdog.rs"]
mod watchdog;

/// Short-lived shaper operations use the same kernel checks as the daemon.
pub(crate) fn shaper_command(mut args: impl Iterator<Item = String>) -> anyhow::Result<bool> {
    match args.next().as_deref() {
        Some("--watchdog") if args.next().is_none() => watchdog::run()?,
        Some("--routes") => {
            let (Some(interface), Some(hosts), None) = (args.next(), args.next(), args.next())
            else {
                anyhow::bail!("expected interface and hosts")
            };
            let hosts: Vec<std::net::Ipv4Addr> = serde_json::from_str(&hosts)?;
            let result = match routes::inspect(&interface, &hosts) {
                Ok(routes) => serde_json::json!({"routes":routes}),
                Err(error) => serde_json::json!({"error":error}),
            };
            println!("{result}");
        }
        Some("--bindings") => {
            let (Some(query), None) = (args.next(), args.next()) else {
                anyhow::bail!("expected --bindings query");
            };
            super::dummynet::bindings(&query)?;
        }
        #[cfg(feature = "dummynet-control")]
        Some("--restore") => {
            let (Some(path), Some(request), None) = (args.next(), args.next(), args.next()) else {
                anyhow::bail!("expected --restore config request");
            };
            Platform::recover(path.as_ref(), &request)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FreeBsdInterfaceStatsError {
    #[error("interface name contains a NUL byte")]
    InterfaceNameContainsNul(#[source] std::ffi::NulError),

    #[error("interface `{interface}` was not found")]
    InterfaceNotFound {
        interface: String,
        #[source]
        source: io::Error,
    },

    #[error("failed to query statistics for interface `{interface}`")]
    Sysctl {
        interface: String,
        #[source]
        source: io::Error,
    },

    #[error(
        "unexpected interface-statistics response size for `{interface}`: \
         expected {expected} bytes, received {actual}"
    )]
    UnexpectedResponseSize {
        interface: String,
        expected: usize,
        actual: usize,
    },
}

#[derive(Debug, Default)]
pub(crate) struct Platform {
    #[cfg(feature = "dummynet-control")]
    write_failure: tokio::sync::Notify,
    #[cfg(feature = "dummynet-control")]
    pub(super) stopping: std::sync::atomic::AtomicBool,
    #[cfg(feature = "dummynet-control")]
    pub(super) writer: std::sync::Mutex<Option<super::control::Writer>>,
}

#[cfg(feature = "dummynet-control")]
impl Platform {
    pub(crate) fn set_control_rate(
        &self,
        target: &ShaperTarget,
        kbps: f64,
        sampled: Option<std::time::Instant>,
    ) -> anyhow::Result<bool> {
        self.apply(target, kbps, sampled)
            .inspect_err(|_| self.write_failure.notify_one())
    }
}

impl PlatformOps for Platform {
    type StatsError = FreeBsdInterfaceStatsError;
    type ShaperError = io::Error;
    const MONITOR_BY_DEFAULT: bool = true;

    #[cfg(feature = "dummynet-control")]
    fn arm(&self, network: &crate::settings::NetworkSettings) -> anyhow::Result<()> {
        self.arm_writer(network)
    }

    #[cfg(feature = "dummynet-control")]
    fn begin_law(&self) -> anyhow::Result<()> {
        self.start_writer()
    }

    #[cfg(feature = "dummynet-control")]
    fn stop_law(&self) {
        self.drain_writer();
    }

    #[cfg(feature = "dummynet-control")]
    async fn write_failed(&self) {
        self.write_failure.notified().await;
    }

    async fn read_stats(&self, interface: &str) -> Result<InterfaceStats, Self::StatsError> {
        let interface_name = CString::new(interface)
            .map_err(FreeBsdInterfaceStatsError::InterfaceNameContainsNul)?;
        let interface_index = unsafe { libc::if_nametoindex(interface_name.as_ptr()) };
        if interface_index == 0 {
            return Err(FreeBsdInterfaceStatsError::InterfaceNotFound {
                interface: interface.to_string(),
                source: io::Error::last_os_error(),
            });
        }

        let mib = [
            libc::CTL_NET,
            libc::PF_LINK,
            libc::NETLINK_GENERIC,
            libc::IFMIB_IFDATA,
            interface_index as libc::c_int,
            libc::IFDATA_GENERAL,
        ];

        let mut ifmd = MaybeUninit::<libc::ifmibdata>::uninit();
        let mut returned_len = size_of::<libc::ifmibdata>();

        let result = unsafe {
            libc::sysctl(
                mib.as_ptr(),
                mib.len() as libc::c_uint,
                ifmd.as_mut_ptr().cast::<libc::c_void>(),
                &mut returned_len,
                ptr::null(),
                0,
            )
        };

        if result == -1 {
            return Err(FreeBsdInterfaceStatsError::Sysctl {
                interface: interface.to_string(),
                source: io::Error::last_os_error(),
            });
        }

        let expected_len = size_of::<libc::ifmibdata>();
        if returned_len != expected_len {
            return Err(FreeBsdInterfaceStatsError::UnexpectedResponseSize {
                interface: interface.to_string(),
                expected: expected_len,
                actual: returned_len,
            });
        }

        let ifmd = unsafe { ifmd.assume_init() };

        Ok(InterfaceStats {
            rx_bytes: ifmd.ifmd_data.ifi_ibytes,
            tx_bytes: ifmd.ifmd_data.ifi_obytes,
        })
    }

    async fn validate_shaper(&self, target: &ShaperTarget) -> Result<(), Self::ShaperError> {
        let Some(pipe) = target.pipe else {
            return Ok(());
        };
        let observed = super::dummynet::inspect(pipe).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Cannot inspect {} pipe {pipe}: {error}",
                    target.direction.as_str()
                ),
            )
        })?;
        info!(
            "{} on {}: dummynet pipe {pipe}, scheduler {}, configured bandwidth {} bit/s (0 means unlimited)",
            target.direction.as_str(),
            target.interface,
            observed.scheduler,
            observed.bandwidth
        );
        Ok(())
    }

    async fn wire_packet_bytes(
        &self,
        _target: &ShaperTarget,
    ) -> Result<Option<u32>, Self::ShaperError> {
        Ok(None)
    }
}

pub(crate) fn warn_platform_limitations() {
    #[cfg(feature = "dummynet-control")]
    warn!("Experimental dummynet control requires exclusive ownership of both pipes.");
    #[cfg(not(feature = "dummynet-control"))]
    warn!("FreeBSD monitor mode. Shaper rates are simulated.");
}
