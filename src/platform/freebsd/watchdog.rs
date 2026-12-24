// SPDX-License-Identifier: MPL-2.0

//! Inspect private daemon samples and decide transitions. The service manager
//! holds its apply lock across observation, decision and execution.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    time::{SystemTime, UNIX_EPOCH},
};

// A nullable reading must still have a field in the publisher schema.
#[derive(Deserialize, Serialize)]
struct Direction {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    observed_kbps: Option<f64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    proposed_kbps: Option<f64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    excess_delay_ms: Option<f64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    commanded_kbps: Option<u32>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    verified_kbps: Option<u32>,
}

#[derive(Deserialize, Serialize)]
struct Sample {
    version: u8,
    instance: String,
    mode: String,
    seq: u64,
    timestamp_ms: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    sample_age_ms: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    reflectors_total: Option<u8>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    download: Option<Direction>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    upload: Option<Direction>,
    #[serde(skip_serializing)]
    control_session: Option<String>,
    #[serde(default, skip_serializing)]
    delay_outage: bool,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Snapshot {
        sample: String,
        mode: String,
        directions: Vec<String>,
        law: String,
        purpose: Purpose,
    },
    Guard {
        health: String,
        service: String,
        fault: Fault,
        missing: bool,
        retry: bool,
        restart_allowed: Option<bool>,
    },
    Exit {
        at_base: bool,
        restart_allowed: Option<bool>,
        restore_attempted: bool,
        control_session: Option<String>,
        fault: Fault,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Fault {
    Wan,
    Transient,
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Purpose {
    Status(Option<String>),
    Start,
    Recover(String),
}

const INVALID: &str = "invalid_snapshot";
fn snapshot(
    sample: Sample,
    mode: String,
    directions: Vec<String>,
    law: String,
    purpose: Purpose,
) -> Result<Value, &'static str> {
    let control = mode == "control";
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| INVALID)?
        .as_millis() as u64;
    const MAX: u64 = (1 << 53) - 1;
    if sample.version != 1
        || sample.instance != "unravel"
        || sample.mode != mode
        || (!control && mode != "monitor")
        || sample.seq > MAX
        || sample.sample_age_ms.is_some_and(|a| a > MAX)
        || sample.reflectors_total.is_some_and(|n| n > 6)
    {
        return Err(INVALID);
    }
    let mut delay = false;
    for (name, entry) in [("download", &sample.download), ("upload", &sample.upload)] {
        if entry.is_some() != directions.iter().any(|d| d == name) {
            return Err(INVALID);
        }
        let Some(d) = entry else { continue };
        if d.verified_kbps.is_some() != control
            || (!control && d.commanded_kbps.is_some())
            || [d.commanded_kbps, d.verified_kbps]
                .into_iter()
                .flatten()
                .any(|v| !(1..=4294967).contains(&v))
            || d.observed_kbps.is_some_and(|v| v < 0.)
            || d.proposed_kbps.is_some_and(|v| v < 0.)
        {
            return Err(INVALID);
        }
        delay |= d.excess_delay_ms.is_some();
    }
    let elapsed = now.checked_sub(sample.timestamp_ms).ok_or(INVALID)?;
    let session = sample.control_session.as_deref();
    if control
        && !session.is_some_and(|s| {
            s.len() == 16
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
    {
        return Err(INVALID);
    }
    match purpose {
        Purpose::Start => return Ok(json!({"timestamp":sample.timestamp_ms,"session":session})),
        Purpose::Recover(expected) => {
            if !control || session != Some(expected.as_str()) || elapsed > 90000 {
                return Err("recovery_required");
            }
            return Ok(json!({"session":session}));
        }
        Purpose::Status(expected) => {
            if control && expected.as_deref() != session {
                return Err(INVALID);
            }
        }
    }
    let age = sample.sample_age_ms.map(|a| a + elapsed);
    let Some(ms) = age.filter(|&n| n <= 3000) else {
        return Ok(
            json!({"snapshot_state":"stale","age_ms":age,"health":"degraded","reason":"stale"}),
        );
    };
    let (health, reason) = if ms > 2000 {
        ("degraded", "heartbeat_gap")
    } else if matches!(law.as_str(), "sqma" | "sqma_fast") && sample.seq > 12 && !delay {
        (
            if control && sample.delay_outage {
                "suspended"
            } else {
                "degraded"
            },
            "delay_unavailable",
        )
    } else {
        (
            if control { "controlling" } else { "monitoring" },
            "quorum_unknown",
        )
    };
    let mut public = json!(sample);
    for field in ["reflectors_healthy", "reason", "last_error"] {
        public[field] = Value::Null;
    }
    Ok(
        json!({"snapshot_state":"fresh","snapshot":public,"age_ms":ms,"health":health,"reason":reason}),
    )
}

fn decide(request: Request) -> Result<Value, &'static str> {
    match request {
        Request::Snapshot {
            sample,
            mode,
            directions,
            law,
            purpose,
        } => snapshot(
            serde_json::from_str(&sample).map_err(|_| INVALID)?,
            mode,
            directions,
            law,
            purpose,
        ),
        Request::Guard {
            health,
            service,
            fault,
            missing,
            retry,
            restart_allowed,
        } => {
            let lost = health == "degraded" && missing;
            let uncertain = health == "unknown" || lost;
            let action = if uncertain && !retry {
                "retry"
            } else if !uncertain && (health != "suspended" || service != "running") {
                "checked"
            } else if !lost
                && restart_allowed.is_some()
                && matches!(fault, Fault::Wan | Fault::Transient)
            {
                "pause"
            } else {
                "stop"
            };
            Ok(json!({"action":action}))
        }
        Request::Exit {
            at_base,
            restart_allowed,
            restore_attempted,
            control_session,
            fault,
        } => {
            // A link reset may stop the sampler before the WAN event arrives.
            let action = if !at_base {
                if restore_attempted || control_session.is_none() {
                    return Err("recovery_required");
                }
                if restart_allowed == Some(true) {
                    "restore_once"
                } else {
                    "restore"
                }
            } else if restart_allowed.is_some() && control_session.is_some() && !restore_attempted {
                match fault {
                    Fault::Transient => return Err("recovery_required"),
                    Fault::Wan => "pause",
                    Fault::Other => "clear",
                }
            } else {
                "clear"
            };
            Ok(json!({"action":action}))
        }
    }
}

pub(super) fn run() -> anyhow::Result<()> {
    let input = io::stdin().lock().take(65537);
    let decision = serde_json::from_reader(input)
        .map_err(|_| INVALID)
        .and_then(decide);
    println!(
        "{}",
        decision.unwrap_or_else(|error| json!({"error":error}))
    );
    Ok(())
}
