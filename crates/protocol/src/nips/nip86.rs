//! NIP-86 Relay Management JSON-RPC client & NIP-98 payload-hash auth helpers.
//!
//! Pure-Rust codec and transport-agnostic async RPC executor implementing the
//! NIP-86 Relay Management API:
//! - Both `Content-Type: application/nostr+json+rpc` and
//!   `Accept: application/nostr+json+rpc` headers on every request
//! - `"params": []` ALWAYS serialized (never omitted)
//! - 5-element positional arrays with explicit JSON `null` slots for
//!   `createrole` and `editrole`
//! - Blank `"error": ""` alongside `"result"` treated as success
//! - NIP-98 `kind:27235` HTTP Auth reusing `nostr::nips::nip98::HttpData` with
//!   the mandatory SHA-256 `payload` tag matching the serialized JSON body
//! - Full coverage of all 32 standard NIP-86 methods plus dynamic capability
//!   gating for optional extensions advertised via `supportedmethods`

use std::fmt;
use std::future::Future;

use base64::engine::{general_purpose, Engine};
use nostr::event::{Event, FinalizeUnsignedEvent, IntoEventBuilder, UnsignedEvent};
use nostr::key::PublicKey;
use nostr::nips::nip98::{HttpData, HttpMethod, Sha256Hash};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use url::Url;

/// Canonical NIP-86 JSON-RPC MIME type sent in BOTH `Content-Type` and `Accept`.
pub const NIP86_MIME_TYPE: &str = "application/nostr+json+rpc";

/// All 32 standard NIP-86 Relay Management RPC methods (matching official NIP-86).
pub const STANDARD_METHODS: &[&str] = &[
    "supportedmethods",
    "banpubkey",
    "unbanpubkey",
    "listbannedpubkeys",
    "allowpubkey",
    "unallowpubkey",
    "listallowedpubkeys",
    "createrole",
    "editrole",
    "deleterole",
    "assignrole",
    "unassignrole",
    "listclaims",
    "createclaim",
    "deleteclaim",
    "listeventsneedingmoderation",
    "allowevent",
    "unallowevent",
    "banevent",
    "unbanevent",
    "listbannedevents",
    "listallowedevents",
    "changerelayname",
    "changerelaydescription",
    "changerelayicon",
    "allowkind",
    "disallowkind",
    "listallowedkinds",
    "listdisallowedkinds",
    "blockip",
    "unblockip",
    "listblockedips",
];

/// Typed error for NIP-86 JSON-RPC requests, auth preparation, and responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nip86Error {
    InvalidUrl(String),
    Serialize(String),
    Deserialize(String),
    Auth(String),
    Transport(String),
    HttpStatus { status: u16, body: String },
    Rpc(String),
    UnsupportedMethod(String),
}

impl fmt::Display for Nip86Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(e) => write!(f, "Invalid NIP-86 endpoint URL: {e}"),
            Self::Serialize(e) => write!(f, "Failed to serialize NIP-86 request: {e}"),
            Self::Deserialize(e) => write!(f, "Failed to parse NIP-86 response: {e}"),
            Self::Auth(e) => write!(f, "NIP-98 authorization failed: {e}"),
            Self::Transport(e) => write!(f, "NIP-86 HTTP request failed: {e}"),
            Self::HttpStatus { status, body } => {
                if body.trim().is_empty() {
                    write!(f, "Relay management API returned HTTP {status}")
                } else {
                    write!(f, "Relay management API returned HTTP {status}: {body}")
                }
            }
            Self::Rpc(msg) => write!(f, "Relay management error: {msg}"),
            Self::UnsupportedMethod(m) => write!(f, "Relay does not advertise NIP-86 method '{m}'"),
        }
    }
}

impl std::error::Error for Nip86Error {}

/// Positional 5-element role definition payload for official NIP-86
/// `createrole` and `editrole`: `[id, label, description, color, order]`.
///
/// Always emits a fixed 5-element positional JSON array with explicit JSON
/// `null` in any omitted optional slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoleSpec {
    /// Slot 0: Role identifier (`id`).
    pub id: String,
    /// Slot 1: Optional human-readable label (`null` if `None`).
    pub label: Option<String>,
    /// Slot 2: Optional human-readable description (`null` if `None`).
    pub description: Option<String>,
    /// Slot 3: Optional hue value `0..=360` (`null` if `None`).
    pub color: Option<u16>,
    /// Slot 4: Optional display order integer (`null` if `None`).
    pub order: Option<i64>,
}

