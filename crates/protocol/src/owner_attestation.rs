//! NIP-OA Owner-to-Agent Relay Auth Attestation
//!
//! Enables a human owner keypair to cryptographically authorize an agent/bot keypair
//! for NIP-42 (`kind 22242`) relay authentication using a single `["auth", owner_hex, conditions, sig_hex]` tag.
//!
//! Preimage: `"nostr:agent-auth:" || agent_pubkey_hex_lower || ":" || conditions`
//! Digest:   `SHA256(UTF8(preimage))`
//! Proof:    BIP-340 Schnorr signature over `digest` by `owner_pubkey`.
use nostr::event::Tag;
use nostr::key::{Keys, PublicKey};
use secp256k1::schnorr::Signature as SchnorrSignature;
use secp256k1::{Keypair, Secp256k1, XOnlyPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Parsed conditions predicate string (`kind=<u16>&created_at><u64>&created_at<<u64>`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttestationConditions {
    pub kind: Option<u16>,
    pub created_at_after: Option<u64>,
    pub created_at_before: Option<u64>,
    pub raw: String,
}

impl AttestationConditions {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let mut parsed = Self {
            raw: trimmed.to_string(),
            ..Default::default()
        };
        if trimmed.is_empty() {
            return Ok(parsed);
        }
        for part in trimmed.split('&') {
            if part.is_empty() {
                return Err("Empty NIP-OA condition segment".to_string());
            }
            if let Some(k) = part.strip_prefix("kind=") {
                if parsed.kind.is_some() {
                    return Err("Duplicate kind condition in NIP-OA attestation".to_string());
                }
                let kind_val = k
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid kind predicate: {part}"))?;
                parsed.kind = Some(kind_val);
            } else if let Some(after) = part.strip_prefix("created_at>") {
                if parsed.created_at_after.is_some() {
                    return Err("Duplicate created_at> condition in NIP-OA attestation".to_string());
                }
                let ts = after
                    .parse::<u64>()
                    .map_err(|_| format!("Invalid created_at> predicate: {part}"))?;
                parsed.created_at_after = Some(ts);
            } else if let Some(before) = part.strip_prefix("created_at<") {
                if parsed.created_at_before.is_some() {
                    return Err("Duplicate created_at< condition in NIP-OA attestation".to_string());
                }
                let ts = before
                    .parse::<u64>()
                    .map_err(|_| format!("Invalid created_at< predicate: {part}"))?;
                parsed.created_at_before = Some(ts);
            } else {
                return Err(format!("Unknown NIP-OA condition predicate: {part}"));
            }
        }
        Ok(parsed)
    }

    /// Format canonical `&`-separated conditions string.
    pub fn format_canonical(
        kind: Option<u16>,
        created_at_after: Option<u64>,
        created_at_before: Option<u64>,
    ) -> String {
        let mut parts = Vec::new();
        if let Some(k) = kind {
            parts.push(format!("kind={k}"));
        }
        if let Some(after) = created_at_after {
            parts.push(format!("created_at>{after}"));
        }
        if let Some(before) = created_at_before {
            parts.push(format!("created_at<{before}"));
        }
        parts.join("&")
    }

    /// Evaluate whether these conditions permit attaching AUTH at `now_secs` for `event_kind`.
    pub fn is_valid_at(&self, now_secs: u64, event_kind: Option<u16>) -> bool {
        if let Some(req_kind) = self.kind
            && let Some(actual_kind) = event_kind
            && actual_kind != req_kind
        {
            return false;
        }
        if let Some(after) = self.created_at_after
            && now_secs <= after
        {
            return false;
        }
        if let Some(before) = self.created_at_before
            && now_secs >= before
        {
            return false;
        }
        true
    }
}

/// Cryptographic NIP-OA Owner-to-Agent Relay Auth credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerAttestation {
    pub owner_pubkey_hex: String,
    pub conditions: String,
    pub signature_hex: String,
}

