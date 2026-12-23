//! Kind-38389 Mostro Daemon Health Telemetry parser (`mostro v0.20.5`).
//!
//! Pure, runtime-free parser and validator matching upstream
//! `mostro/src/app/health/event.rs` and `check.rs`.

use nostr::event::Event;
use serde::{Deserialize, Serialize};

/// Addressable Nostr event kind for Mostro daemon health telemetry.
pub const NOSTR_HEALTH_EVENT_KIND: u16 = 38389;

/// Maximum allowed clock skew into the future for a health event (seconds).
pub const MAX_FUTURE_SKEW_SECS: i64 = 300;

/// Overall instance status (`status` tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Ok,
    Degraded,
    Down,
}

impl HealthStatus {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ok" => Some(Self::Ok),
            "degraded" => Some(Self::Degraded),
            "down" => Some(Self::Down),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "Healthy",
            Self::Degraded => "Degraded",
            Self::Down => "Down",
        }
    }
}

/// State of an individual subsystem check (`check` tag field 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Ok,
    Warn,
    Fail,
    Unknown,
}

impl CheckState {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ok" => Self::Ok,
            "warn" => Self::Warn,
            "fail" => Self::Fail,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Warn => "Warn",
            Self::Fail => "Fail",
            Self::Unknown => "Unknown",
        }
    }
}

/// One subsystem check entry from a `["check", name, state, since]` tag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheck {
    pub name: String,
    pub state: CheckState,
    pub since: i64,
}

impl HealthCheck {
    pub fn display_name(&self) -> &str {
        match self.name.as_str() {
            "lnd_sync" => "LND Sync",
            "payouts" => "Payouts",
            "cashu_mint" => "Cashu Mint",
            "relays" => "Relays",
            "database" => "Database",
            other => other,
        }
    }
}

/// Verified snapshot of a Mostro daemon's kind-38389 health event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonHealth {
    pub daemon_pubkey: String,
    pub status: HealthStatus,
    pub checks: Vec<HealthCheck>,
    pub escrow_mode: Option<String>,
    pub lnd_block_height: Option<u32>,
    pub lnd_synced_to_chain: Option<bool>,
    pub lnd_network: Option<String>,
    pub maintenance_mode: bool,
    pub mostro_version: Option<String>,
    pub instance_name: Option<String>,
    pub interval: Option<u64>,
    pub seq: u64,
    pub created_at: i64,
    pub expiration: Option<i64>,
}

impl DaemonHealth {
    /// Returns `true` if `self` is strictly newer than `other` (monotonic by
    /// `seq` when both carry a positive sequence number, otherwise `created_at`).
    pub fn is_newer_than(&self, other: &Self) -> bool {
        if self.seq > 0 && other.seq > 0 && self.seq != other.seq {
            return self.seq > other.seq;
        }
        self.created_at > other.created_at
    }

    /// True if the NIP-40 expiration timestamp has passed (or `3 * interval` elapsed).
    pub fn is_expired(&self, now_secs: i64) -> bool {
        if let Some(exp) = self.expiration {
            return now_secs > exp;
        }
        if let Some(interval) = self.interval.filter(|&i| i > 0) {
            return now_secs > self.created_at.saturating_add((interval * 3) as i64);
        }
        false
    }

    /// True if any check is failing/warning or overall status is degraded/down.
    pub fn has_warning(&self, now_secs: i64) -> bool {
        self.status != HealthStatus::Ok || self.maintenance_mode || self.is_expired(now_secs)
    }

    /// Names of subsystems currently in `Warn` or `Fail` state.
    pub fn unhealthy_checks(&self) -> Vec<&HealthCheck> {
        self.checks
            .iter()
            .filter(|c| matches!(c.state, CheckState::Warn | CheckState::Fail))
            .collect()
    }
}