impl RoleSpec {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Default::default()
        }
    }

    pub fn with_label(mut self, label: Option<String>) -> Self {
        self.label = label.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn with_description(mut self, description: Option<String>) -> Self {
        self.description = description.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn with_color(mut self, color: Option<u16>) -> Self {
        self.color = color.map(|c| c.min(360));
        self
    }

    pub fn with_order(mut self, order: Option<i64>) -> Self {
        self.order = order;
        self
    }

    /// Always produces the official 5-element positional array
    /// `[id, label, description, color, order]` with explicit JSON `null`
    /// in every unset optional slot.
    pub fn to_positional_params(&self) -> Vec<Value> {
        vec![
            Value::String(self.id.clone()),
            self.label
                .as_ref()
                .map(|l| Value::String(l.clone()))
                .unwrap_or(Value::Null),
            self.description
                .as_ref()
                .map(|d| Value::String(d.clone()))
                .unwrap_or(Value::Null),
            self.color.map(Value::from).unwrap_or(Value::Null),
            self.order.map(Value::from).unwrap_or(Value::Null),
        ]
    }
}

/// Optional parameters when minting an invite claim code via `createclaim`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateClaimParams {
    pub role: Option<String>,
    pub max_uses: Option<u64>,
    pub expires_at: Option<u64>,
    pub note: Option<String>,
}

impl CreateClaimParams {
    pub fn to_params(&self) -> Vec<Value> {
        let mut params = Vec::new();
        let has_note = self.note.as_ref().is_some_and(|s| !s.trim().is_empty());
        let has_exp = self.expires_at.is_some();
        let has_uses = self.max_uses.is_some();
        let has_role = self.role.as_ref().is_some_and(|s| !s.trim().is_empty());
        if !has_role && !has_uses && !has_exp && !has_note {
            return params;
        }
        params.push(
            self.role
                .as_ref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| Value::String(s.trim().to_string()))
                .unwrap_or(Value::Null),
        );
        if has_uses || has_exp || has_note {
            params.push(self.max_uses.map(Value::from).unwrap_or(Value::Null));
        }
        if has_exp || has_note {
            params.push(self.expires_at.map(Value::from).unwrap_or(Value::Null));
        }
        if has_note {
            params.push(
                self.note
                    .as_ref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| Value::String(s.trim().to_string()))
                    .unwrap_or(Value::Null),
            );
        }
        params
    }
}

/// NIP-86 JSON-RPC request body.
///
/// NOTE: `params` is intentionally NEVER skipped during serialization so
/// parameterless methods always emit `"params":[]` on the wire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip86Request {
    pub method: String,
    pub params: Vec<Value>,
}

fn push_optional_reason(params: &mut Vec<Value>, reason: Option<&str>) {
    if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Value::String(r.to_string()));
    }
}