/// Compute the canonical NIP-OA SHA-256 digest for signing & verification.
pub fn owner_attestation_digest(agent_pubkey_hex: &str, conditions: &str) -> [u8; 32] {
    let preimage = format!(
        "nostr:agent-auth:{}:{}",
        agent_pubkey_hex.trim().to_ascii_lowercase(),
        conditions.trim()
    );
    let mut hasher = Sha256::new();
    hasher.update(preimage.as_bytes());
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// Sign a new NIP-OA Owner-to-Agent attestation using a local owner [`Keys`] secret key.
pub fn sign_owner_attestation(
    owner_keys: &Keys,
    agent_pubkey_hex: &str,
    conditions: &str,
) -> Result<OwnerAttestation, String> {
    let agent_pk = PublicKey::parse(agent_pubkey_hex)
        .map_err(|e| format!("Invalid agent pubkey: {e}"))?;
    let _ = AttestationConditions::parse(conditions)?;
    let digest = owner_attestation_digest(&agent_pk.to_hex(), conditions);

    let secp = Secp256k1::new();
    let secret_bytes = owner_keys.secret_key().to_secret_bytes();
    let keypair = Keypair::from_seckey_slice(&secp, &secret_bytes)
        .map_err(|e| format!("Invalid owner secret key: {e}"))?;
    let sig = secp.sign_schnorr_no_aux_rand(&digest, &keypair);

    Ok(OwnerAttestation {
        owner_pubkey_hex: owner_keys.public_key().to_hex(),
        conditions: conditions.trim().to_string(),
        signature_hex: hex::encode(sig.as_ref()),
    })
}

impl OwnerAttestation {
    /// Return a canonically normalized copy (lowercase 64-hex owner pubkey, trimmed
    /// conditions, lowercase 128-hex signature).
    pub fn normalized(&self) -> Result<Self, String> {
        let owner_pk = PublicKey::parse(self.owner_pubkey_hex.trim())
            .map_err(|e| format!("Invalid owner pubkey: {e}"))?;
        let conditions = self.conditions.trim().to_string();
        let _ = AttestationConditions::parse(&conditions)?;
        let signature_hex = self.signature_hex.trim().to_ascii_lowercase();
        if signature_hex.len() != 128 || !signature_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid BIP-340 signature hex length".to_string());
        }
        Ok(Self {
            owner_pubkey_hex: owner_pk.to_hex(),
            conditions,
            signature_hex,
        })
    }

    /// Cryptographically verify this credential against `agent_pubkey_hex` using BIP-340 Schnorr.
    pub fn verify(&self, agent_pubkey_hex: &str) -> Result<(), String> {
        let agent_pk = PublicKey::parse(agent_pubkey_hex)
            .map_err(|e| format!("Invalid agent pubkey: {e}"))?;
        let norm = self.normalized()?;

        let xonly_bytes = hex::decode(&norm.owner_pubkey_hex)
            .map_err(|_| "Invalid owner pubkey hex".to_string())?;
        let xonly = XOnlyPublicKey::from_slice(&xonly_bytes)
            .map_err(|e| format!("Invalid x-only pubkey: {e}"))?;
        let sig_bytes = hex::decode(&norm.signature_hex)
            .map_err(|_| "Invalid signature hex".to_string())?;
        let sig = SchnorrSignature::from_slice(&sig_bytes)
            .map_err(|e| format!("Invalid BIP-340 signature: {e}"))?;

        let digest = owner_attestation_digest(&agent_pk.to_hex(), &norm.conditions);
        let secp = Secp256k1::verification_only();
        secp.verify_schnorr(&sig, &digest, &xonly)
            .map_err(|_| "Owner attestation Schnorr signature verification failed".to_string())
    }

    /// Check temporal & kind predicates (`false` when expired or not yet valid).
    pub fn is_valid_at(&self, now_secs: u64, event_kind: Option<u16>) -> bool {
        AttestationConditions::parse(&self.conditions)
            .map(|c| c.is_valid_at(now_secs, event_kind))
            .unwrap_or(false)
    }

    /// Encode as the canonical NIP-OA `["auth", owner_hex_lower, trimmed_conditions, sig_hex_lower]` Nostr tag.
    pub fn to_auth_tag(&self) -> Tag {
        let owner_hex = PublicKey::parse(self.owner_pubkey_hex.trim())
            .map(|pk| pk.to_hex())
            .unwrap_or_else(|_| self.owner_pubkey_hex.trim().to_ascii_lowercase());
        Tag::custom(
            "auth",
            vec![
                owner_hex,
                self.conditions.trim().to_string(),
                self.signature_hex.trim().to_ascii_lowercase(),
            ],
        )
    }

    /// Parse from a Nostr `["auth", owner_hex, conditions, sig_hex]` tag or JSON array string.
    pub fn from_tag_slice(slice: &[String]) -> Option<Self> {
        if slice.first().map(String::as_str) != Some("auth") || slice.len() < 4 {
            return None;
        }
        let owner_pubkey_hex = slice[1].trim().to_ascii_lowercase();
        let conditions = slice[2].trim().to_string();
        let signature_hex = slice[3].trim().to_ascii_lowercase();
        if owner_pubkey_hex.len() != 64
            || !owner_pubkey_hex.bytes().all(|b| b.is_ascii_hexdigit())
            || signature_hex.len() != 128
            || !signature_hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(Self {
            owner_pubkey_hex,
            conditions,
            signature_hex,
        })
    }

    /// Parse either a JSON object or JSON tag array `["auth", owner, conditions, sig]`,
    /// returning a canonically normalized credential.
    pub fn parse_user_input(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if let Ok(att) = serde_json::from_str::<OwnerAttestation>(trimmed) {
            return att.normalized();
        }
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(trimmed)
            && let Some(att) = Self::from_tag_slice(&arr)
        {
            return att.normalized();
        }
        Err("Paste a valid NIP-OA JSON credential or [\"auth\", owner, conditions, sig] array".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_verifies_and_enforces_temporal_conditions() {
        let owner = Keys::generate();
        let agent = Keys::generate();
        let agent_hex = agent.public_key().to_hex();
        let conds = AttestationConditions::format_canonical(Some(22242), Some(1000), Some(2000));
        assert_eq!(conds, "kind=22242&created_at>1000&created_at<2000");

        let att = sign_owner_attestation(&owner, &agent_hex, &conds).expect("sign");
        assert!(att.verify(&agent_hex).is_ok());

        // Wrong agent pubkey fails Schnorr verification
        let other = Keys::generate();
        assert!(att.verify(&other.public_key().to_hex()).is_err());

        // Strict temporal & kind window checks
        assert!(!att.is_valid_at(1000, Some(22242))); // not strictly > 1000
        assert!(att.is_valid_at(1500, Some(22242)));
        assert!(!att.is_valid_at(1500, Some(1))); // wrong kind
        assert!(!att.is_valid_at(2000, Some(22242))); // expired (>= 2000)

        // Roundtrip through tag array JSON
        let tag = att.to_auth_tag();
        let reparsed = OwnerAttestation::from_tag_slice(tag.as_slice()).expect("tag parse");
        assert_eq!(reparsed, att);
    }
}