/// Authenticate and parse a kind-38389 daemon health event.
///
/// Enforces:
/// - `event.kind == 38389`
/// - Valid Schnorr signature (`event.verify()`)
/// - `d` tag equals `event.pubkey.to_hex()`
/// - `y[1] == "mostro"` and `z[1] == "health"`
/// - `created_at <= now_secs + MAX_FUTURE_SKEW_SECS`
/// - Valid `status` tag (`ok` | `degraded` | `down`)
pub fn parse_health_event(event: &Event, now_secs: i64) -> Option<DaemonHealth> {
    if event.kind.as_u16() != NOSTR_HEALTH_EVENT_KIND {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }
    let created_at = event.created_at.as_secs() as i64;
    if created_at > now_secs.saturating_add(MAX_FUTURE_SKEW_SECS) {
        return None;
    }
    let author_hex = event.pubkey.to_hex();
    if event.tags.identifier().as_deref() != Some(author_hex.as_str()) {
        return None;
    }

    let y_tag = event.tags.iter().find(|t| {
        t.kind() == "y" && t.as_slice().get(1).map(|s| s.as_str()) == Some("mostro")
    })?;
    let has_z = event.tags.iter().any(|t| {
        t.kind() == "z" && t.as_slice().get(1).map(|s| s.as_str()) == Some("health")
    });
    if !has_z {
        return None;
    }
    let instance_name = y_tag
        .as_slice()
        .get(2)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut status: Option<HealthStatus> = None;
    let mut checks: Vec<HealthCheck> = Vec::new();
    let mut escrow_mode: Option<String> = None;
    let mut lnd_block_height: Option<u32> = None;
    let mut lnd_synced_to_chain: Option<bool> = None;
    let mut lnd_network: Option<String> = None;
    let mut maintenance_mode = false;
    let mut mostro_version: Option<String> = None;
    let mut interval: Option<u64> = None;
    let mut seq: u64 = 0;
    let mut expiration: Option<i64> = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 2 {
            continue;
        }
        match slice[0].as_str() {
            "status" => {
                status = HealthStatus::parse(&slice[1]);
            }
            "check" => {
                let name = slice[1].trim().to_string();
                let state = slice
                    .get(2)
                    .map(|s| CheckState::parse(s))
                    .unwrap_or(CheckState::Unknown);
                let since = slice
                    .get(3)
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(created_at);
                if !name.is_empty() && !checks.iter().any(|c| c.name == name) {
                    checks.push(HealthCheck { name, state, since });
                }
            }
            "escrow_mode" => {
                let v = slice[1].trim();
                if !v.is_empty() {
                    escrow_mode = Some(v.to_string());
                }
            }
            "lnd_block_height" => {
                lnd_block_height = slice[1].trim().parse::<u32>().ok();
            }
            "lnd_synced_to_chain" => {
                lnd_synced_to_chain = Some(matches!(
                    slice[1].trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                ));
            }
            "lnd_network" => {
                let v = slice[1].trim();
                if !v.is_empty() {
                    lnd_network = Some(v.to_string());
                }
            }
            "maintenance_mode" => {
                maintenance_mode = matches!(
                    slice[1].trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                );
            }
            "mostro_version" => {
                let v = slice[1].trim();
                if !v.is_empty() {
                    mostro_version = Some(v.to_string());
                }
            }
            "interval" => {
                interval = slice[1].trim().parse::<u64>().ok();
            }
            "seq" => {
                if let Ok(s) = slice[1].trim().parse::<u64>() {
                    seq = s;
                }
            }
            "expiration" => {
                expiration = slice[1].trim().parse::<i64>().ok();
            }
            _ => {}
        }
    }

    Some(DaemonHealth {
        daemon_pubkey: author_hex,
        status: status?,
        checks,
        escrow_mode,
        lnd_block_height,
        lnd_synced_to_chain,
        lnd_network,
        maintenance_mode,
        mostro_version,
        instance_name,
        interval,
        seq,
        created_at,
        expiration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::*;

    fn build_sample_health(
        daemon: &Keys,
        status: &str,
        seq: u64,
        created_at: u64,
        expiration: u64,
    ) -> Event {
        EventBuilder::new(Kind::Custom(NOSTR_HEALTH_EVENT_KIND), "")
            .custom_created_at(Timestamp::from(created_at))
            .tag(Tag::identifier(daemon.public_key().to_hex()))
            .tag(Tag::custom("y", ["mostro", "MostroMain"]))
            .tag(Tag::custom("z", ["health"]))
            .tag(Tag::custom("status", [status]))
            .tag(Tag::custom("check", ["lnd_sync", "ok", "1700000000"]))
            .tag(Tag::custom("check", ["payouts", "warn", "1700000100"]))
            .tag(Tag::custom("check", ["relays", "ok", "1700000000"]))
            .tag(Tag::custom("check", ["database", "ok", "1700000000"]))
            .tag(Tag::custom("escrow_mode", ["lightning"]))
            .tag(Tag::custom("lnd_block_height", ["890123"]))
            .tag(Tag::custom("lnd_synced_to_chain", ["true"]))
            .tag(Tag::custom("lnd_network", ["mainnet"]))
            .tag(Tag::custom("maintenance_mode", ["false"]))
            .tag(Tag::custom("mostro_version", ["0.20.5"]))
            .tag(Tag::custom("interval", ["60"]))
            .tag(Tag::custom("seq", [seq.to_string()]))
            .tag(Tag::expiration(Timestamp::from(expiration)))
            .finalize(daemon)
            .unwrap()
    }

    #[test]
    fn parses_valid_kind_38389_health_event() {
        let daemon = Keys::generate();
        let ev = build_sample_health(&daemon, "degraded", 42, 1_700_000_200, 1_700_000_380);
        let parsed = parse_health_event(&ev, 1_700_000_250).expect("valid health");
        assert_eq!(parsed.status, HealthStatus::Degraded);
        assert_eq!(parsed.seq, 42);
        assert_eq!(parsed.lnd_block_height, Some(890_123));
        assert_eq!(parsed.lnd_synced_to_chain, Some(true));
        assert_eq!(parsed.instance_name.as_deref(), Some("MostroMain"));
        assert_eq!(parsed.checks.len(), 4);
        assert_eq!(parsed.unhealthy_checks().len(), 1);
        assert_eq!(parsed.unhealthy_checks()[0].name, "payouts");
        assert!(!parsed.is_expired(1_700_000_250));
        assert!(parsed.is_expired(1_700_000_500));
    }

    #[test]
    fn rejects_spoofed_d_tag_and_excessive_future_skew() {
        let daemon = Keys::generate();
        let victim = Keys::generate();
        let spoofed = EventBuilder::new(Kind::Custom(NOSTR_HEALTH_EVENT_KIND), "")
            .custom_created_at(Timestamp::from(1_700_000_200))
            .tag(Tag::identifier(victim.public_key().to_hex()))
            .tag(Tag::custom("y", ["mostro"]))
            .tag(Tag::custom("z", ["health"]))
            .tag(Tag::custom("status", ["down"]))
            .finalize(&daemon)
            .unwrap();
        assert!(parse_health_event(&spoofed, 1_700_000_250).is_none());

        let future_ev = build_sample_health(&daemon, "ok", 1, 1_700_001_000, 1_700_002_000);
        assert!(parse_health_event(&future_ev, 1_700_000_200).is_none());
    }

    #[test]
    fn monotonic_seq_ordering() {
        let daemon = Keys::generate();
        let older = parse_health_event(
            &build_sample_health(&daemon, "ok", 10, 1_700_000_200, 1_700_000_500),
            1_700_000_250,
        )
        .unwrap();
        let newer = parse_health_event(
            &build_sample_health(&daemon, "degraded", 11, 1_700_000_260, 1_700_000_560),
            1_700_000_260,
        )
        .unwrap();
        assert!(newer.is_newer_than(&older));
        assert!(!older.is_newer_than(&newer));
    }
}