impl Nip86Request {
    /// Construct a custom/extension NIP-86 request (gated dynamically against
    /// `supportedmethods` via [`Nip86Capabilities::supports`]).
    pub fn custom(method: impl Into<String>, params: Vec<Value>) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }

    pub fn supported_methods() -> Self {
        Self::custom("supportedmethods", Vec::new())
    }

    pub fn ban_pubkey(pubkey_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(pubkey_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("banpubkey", params)
    }

    pub fn unban_pubkey(pubkey_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(pubkey_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("unbanpubkey", params)
    }

    pub fn list_banned_pubkeys() -> Self {
        Self::custom("listbannedpubkeys", Vec::new())
    }

    pub fn allow_pubkey(pubkey_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(pubkey_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("allowpubkey", params)
    }

    pub fn unallow_pubkey(pubkey_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(pubkey_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("unallowpubkey", params)
    }

    pub fn list_allowed_pubkeys() -> Self {
        Self::custom("listallowedpubkeys", Vec::new())
    }

    pub fn list_events_needing_moderation() -> Self {
        Self::custom("listeventsneedingmoderation", Vec::new())
    }

    pub fn allow_event(event_id_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(event_id_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("allowevent", params)
    }

    pub fn unallow_event(event_id_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(event_id_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("unallowevent", params)
    }

    pub fn ban_event(event_id_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(event_id_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("banevent", params)
    }

    pub fn unban_event(event_id_hex: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(event_id_hex.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("unbanevent", params)
    }

    pub fn list_banned_events() -> Self {
        Self::custom("listbannedevents", Vec::new())
    }

    pub fn list_allowed_events() -> Self {
        Self::custom("listallowedevents", Vec::new())
    }

    pub fn change_relay_name(name: &str) -> Self {
        Self::custom("changerelayname", vec![Value::String(name.to_string())])
    }

    pub fn change_relay_description(description: &str) -> Self {
        Self::custom(
            "changerelaydescription",
            vec![Value::String(description.to_string())],
        )
    }

    pub fn change_relay_icon(icon_url: &str) -> Self {
        Self::custom(
            "changerelayicon",
            vec![Value::String(icon_url.trim().to_string())],
        )
    }

    pub fn change_relay_banner(banner_url: &str) -> Self {
        Self::custom(
            "changerelaybanner",
            vec![Value::String(banner_url.trim().to_string())],
        )
    }

    pub fn allow_kind(kind: u16) -> Self {
        Self::custom("allowkind", vec![Value::from(kind)])
    }

    pub fn disallow_kind(kind: u16) -> Self {
        Self::custom("disallowkind", vec![Value::from(kind)])
    }

    pub fn list_allowed_kinds() -> Self {
        Self::custom("listallowedkinds", Vec::new())
    }

    pub fn list_disallowed_kinds() -> Self {
        Self::custom("listdisallowedkinds", Vec::new())
    }

    pub fn block_ip(ip: &str, reason: Option<&str>) -> Self {
        let mut params = vec![Value::String(ip.trim().to_string())];
        push_optional_reason(&mut params, reason);
        Self::custom("blockip", params)
    }

    pub fn unblock_ip(ip: &str) -> Self {
        Self::custom("unblockip", vec![Value::String(ip.trim().to_string())])
    }

    pub fn list_blocked_ips() -> Self {
        Self::custom("listblockedips", Vec::new())
    }

    pub fn stats() -> Self {
        Self::custom("stats", Vec::new())
    }

    pub fn grant_admin(pubkey_hex: &str, methods: &[String]) -> Self {
        let mut params = vec![Value::String(pubkey_hex.trim().to_string())];
        if !methods.is_empty() {
            params.push(Value::Array(
                methods.iter().cloned().map(Value::String).collect(),
            ));
        }
        Self::custom("grantadmin", params)
    }

    pub fn revoke_admin(pubkey_hex: &str, methods: &[String]) -> Self {
        let mut params = vec![Value::String(pubkey_hex.trim().to_string())];
        if !methods.is_empty() {
            params.push(Value::Array(
                methods.iter().cloned().map(Value::String).collect(),
            ));
        }
        Self::custom("revokeadmin", params)
    }

    pub fn list_admins() -> Self {
        Self::custom("listadmins", Vec::new())
    }

    /// Build a `createrole` request using a strict 5-element positional array
    /// with explicit JSON `null` slots for omitted optional fields.
    pub fn create_role(spec: &RoleSpec) -> Self {
        Self::custom("createrole", spec.to_positional_params())
    }

    /// Build an `editrole` request using a strict 5-element positional array
    /// with explicit JSON `null` slots for omitted optional fields.
    pub fn edit_role(spec: &RoleSpec) -> Self {
        Self::custom("editrole", spec.to_positional_params())
    }

    pub fn delete_role(role_name: &str) -> Self {
        Self::custom(
            "deleterole",
            vec![Value::String(role_name.trim().to_string())],
        )
    }

    pub fn list_roles() -> Self {
        Self::custom("listroles", Vec::new())
    }

    pub fn assign_role(pubkey_hex: &str, role_name: &str) -> Self {
        Self::custom(
            "assignrole",
            vec![
                Value::String(pubkey_hex.trim().to_string()),
                Value::String(role_name.trim().to_string()),
            ],
        )
    }

    pub fn unassign_role(pubkey_hex: &str, role_name: &str) -> Self {
        Self::custom(
            "unassignrole",
            vec![
                Value::String(pubkey_hex.trim().to_string()),
                Value::String(role_name.trim().to_string()),
            ],
        )
    }

    /// Official NIP-86 `createclaim`: `params: [claim]`.
    pub fn create_claim(claim: &str) -> Self {
        Self::custom("createclaim", vec![Value::String(claim.trim().to_string())])
    }

    /// Optional relay-extension `createclaim` passing structured metadata params.
    pub fn create_claim_extended(params: &CreateClaimParams) -> Self {
        Self::custom("createclaim", params.to_params())
    }

    pub fn list_claims() -> Self {
        Self::custom("listclaims", Vec::new())
    }

    /// Official NIP-86 `deleteclaim`: `params: [claim]`.
    pub fn delete_claim(code: &str) -> Self {
        Self::custom("deleteclaim", vec![Value::String(code.trim().to_string())])
    }

    /// Optional relay-extension alias `revokeclaim` (for relays outside official `deleteclaim`).
    pub fn revoke_claim(code: &str) -> Self {
        Self::custom("revokeclaim", vec![Value::String(code.trim().to_string())])
    }

    /// Serialize to canonical JSON string (always containing `"params":[...]`).
    pub fn to_json(&self) -> Result<String, Nip86Error> {
        serde_json::to_string(self).map_err(|e| Nip86Error::Serialize(e.to_string()))
    }
}

/// NIP-86 JSON-RPC response envelope.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Nip86Response {
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

impl Nip86Response {
    /// Parse a NIP-86 JSON response body.
    pub fn from_json(body: &str) -> Result<Self, Nip86Error> {
        serde_json::from_str(body).map_err(|e| Nip86Error::Deserialize(e.to_string()))
    }

    /// Extract the RPC result, treating `error: None` AND blank/whitespace
    /// `"error": ""` alongside `"result"` as success!
    pub fn into_result(self) -> Result<Value, Nip86Error> {
        if let Some(err) = self.error {
            let trimmed = err.trim();
            if !trimmed.is_empty() {
                return Err(Nip86Error::Rpc(trimmed.to_string()));
            }
        }
        Ok(self.result.unwrap_or(Value::Null))
    }
}

/// Advertised method set returned by `supportedmethods`, enabling dynamic
/// gating of both standard NIP-86 operations and relay-specific extensions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nip86Capabilities {
    pub methods: Vec<String>,
}

impl Nip86Capabilities {
    pub fn from_value(value: &Value) -> Result<Self, Nip86Error> {
        let arr = value
            .as_array()
            .ok_or_else(|| Nip86Error::Deserialize("supportedmethods must return an array".into()))?;
        let mut methods = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                && !methods.iter().any(|m: &String| m.eq_ignore_ascii_case(s))
            {
                methods.push(s.to_string());
            }
        }
        Ok(Self { methods })
    }

    pub fn supports(&self, method: &str) -> bool {
        self.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
    }

    /// Return any advertised methods outside the 32 standard NIP-86 methods.
    pub fn optional_extensions(&self) -> Vec<&str> {
        self.methods
            .iter()
            .map(String::as_str)
            .filter(|m| {
                !STANDARD_METHODS
                    .iter()
                    .any(|std_m| std_m.eq_ignore_ascii_case(m))
            })
            .collect()
    }
}

/// Pubkey moderation entry returned by `listbannedpubkeys` / `listallowedpubkeys`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PubkeyEntry {
    pub pubkey: String,
    pub reason: Option<String>,
}

/// Event moderation entry returned by `listeventsneedingmoderation` / `listbannedevents`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventModerationEntry {
    pub id: String,
    pub reason: Option<String>,
}

/// Blocked IP entry returned by `listblockedips`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockedIpEntry {
    pub ip: String,
    pub reason: Option<String>,
}

/// Admin entry returned by `listadmins`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdminEntry {
    pub pubkey: String,
    pub methods: Vec<String>,
}

/// Role entry returned by `listroles`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoleEntry {
    pub name: String,
    pub description: Option<String>,
    pub permissions: Vec<String>,
}

