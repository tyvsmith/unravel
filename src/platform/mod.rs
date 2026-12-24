// SPDX-FileCopyrightText: 2026-Present Nils Andreas Svee mailto:contact@lochnair.net (github @Lochnair)
//
// SPDX-License-Identifier: MPL-2.0

use crate::runtime::Direction;
use std::num::NonZeroU16;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ShaperTarget {
    pub(crate) direction: Direction,
    pub(crate) interface: String,
    pub(crate) pipe: Option<NonZeroU16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InterfaceStats {
    pub(crate) rx_bytes: u64,
    pub(crate) tx_bytes: u64,
}

// Only FreeBSD needs pipe identity in addition to the interface name.
#[cfg(target_os = "freebsd")]
type Target = ShaperTarget;
#[cfg(not(target_os = "freebsd"))]
type Target = str;

pub(crate) trait PlatformOps {
    const MONITOR_BY_DEFAULT: bool = false;

    fn arm(&self, _network: &crate::settings::NetworkSettings) -> anyhow::Result<()> {
        Ok(())
    }

    fn begin_law(&self) -> anyhow::Result<()> {
        Ok(())
    }

    fn stop_law(&self) {}

    async fn write_failed(&self) {
        std::future::pending::<()>().await;
    }

    type StatsError: std::error::Error;
    type ShaperError: std::error::Error;

    async fn read_stats(&self, interface: &str) -> Result<InterfaceStats, Self::StatsError>;

    async fn validate_shaper(&self, target: &Target) -> Result<(), Self::ShaperError>;

    async fn wire_packet_bytes(&self, target: &Target) -> Result<Option<u32>, Self::ShaperError>;

    #[cfg(not(target_os = "freebsd"))]
    async fn set_rate(
        &self,
        target: &Target,
        bandwidth_kbit: u64,
        dry_run: bool,
    ) -> Result<(), Self::ShaperError>;
}

#[cfg(all(target_os = "freebsd", feature = "dummynet-control"))]
#[path = "freebsd/control.rs"]
mod control;
#[cfg(any(target_os = "freebsd", test))]
#[path = "freebsd/dummynet.rs"]
mod dummynet;

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "freebsd", path = "freebsd.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod imp;

#[cfg(target_os = "freebsd")]
pub(crate) use imp::shaper_command;
pub(crate) use imp::{Platform, warn_platform_limitations};

#[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "macos")))]
compile_error!("unRAVEL supports only Linux, FreeBSD, and macOS");
