// SPDX-License-Identifier: MPL-2.0
//! Validate explicit FreeBSD pipe and queue assignments before discovery.

use super::{NetworkSettings, Settings};
use garde::{Path, Report};

pub(super) fn validate(settings: &Settings, report: &mut Report) {
    if settings.network.download_pipe.is_some()
        || settings.network.upload_pipe.is_some()
        || settings.network.download_queue.is_some()
        || settings.network.upload_queue.is_some()
        || settings.network.dummynet_control
    {
        if cfg!(target_os = "freebsd") {
            settings.network.validate_dummynet(settings.dry_run, report);
        } else {
            report.append(
                Path::new("network"),
                garde::Error::new("dummynet settings require FreeBSD"),
            );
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