/// Invite claim entry returned by `listclaims` / `createclaim`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimEntry {
    pub code: String,
    pub role: Option<String>,
    pub max_uses: Option<u64>,
    pub uses: Option<u64>,
    pub expires_at: Option<u64>,
    pub note: Option<String>,
}

/// Relay statistics returned by `stats`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RelayStats {
    pub fields: Map<String, Value>,
}

pub fn parse_pubkey_entries(value: &Value) -> Vec<PubkeyEntry> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(pk) = item.as_str() {
                return Some(PubkeyEntry {
                    pubkey: pk.to_string(),
                    reason: None,
                });
            }
            let obj = item.as_object()?;
            let pubkey = obj.get("pubkey")?.as_str()?.to_string();
            let reason = obj
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(PubkeyEntry { pubkey, reason })
        })
        .collect()
}

pub fn parse_event_moderation_entries(value: &Value) -> Vec<EventModerationEntry> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(id) = item.as_str() {
                return Some(EventModerationEntry {
                    id: id.to_string(),
                    reason: None,
                });
            }
            let obj = item.as_object()?;
            let id = obj.get("id")?.as_str()?.to_string();
            let reason = obj
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(EventModerationEntry { id, reason })
        })
        .collect()
}

pub fn parse_allowed_kinds(value: &Value) -> Vec<u16> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .or_else(|| item.as_str().and_then(|s| s.parse::<u16>().ok()))
        })
        .collect()
}

