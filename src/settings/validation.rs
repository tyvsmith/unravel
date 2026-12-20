// SPDX-FileCopyrightText: 2026-Present Nils Andreas Svee mailto:contact@lochnair.net (github @Lochnair)
//
// SPDX-License-Identifier: MPL-2.0

#[cfg(feature = "irtt")]
use crate::measurement::model::MeasurementTarget;
use std::fmt::Display;
#[cfg(feature = "irtt")]
use std::net::IpAddr;

#[cfg(feature = "irtt")]
use super::ReflectorSettings;
use super::{NetworkSettings, ObservabilitySettings, Settings};

pub(crate) mod rules;

const WARN_DOWNLOAD_MIN_KBITS: f64 = 1_000.0;
const WARN_UPLOAD_MIN_KBITS: f64 = 500.0;
const WARN_HIGH_MIN_PERCENT: f64 = 80.0;

use garde::{Path, Report, Validate};

pub(crate) fn warning(path: &str, message: impl Display) {
    crate::log::message(format_args!("warning: {path}: {message}"));
}

impl Settings {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        let mut report = Report::new();
        self.validate_into(&(), &mut Path::empty, &mut report);
        self.network.validate_rates(&mut report);
        if self.network.download_pipe.is_some()
            || self.network.upload_pipe.is_some()
            || self.network.download_queue.is_some()
            || self.network.upload_queue.is_some()
            || self.network.dummynet_control
        {
            if cfg!(target_os = "freebsd") {
                self.network.validate_dummynet(self.dry_run, &mut report);
            } else {
                report.append(
                    Path::new("network"),
                    garde::Error::new("dummynet settings require FreeBSD"),
                );
            }
        }
        #[cfg(feature = "irtt")]
        self.reflectors.validate_endpoints(&mut report);
        self.observability.warn_if_exports_disabled();
        if report.is_empty() {
            Ok(())
        } else {
            Err(anyhow::Error::new(report).context("settings validation failed"))
        }
    }
}

impl NetworkSettings {
    fn validate_dummynet(&self, dry_run: bool, report: &mut Report) {
        let mut reject = |field, message| {
            report.append(Path::new("network").join(field), garde::Error::new(message));
        };
        if self.dummynet_control {
            if dry_run {
                reject("dummynet_control", "cannot enable control during dry run");
            }
            if !cfg!(feature = "dummynet-control") {
                reject("dummynet_control", "dummynet rate control is unavailable");
            }
            if self.download_pipe.is_none() || self.upload_pipe.is_none() {
                reject("dummynet_control", "control requires two pipes");
            }
            if self.download_queue.is_none() || self.upload_queue.is_none() {
                reject("dummynet_control", "control requires two queues");
            } else if self.download_queue == self.upload_queue {
                reject(
                    "upload_queue",
                    "download and upload queues must be distinct",
                );
            }
            for (field, minimum, base, maximum) in [
                (
                    "download_base_kbits",
                    self.download_min_kbits(),
                    self.download_base_kbits,
                    self.download_max_kbits(),
                ),
                (
                    "upload_base_kbits",
                    self.upload_min_kbits(),
                    self.upload_base_kbits,
                    self.upload_max_kbits(),
                ),
            ] {
                // A zero bandwidth disables shaping. DN_LINK stores bit/s in a u32.
                if !(minimum >= 1.0
                    && minimum <= base
                    && base.fract() == 0.0
                    && maximum.is_some_and(|max| max >= base && max <= f64::from(u32::MAX / 1000)))
                {
                    reject(
                        field,
                        "control requires whole kbit/s, 1 <= min <= base <= max <= 4294967",
                    );
                }
            }
        } else if self.download_queue.is_some() || self.upload_queue.is_some() {
            reject("dummynet_control", "omit queue IDs in monitor mode");
        }

        if self.download_pipe.is_some() && self.download_pipe == self.upload_pipe {
            reject("upload_pipe", "download and upload pipes must be distinct");
        }
        if let (Some(down), Some(up)) = (self.download_interface(), self.upload_interface())
            && down != up
        {
            reject(
                "upload_interface",
                "dummynet pipes require one common interface",
            );
        }

        for (field, interface, pipe, base, maximum) in [
            (
                "download_pipe",
                self.download_interface(),
                self.download_pipe,
                self.download_base_kbits,
                self.download_max_kbits(),
            ),
            (
                "upload_pipe",
                self.upload_interface(),
                self.upload_pipe,
                self.upload_base_kbits,
                self.upload_max_kbits(),
            ),
        ] {
            if interface.is_none() {
                if pipe.is_some() {
                    reject(field, "omit the pipe for a disabled direction");
                }
                continue;
            }
            if pipe.is_none() {
                reject(field, "each enabled direction needs a pipe");
            }
            if maximum.is_some_and(|max| !max.is_finite() || max < base) {
                reject(
                    field,
                    "derived maximum must be finite and at least the base rate",
                );
            }
        }
    }