pub fn parse_blocked_ips(value: &Value) -> Vec<BlockedIpEntry> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(ip) = item.as_str() {
                return Some(BlockedIpEntry {
                    ip: ip.to_string(),
                    reason: None,
                });
            }
            let obj = item.as_object()?;
            let ip = obj.get("ip")?.as_str()?.to_string();
            let reason = obj
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(BlockedIpEntry { ip, reason })
        })
        .collect()
}

pub fn parse_admins(value: &Value) -> Vec<AdminEntry> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(pk) = item.as_str() {
                return Some(AdminEntry {
                    pubkey: pk.to_string(),
                    methods: Vec::new(),
                });
            }
            let obj = item.as_object()?;
            let pubkey = obj.get("pubkey")?.as_str()?.to_string();
            let methods = obj
                .get("methods")
                .and_then(|v| v.as_array())
                .map(|m| {
                    m.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Some(AdminEntry { pubkey, methods })
        })
        .collect()
}

pub fn parse_roles(value: &Value) -> Vec<RoleEntry> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(name) = item.as_str() {
                return Some(RoleEntry {
                    name: name.to_string(),
                    description: None,
                    permissions: Vec::new(),
                });
            }
            let obj = item.as_object()?;
            let name = obj
                .get("name")
                .or_else(|| obj.get("id"))
                .and_then(|v| v.as_str())?
                .to_string();
            let description = obj
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let permissions = obj
                .get("permissions")
                .or_else(|| obj.get("capabilities"))
                .and_then(|v| v.as_array())
                .map(|p| {
                    p.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Some(RoleEntry {
                name,
                description,
                permissions,
            })
        })
        .collect()
}

pub fn parse_claims(value: &Value) -> Vec<ClaimEntry> {
    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    arr.iter().filter_map(parse_single_claim).collect()
}

pub fn parse_single_claim(value: &Value) -> Option<ClaimEntry> {
    if let Some(code) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ClaimEntry {
            code: code.to_string(),
            ..Default::default()
        });
    }
    let obj = value.as_object()?;
    let code = obj
        .get("code")
        .or_else(|| obj.get("claim"))
        .and_then(|v| v.as_str())?
        .to_string();
    Some(ClaimEntry {
        code,
        role: obj
            .get("role")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        max_uses: obj.get("max_uses").and_then(|v| v.as_u64()),
        uses: obj.get("uses").and_then(|v| v.as_u64()),
        expires_at: obj
            .get("expires_at")
            .or_else(|| obj.get("expiration"))
            .and_then(|v| v.as_u64()),
        note: obj
            .get("note")
            .or_else(|| obj.get("reason"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

pub fn parse_stats(value: &Value) -> RelayStats {
    RelayStats {
        fields: value.as_object().cloned().unwrap_or_default(),
    }
}

/// Compute the SHA-256 `payload` digest required for NIP-98 authorization on
/// NIP-86 JSON-RPC `POST` requests.
pub fn payload_sha256(body: &[u8]) -> Sha256Hash {
    let digest: [u8; 32] = Sha256::digest(body).into();
    Sha256Hash::from_byte_array(digest)
}

/// Build `nostr::nips::nip98::HttpData` for a NIP-86 `POST` request with the
/// mandatory SHA-256 `payload` hash of `body`.
pub fn build_nip98_http_data(endpoint_url: &str, body: &[u8]) -> Result<HttpData, Nip86Error> {
    let parsed = Url::parse(endpoint_url.trim())
        .map_err(|e| Nip86Error::InvalidUrl(e.to_string()))?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(Nip86Error::InvalidUrl(format!(
            "unsupported scheme '{}'",
            parsed.scheme()
        )));
    }
    Ok(HttpData::new(parsed, HttpMethod::POST).payload(payload_sha256(body)))
}

/// Build an unsigned NIP-98 (`kind:27235`) event for signing by a `BlueSigner`.
pub fn build_nip98_unsigned_event(
    endpoint_url: &str,
    body: &[u8],
    pubkey: PublicKey,
) -> Result<UnsignedEvent, Nip86Error> {
    let http_data = build_nip98_http_data(endpoint_url, body)?;
    Ok(http_data.into_event_builder().finalize_unsigned(pubkey))
}

/// Encode a signed NIP-98 event as an HTTP `Authorization: Nostr <base64>` header value.
pub fn encode_nip98_authorization(signed_auth_event: &Event) -> String {
    let encoded = general_purpose::STANDARD.encode(signed_auth_event.as_json());
    format!("Nostr {encoded}")
}

/// Fully prepared NIP-86 HTTP POST request ready to be signed & sent over any
/// HTTP client (`platform::http::http_client()` or mock test transport).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedNip86HttpRequest {
    pub url: String,
    pub body: String,
    pub content_type: &'static str,
    pub accept: &'static str,
    pub payload_hash: Sha256Hash,
    pub http_data: HttpData,
}

/// Prepare a NIP-86 JSON-RPC request for HTTP transmission, validating the
/// endpoint URL, serializing `"params": [...]`, setting BOTH `Content-Type`
/// and `Accept` to `application/nostr+json+rpc`, and constructing the NIP-98
/// `HttpData` carrying the exact body SHA-256 `payload` hash.
pub fn prepare_http_request(
    endpoint_url: &str,
    request: &Nip86Request,
) -> Result<PreparedNip86HttpRequest, Nip86Error> {
    let body = request.to_json()?;
    let http_data = build_nip98_http_data(endpoint_url, body.as_bytes())?;
    let payload_hash = http_data
        .payload
        .expect("build_nip98_http_data always attaches payload hash");
    let url = http_data.url.to_string();
    Ok(PreparedNip86HttpRequest {
        url,
        body,
        content_type: NIP86_MIME_TYPE,
        accept: NIP86_MIME_TYPE,
        payload_hash,
        http_data,
    })
}

/// Execute a NIP-86 JSON-RPC call using caller-supplied async NIP-98 signing
/// and HTTP POST closures (so `nostrblue-protocol` stays transport-agnostic
/// while callers reuse `platform::http::http_client()` + active Tor/SOCKS5 proxy).
pub async fn execute_rpc<SignFn, SignFut, PostFn, PostFut>(
    endpoint_url: &str,
    request: &Nip86Request,
    sign_auth: SignFn,
    post_http: PostFn,
) -> Result<Value, Nip86Error>
where
    SignFn: FnOnce(HttpData) -> SignFut,
    SignFut: Future<Output = Result<String, String>>,
    PostFn: FnOnce(PreparedNip86HttpRequest, String) -> PostFut,
    PostFut: Future<Output = Result<(u16, String), String>>,
{
    let prepared = prepare_http_request(endpoint_url, request)?;
    let auth_header = sign_auth(prepared.http_data.clone())
        .await
        .map_err(Nip86Error::Auth)?;
    let (status, resp_body) = post_http(prepared, auth_header)
        .await
        .map_err(Nip86Error::Transport)?;
    if !(200..300).contains(&status) {
        return Err(Nip86Error::HttpStatus {
            status,
            body: resp_body,
        });
    }
    let envelope = Nip86Response::from_json(&resp_body)?;
    envelope.into_result()
}

/// Execute a NIP-86 RPC call only after confirming `capabilities` advertises the method.
pub async fn execute_rpc_if_supported<SignFn, SignFut, PostFn, PostFut>(
    endpoint_url: &str,
    capabilities: &Nip86Capabilities,
    request: &Nip86Request,
    sign_auth: SignFn,
    post_http: PostFn,
) -> Result<Value, Nip86Error>
where
    SignFn: FnOnce(HttpData) -> SignFut,
    SignFut: Future<Output = Result<String, String>>,
    PostFn: FnOnce(PreparedNip86HttpRequest, String) -> PostFut,
    PostFut: Future<Output = Result<(u16, String), String>>,
{
    if request.method != "supportedmethods" && !capabilities.supports(&request.method) {
        return Err(Nip86Error::UnsupportedMethod(request.method.clone()));
    }
    execute_rpc(endpoint_url, request, sign_auth, post_http).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr::nips::nip98::verify_auth_header;
    use nostr::types::Timestamp;

    #[test]
    fn always_serializes_empty_params_array() {
        let req = Nip86Request::supported_methods();
        let json = req.to_json().expect("serialize");
        assert_eq!(json, r#"{"method":"supportedmethods","params":[]}"#);

        let parsed: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.get("params"), Some(&Value::Array(vec![])));
    }

    #[test]
    fn createrole_and_editrole_emit_five_element_positional_arrays_with_explicit_nulls() {
        let spec = RoleSpec::new("28b7e50f")
            .with_label(Some("king".to_string()))
            .with_color(Some(37))
            .with_order(Some(1));

        for req in [
            Nip86Request::create_role(&spec),
            Nip86Request::edit_role(&spec),
        ] {
            assert_eq!(req.params.len(), 5);
            let json = req.to_json().expect("serialize");
            let parsed: Value = serde_json::from_str(&json).unwrap();
            let params = parsed["params"].as_array().unwrap();
            assert_eq!(params.len(), 5);
            assert_eq!(params[0], Value::String("28b7e50f".to_string()));
            assert_eq!(params[1], Value::String("king".to_string()));
            assert_eq!(params[2], Value::Null);
            assert_eq!(params[3], Value::from(37));
            assert_eq!(params[4], Value::from(1));
            assert!(
                json.contains(r#"["28b7e50f","king",null,37,1]"#),
                "unexpected role JSON: {json}"
            );
        }
    }

    #[test]
    fn blank_error_string_alongside_result_is_treated_as_success() {
        let blank_err = r#"{"result":["supportedmethods","banpubkey"],"error":""}"#;
        let resp = Nip86Response::from_json(blank_err).unwrap();
        let val = resp.into_result().expect("blank error must succeed");
        let caps = Nip86Capabilities::from_value(&val).unwrap();
        assert!(caps.supports("supportedmethods"));
        assert!(caps.supports("banpubkey"));

        let ws_err = r#"{"result":true,"error":"   "}"#;
        assert_eq!(
            Nip86Response::from_json(ws_err).unwrap().into_result(),
            Ok(Value::Bool(true))
        );

        let real_err = r#"{"result":null,"error":"unauthorized pubkey"}"#;
        assert_eq!(
            Nip86Response::from_json(real_err).unwrap().into_result(),
            Err(Nip86Error::Rpc("unauthorized pubkey".to_string()))
        );
    }

    #[test]
    fn nip98_payload_hash_and_mime_headers_verify_against_nostr_nip98() {
        let keys = Keys::generate();
        let req = Nip86Request::ban_pubkey("abcd", Some("spam"));
        let prepared = prepare_http_request("https://relay.example.com/", &req).unwrap();

        assert_eq!(prepared.content_type, "application/nostr+json+rpc");
        assert_eq!(prepared.accept, "application/nostr+json+rpc");
        assert_eq!(
            prepared.payload_hash,
            payload_sha256(prepared.body.as_bytes())
        );
        assert_eq!(prepared.http_data.method, HttpMethod::POST);
        assert_eq!(prepared.http_data.payload, Some(prepared.payload_hash));

        let signed = prepared
            .http_data
            .clone()
            .into_event_builder()
            .finalize(&keys)
            .unwrap();
        let auth_header = encode_nip98_authorization(&signed);

        // Verify with nostr crate's canonical NIP-98 verifier against the exact body!
        let verified_pk = verify_auth_header(
            &auth_header,
            &prepared.http_data.url,
            HttpMethod::POST,
            signed.created_at,
            Some(prepared.body.as_bytes()),
        )
        .expect("NIP-98 auth with payload hash must verify");
        assert_eq!(verified_pk, keys.public_key());

        // Tampered body must fail verification.
        assert!(verify_auth_header(
            &auth_header,
            &prepared.http_data.url,
            HttpMethod::POST,
            Timestamp::from(signed.created_at.as_secs()),
            Some(b"{\"method\":\"tampered\",\"params\":[]}"),
        )
        .is_err());
    }

    #[test]
    fn covers_all_32_standard_methods_and_dynamic_extensions() {
        assert_eq!(STANDARD_METHODS.len(), 32);
        let built = vec![
            Nip86Request::supported_methods(),
            Nip86Request::ban_pubkey("aa", None),
            Nip86Request::unban_pubkey("aa", None),
            Nip86Request::list_banned_pubkeys(),
            Nip86Request::allow_pubkey("aa", None),
            Nip86Request::unallow_pubkey("aa", None),
            Nip86Request::list_allowed_pubkeys(),
            Nip86Request::create_role(&RoleSpec::new("mod")),
            Nip86Request::edit_role(&RoleSpec::new("mod")),
            Nip86Request::delete_role("mod"),
            Nip86Request::assign_role("aa", "mod"),
            Nip86Request::unassign_role("aa", "mod"),
            Nip86Request::list_claims(),
            Nip86Request::create_claim("invite-123"),
            Nip86Request::delete_claim("invite-123"),
            Nip86Request::list_events_needing_moderation(),
            Nip86Request::allow_event("ee", None),
            Nip86Request::unallow_event("ee", None),
            Nip86Request::ban_event("ee", Some("abuse")),
            Nip86Request::unban_event("ee", None),
            Nip86Request::list_banned_events(),
            Nip86Request::list_allowed_events(),
            Nip86Request::change_relay_name("Relay"),
            Nip86Request::change_relay_description("Desc"),
            Nip86Request::change_relay_icon("https://example.com/i.png"),
            Nip86Request::allow_kind(1),
            Nip86Request::disallow_kind(4),
            Nip86Request::list_allowed_kinds(),
            Nip86Request::list_disallowed_kinds(),
            Nip86Request::block_ip("1.2.3.4", None),
            Nip86Request::unblock_ip("1.2.3.4"),
            Nip86Request::list_blocked_ips(),
        ];
        assert_eq!(built.len(), STANDARD_METHODS.len());
        for (req, expected) in built.iter().zip(STANDARD_METHODS.iter()) {
            assert_eq!(req.method, *expected);
        }

        let caps = Nip86Capabilities {
            methods: vec![
                "supportedmethods".to_string(),
                "banpubkey".to_string(),
                "stats".to_string(),
                "customextension".to_string(),
            ],
        };
        assert_eq!(caps.optional_extensions(), vec!["stats", "customextension"]);
    }

    #[test]
    fn execute_rpc_roundtrip_and_capability_gate() {
        let keys = Keys::generate();
        let caps = Nip86Capabilities {
            methods: vec!["supportedmethods".to_string(), "listallowedkinds".to_string()],
        };

        let list_req = Nip86Request::list_allowed_kinds();
        let fut = execute_rpc_if_supported(
            "https://relay.example.com/",
            &caps,
            &list_req,
            |http_data| async move {
                let ev = http_data
                    .into_event_builder()
                    .finalize(&keys)
                    .map_err(|e| e.to_string())?;
                Ok(encode_nip98_authorization(&ev))
            },
            |prepared, auth| async move {
                assert_eq!(prepared.content_type, NIP86_MIME_TYPE);
                assert_eq!(prepared.accept, NIP86_MIME_TYPE);
                assert!(auth.starts_with("Nostr "));
                assert_eq!(
                    prepared.body,
                    r#"{"method":"listallowedkinds","params":[]}"#
                );
                Ok((200, r#"{"result":[1,7,30023],"error":""}"#.to_string()))
            },
        );
        // Poll immediately-ready future without requiring a tokio runtime in protocol crate tests.
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut pinned = Box::pin(fut);
        let val = match pinned.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(res) => res.expect("rpc ok"),
            std::task::Poll::Pending => panic!("expected immediate ready"),
        };
        assert_eq!(parse_allowed_kinds(&val), vec![1, 7, 30023]);

        // Gated unsupported method returns UnsupportedMethod before calling transport.
        let ban_req = Nip86Request::ban_pubkey("aa", None);
        let blocked = execute_rpc_if_supported(
            "https://relay.example.com/",
            &caps,
            &ban_req,
            |_| async { Ok(String::new()) },
            |_, _| async { panic!("transport must not be called for unsupported method") },
        );
        let mut pinned_blocked = Box::pin(blocked);
        match pinned_blocked.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(Err(Nip86Error::UnsupportedMethod(m))) => {
                assert_eq!(m, "banpubkey");
            }
            other => panic!("expected UnsupportedMethod, got {other:?}"),
        }
    }
}