    fn validate_rates(&self, report: &mut Report) {
        if self.traffic_interface().is_none() {
            report.append(
                Path::new("network"),
                garde::Error::new("at least one shaping interface must be configured"),
            );
        }

        let download_base_valid = self.download_interface().is_some()
            && garde::select!(report, network.download_base_kbits)
                .next()
                .is_none();
        let download_percent_valid = self.download_interface().is_some()
            && garde::select!(report, network.download_min_percent)
                .next()
                .is_none();
        let upload_base_valid = self.upload_interface().is_some()
            && garde::select!(report, network.upload_base_kbits)
                .next()
                .is_none();
        let upload_percent_valid = self.upload_interface().is_some()
            && garde::select!(report, network.upload_min_percent)
                .next()
                .is_none();

        if download_percent_valid && self.download_min_percent > WARN_HIGH_MIN_PERCENT {
            warning(
                "network.download_min_percent",
                format!(
                    "{}% leaves little room for the shaper to reduce the download rate",
                    self.download_min_percent,
                ),
            );
        }

        if upload_percent_valid && self.upload_min_percent > WARN_HIGH_MIN_PERCENT {
            warning(
                "network.upload_min_percent",
                format!(
                    "{}% leaves little room for the shaper to reduce the upload rate",
                    self.upload_min_percent,
                ),
            );
        }

        if download_base_valid && download_percent_valid {
            let minimum = self.download_min_kbits();

            if !(1.0..=f64::MAX).contains(&minimum) {
                report.append(
                    Path::new("network").join("download_min_percent"),
                    garde::Error::new(
                        "derived download minimum must be at least 1 kbit/s and finite",
                    ),
                );
            } else if minimum < WARN_DOWNLOAD_MIN_KBITS {
                warning(
                    "network.download_min_percent",
                    format!(
                        "results in a minimum download rate of only {minimum:.0} kbit/s \
                         ({:.1}% of {:.0} kbit/s); connectivity may become severely constrained",
                        self.download_min_percent, self.download_base_kbits,
                    ),
                );
            }
        }

        if upload_base_valid && upload_percent_valid {
            let minimum = self.upload_min_kbits();

            if !(1.0..=f64::MAX).contains(&minimum) {
                report.append(
                    Path::new("network").join("upload_min_percent"),
                    garde::Error::new(
                        "derived upload minimum must be at least 1 kbit/s and finite",
                    ),
                );
            } else if minimum < WARN_UPLOAD_MIN_KBITS {
                warning(
                    "network.upload_min_percent",
                    format!(
                        "results in a minimum upload rate of only {minimum:.0} kbit/s \
                         ({:.1}% of {:.0} kbit/s); connectivity may become severely constrained",
                        self.upload_min_percent, self.upload_base_kbits,
                    ),
                );
            }
        }
    }
}

#[cfg(feature = "irtt")]
impl ReflectorSettings {
    fn validate_endpoints(&self, report: &mut Report) {
        // The inventory owns duplicates and conflicts; these are per target.
        // Builds without IRTT skip its targets, so they go unchecked there.
        for (index, target) in self.entries.iter().enumerate() {
            let MeasurementTarget::Irtt { endpoint, .. } = target else {
                continue;
            };
            if endpoint.port() == 0 {
                report.append(
                    Path::new("reflectors").join("entries").join(index),
                    garde::Error::new(format!("{target:?} must have a nonzero port")),
                );
            }
            if let IpAddr::V6(ip) = endpoint.ip()
                && ip.to_ipv4_mapped().is_some()
            {
                report.append(
                    Path::new("reflectors").join("entries").join(index),
                    garde::Error::new(format!("{target:?} must use its plain IPv4 address")),
                );
            }
        }
    }
}

impl ObservabilitySettings {
    fn warn_if_exports_disabled(&self) {
        if self.enabled
            && !self.export_ping_metrics
            && !self.export_rate_metrics
            && !self.export_law_metrics
            && !self.export_events
        {
            warning(
                "observability.enabled",
                "observability is enabled but all metric and event exports are disabled",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{platform::ShaperTarget, runtime::Direction};
    use serde_json::json;
    use std::num::NonZeroU16;

    #[test]
    fn dummynet_requires_one_distinct_pipe_per_enabled_direction() {
        let mut settings: Settings = serde_json::from_value(json!({"network": {
            "download_interface": "wan0", "download_base_kbits": 50000,
            "upload_interface": "wan0", "upload_base_kbits": 10000
        }}))
        .unwrap();
        settings.validate().unwrap();
        assert_eq!(settings.network.download_min_kbits(), 10000.0);
        let valid = |network: &NetworkSettings| {
            let mut report = Report::new();
            network.validate_dummynet(false, &mut report);
            report.is_empty()
        };
        settings.network.download_queue = NonZeroU16::new(17);
        assert!(!valid(&settings.network), "monitor mode forbids queue IDs");
        assert!(
            settings.validate().is_err(),
            "queue alone cannot enable control"
        );
        settings.network.download_queue = None;
        settings.network.download_pipe = Some(NonZeroU16::MIN);
        assert!(!valid(&settings.network));
        settings.network.upload_pipe = settings.network.download_pipe;
        assert!(!valid(&settings.network));
        settings.network.upload_pipe = Some(NonZeroU16::MAX);
        assert!(valid(&settings.network));
        assert_eq!(settings.validate().is_ok(), cfg!(target_os = "freebsd"));

        for (direction, id) in [
            (Direction::Download, NonZeroU16::MIN),
            (Direction::Upload, NonZeroU16::MAX),
        ] {
            let target = ShaperTarget::resolve(&settings.network, direction).unwrap();
            assert_eq!(target.direction, direction);
            assert_eq!(target.interface, "wan0");
            assert_eq!(target.pipe, Some(id));
        }

        let network = &mut settings.network;
        network.download_interface = "none".into();
        network.download_pipe = None;
        assert!(valid(network));
        network.download_interface = "wan0".into();
        network.download_pipe = Some(NonZeroU16::MIN);
        network.upload_interface = "wan1".into();
        assert!(!valid(network));
        network.upload_interface = "none".into();
        assert!(!valid(network));
        network.upload_pipe = None;
        assert!(valid(network));
        network.download_max_percent = Some(f64::MAX);
        assert!(!valid(network));
        network.download_max_percent = Some(120.0);
        network.dummynet_control = true;
        assert!(!valid(network));
        assert!(ShaperTarget::resolve(network, Direction::Upload).is_none());
        network.upload_interface = "wan0".into();
        network.upload_pipe = Some(NonZeroU16::MAX);
        network.upload_max_percent = Some(100.0);
        assert!(!valid(network), "missing both queues");
        network.download_queue = NonZeroU16::new(17);
        assert!(!valid(network), "missing upload queue");
        network.upload_queue = network.download_queue;
        assert!(!valid(network), "shared queue");
        network.upload_queue = NonZeroU16::new(18);
        network.upload_max_percent = None;
        assert!(!valid(network), "missing upload maximum");
        network.upload_max_percent = Some(100.0);
        assert_eq!(valid(network), cfg!(feature = "dummynet-control"));
        let mut report = Report::new();
        network.validate_dummynet(true, &mut report);
        assert!(!report.is_empty(), "dry run cannot enable control");
        network.upload_base_kbits = 4_294_968.0;
        assert!(!valid(network), "link bandwidth would wrap");
        network.upload_base_kbits = 50_000.125;
        assert!(
            !valid(network),
            "fractional base cannot be restored exactly"
        );
    }
}
