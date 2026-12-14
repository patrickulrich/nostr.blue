//! Marmot / MLS (RFC 9420) encrypted group protocol engine (MIP-00..04).
//!
//! Wire format matches the Marmot Nostr transport specification:
//! - **Kind `30443`** (replaceable addressable KeyPackage with `d` slot tag; legacy
//!   **Kind `443`** accepted on read): carries base64-encoded MLS `KeyPackage`
//!   plus `mls_protocol_version`, `mls_ciphersuite`, `mls_extensions`, `i`
//!   (KeyPackageRef hex), and `relays` tags.
//! - **Kind `444`** (Welcome rumor inside NIP-59 kind `1059` gift wrap): carries
//!   base64-encoded MLS `Welcome` plus `e` (KeyPackage event id), `i`
//!   (KeyPackageRef hex), and `relays` tags.
//! - **Kind `445`** (Group Event): signed by a **fresh ephemeral Nostr key** per
//!   event, carries ONLY `["h", "<64-hex-32-byte-nostr-group-id>"]` (and optional
//!   NIP-40 `["expiration", "<u64>"]`), and `content = base64(12-byte-nonce ||
//!   ChaCha20Poly1305(MLS-Exporter("marmot", b"group-event", 32), nonce, aad = b"",
//!   mls_message_bytes))`.
//! - **Extension `0xF2EE`**: MLS GroupContext extension carrying `MarmotGroupData`
//!   (`version`, `nostr_group_id`, `name`, `description`, `admin_pubkeys`, `relays`).

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag, UnsignedEvent};
use nostr::key::{Keys, PublicKey};
use nostr::types::Timestamp;
use openmls::prelude::tls_codec::{
    Deserialize as TlsDeserialize, Serialize as TlsSerialize, VLBytes,
};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::random::OpenMlsRand;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tls_codec::DeserializeBytes;
use zeroize::Zeroizing;

/// Addressable replaceable Marmot KeyPackage kind (MIP-00).
pub const KIND_KEY_PACKAGE: u16 = 30443;

/// Legacy regular Marmot KeyPackage kind accepted when reading peer packages.
pub const KIND_LEGACY_KEY_PACKAGE: u16 = 443;

/// Marmot Welcome rumor kind delivered inside a NIP-59 kind-1059 gift wrap (MIP-02).
pub const KIND_WELCOME_RUMOR: u16 = 444;

/// Marmot encrypted group event kind (MIP-03).
pub const KIND_GROUP_MESSAGE: u16 = 445;

/// Inner chat rumor kind encrypted inside an MLS ApplicationMessage.
pub const KIND_INNER_CHAT_RUMOR: u16 = 9;

/// Custom MLS GroupContext extension ID carrying Marmot group metadata (MIP-01).
pub const MARMOT_GROUP_DATA_EXT_TYPE: u16 = 0xF2EE;

/// MLS Exporter label for outer kind-445 ChaCha20-Poly1305 sealing.
pub const EXPORTER_LABEL: &str = "marmot";

/// MLS Exporter context for outer kind-445 ChaCha20-Poly1305 sealing.
pub const EXPORTER_CONTEXT: &[u8] = b"group-event";

/// Default Marmot ciphersuite (`0x0001`).
pub const DEFAULT_CIPHERSUITE: Ciphersuite =
    Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

const NONCE_LEN: usize = 12;
const AEAD_TAG_LEN: usize = 16;
const MIN_SEALED_GROUP_BYTES: usize = NONCE_LEN + AEAD_TAG_LEN;
const GROUP_DATA_VERSION: u16 = 1;

/// Group metadata embedded inside MLS GroupContext extension `0xF2EE`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupData {
    pub version: u16,
    pub nostr_group_id: [u8; 32],
    pub name: String,
    pub description: String,
    pub admin_pubkeys: Vec<String>,
    pub relays: Vec<String>,
}

impl MarmotGroupData {
    /// Hex-encoded 32-byte Nostr routing group ID used in kind-445 `h` tags.
    pub fn nostr_group_id_hex(&self) -> String {
        hex::encode(self.nostr_group_id)
    }

    /// Serialize into compact MIP-01 TLS-codec bytes for MLS extension `0xF2EE`.
    pub fn encode_tls(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.version
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode version: {e}"))?;
        out.extend_from_slice(&self.nostr_group_id);
        VLBytes::new(self.name.as_bytes().to_vec())
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode name: {e}"))?;
        VLBytes::new(self.description.as_bytes().to_vec())
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode description: {e}"))?;

        let admin_bytes: Vec<VLBytes> = self
            .admin_pubkeys
            .iter()
            .map(|pk| {
                hex::decode(pk)
                    .map(VLBytes::new)
                    .unwrap_or_else(|_| VLBytes::new(pk.as_bytes().to_vec()))
            })
            .collect();
        admin_bytes
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode admins: {e}"))?;

        let relay_bytes: Vec<VLBytes> = self
            .relays
            .iter()
            .map(|r| VLBytes::new(r.as_bytes().to_vec()))
            .collect();
        relay_bytes
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode relays: {e}"))?;
        Ok(out)
    }

    /// Decode from MIP-01 TLS-codec bytes stored in MLS extension `0xF2EE`.
    pub fn decode_tls(bytes: &[u8]) -> Result<Self, String> {
        let (version, rest) =
            u16::tls_deserialize_bytes(bytes).map_err(|e| format!("decode version: {e}"))?;
        if rest.len() < 32 {
            return Err("marmot group data truncated before nostr_group_id".to_string());
        }
        let mut nostr_group_id = [0u8; 32];
        nostr_group_id.copy_from_slice(&rest[..32]);
        let rest = &rest[32..];

        let (name_vl, rest) =
            VLBytes::tls_deserialize_bytes(rest).map_err(|e| format!("decode name: {e}"))?;
        let (desc_vl, rest) =
            VLBytes::tls_deserialize_bytes(rest).map_err(|e| format!("decode description: {e}"))?;
        let (admins_vl, rest) = Vec::<VLBytes>::tls_deserialize_bytes(rest)
            .map_err(|e| format!("decode admins: {e}"))?;
        let (relays_vl, _) = Vec::<VLBytes>::tls_deserialize_bytes(rest)
            .map_err(|e| format!("decode relays: {e}"))?;

        let name = String::from_utf8(name_vl.into())
            .map_err(|e| format!("invalid utf8 group name: {e}"))?;
        let description = String::from_utf8(desc_vl.into())
            .map_err(|e| format!("invalid utf8 group description: {e}"))?;
        let admin_pubkeys = admins_vl
            .into_iter()
            .map(|v| {
                let b: Vec<u8> = v.into();
                if b.len() == 32 {
                    hex::encode(b)
                } else {
                    String::from_utf8_lossy(&b).into_owned()
                }
            })
            .collect();
        let relays = relays_vl
            .into_iter()
            .filter_map(|v| String::from_utf8(v.into()).ok())
            .collect();

        Ok(Self {
            version,
            nostr_group_id,
            name,
            description,
            admin_pubkeys,
            relays,
        })
    }
}

/// Public summary of a joined or created Marmot MLS group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupSummary {
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    pub name: String,
    pub description: String,
    pub admin_pubkeys: Vec<String>,
    pub relays: Vec<String>,
    pub epoch: u64,
    pub members: Vec<String>,
}

/// Output of adding a peer to an MLS group: publish `commit_event_445` to group
/// relays, and NIP-59 gift-wrap `welcome_rumor_444` to the invited peer's pubkey.
#[derive(Clone, Debug)]
pub struct AddMemberBundle {
    pub commit_event_445: Event,
    pub welcome_rumor_444: UnsignedEvent,
    pub invited_pubkey_hex: String,
    pub new_epoch: u64,
}

/// Decrypted application chat message inside a Marmot MLS group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecryptedMarmotMessage {
    pub event_id: String,
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    pub sender_pubkey_hex: String,
    pub content: String,
    pub created_at: u64,
    pub epoch: u64,
}

/// Outcome of processing an incoming kind-445 Marmot group event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarmotProcessedEvent {
    ApplicationMessage(DecryptedMarmotMessage),
    EpochAdvanced {
        mls_group_id_hex: String,
        new_epoch: u64,
        members: Vec<String>,
    },
    ProposalQueued {
        mls_group_id_hex: String,
    },
    Ignored,
}

/// Serializable persisted snapshot of a [`MarmotEngine`] instance (intended to be
/// stored inside account-scoped encrypted storage).
#[derive(Serialize, Deserialize)]
struct MarmotEngineSnapshot {
    version: u8,
    identity_pubkey_hex: String,
    signature_keypair_json: String,
    storage_entries: HashMap<String, String>,
    group_index: HashMap<String, MarmotGroupData>,
}

/// Validate the exact kind-445 tag shape and return the 64-char lowercase hex
/// Nostr routing group ID (`h` tag).
///
/// Per the Marmot Nostr transport spec, kind-445 events may contain ONLY:
/// - exactly one `["h", <64 lowercase hex chars>]` tag
/// - at most one `["expiration", <u64>]` tag
///
/// Any extra tag or malformed value is rejected.
pub fn validate_kind_445_tags(event: &Event) -> Result<String, String> {
    if event.kind.as_u16() != KIND_GROUP_MESSAGE {
        return Err(format!(
            "expected kind {KIND_GROUP_MESSAGE}, got {}",
            event.kind.as_u16()
        ));
    }

    let mut group_id_hex: Option<String> = None;
    let mut saw_expiration = false;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            return Err("kind-445 tag must not be empty".to_string());
        };
        match name {
            "h" => {
                if group_id_hex.is_some() {
                    return Err("kind-445 event must contain exactly one h tag".to_string());
                }
                if slice.len() != 2 {
                    return Err("kind-445 h tag must have exactly 2 elements".to_string());
                }
                let val = &slice[1];
                if val.len() != 64
                    || !val
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(
                        "kind-445 h tag must be 32 bytes of lowercase hex".to_string()
                    );
                }
                group_id_hex = Some(val.clone());
            }
            "expiration" => {
                if saw_expiration {
                    return Err(
                        "kind-445 event must contain at most one expiration tag".to_string()
                    );
                }
                if slice.len() != 2 || slice[1].parse::<u64>().is_err() {
                    return Err(
                        "kind-445 expiration tag must be an unsigned Unix timestamp".to_string()
                    );
                }
                saw_expiration = true;
            }
            other => {
                return Err(format!(
                    "kind-445 event contains disallowed tag `{other}`"
                ));
            }
        }
    }

    group_id_hex.ok_or_else(|| "kind-445 event is missing required h tag".to_string())
}

/// Core RFC 9420 OpenMLS + Marmot Nostr transport engine for one Nostr identity.
pub struct MarmotEngine {
    identity_pubkey_hex: String,
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    credential_with_key: CredentialWithKey,
    /// Map from `mls_group_id_hex` -> `MarmotGroupData`.
    group_index: HashMap<String, MarmotGroupData>,
}

impl MarmotEngine {
    /// Initialize a fresh MLS identity bound to a 32-byte lowercase hex Nostr pubkey.
    pub fn new(identity_pubkey_hex: impl Into<String>) -> Result<Self, String> {
        let identity_pubkey_hex = identity_pubkey_hex.into().to_ascii_lowercase();
        PublicKey::parse(&identity_pubkey_hex)
            .map_err(|e| format!("invalid Nostr identity pubkey: {e}"))?;

        let provider = OpenMlsRustCrypto::default();
        let signer = SignatureKeyPair::new(DEFAULT_CIPHERSUITE.signature_algorithm())
            .map_err(|e| format!("generate MLS signature keypair: {e:?}"))?;
        signer
            .store(provider.storage())
            .map_err(|e| format!("store MLS signature keypair: {e:?}"))?;

        let credential = BasicCredential::new(identity_pubkey_hex.as_bytes().to_vec());
        let credential_with_key = CredentialWithKey {
            credential: credential.into(),
            signature_key: signer.to_public_vec().into(),
        };

        Ok(Self {
            identity_pubkey_hex,
            provider,
            signer,
            credential_with_key,
            group_index: HashMap::new(),
        })
    }

    /// Nostr identity pubkey (64-char lowercase hex) bound to this engine.
    pub fn identity_pubkey_hex(&self) -> &str {
        &self.identity_pubkey_hex
    }

    /// Serialize complete MLS keystore, signature keypair, and group index to JSON
    /// for encrypted persistence.
    pub fn export_snapshot(&self) -> Result<String, String> {
        let sig_json = serde_json::to_string(&self.signer)
            .map_err(|e| format!("serialize MLS signer: {e}"))?;
        let values = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| "MLS storage lock poisoned".to_string())?;
        let mut storage_entries = HashMap::with_capacity(values.len());
        for (k, v) in values.iter() {
            storage_entries.insert(BASE64_STANDARD.encode(k), BASE64_STANDARD.encode(v));
        }
        let snapshot = MarmotEngineSnapshot {
            version: 1,
            identity_pubkey_hex: self.identity_pubkey_hex.clone(),
            signature_keypair_json: sig_json,
            storage_entries,
            group_index: self.group_index.clone(),
        };
        serde_json::to_string(&snapshot).map_err(|e| format!("serialize MLS snapshot: {e}"))
    }

    /// Restore an engine from a JSON snapshot created by [`Self::export_snapshot`].
    pub fn import_snapshot(json: &str) -> Result<Self, String> {
        let snapshot: MarmotEngineSnapshot =
            serde_json::from_str(json).map_err(|e| format!("parse MLS snapshot: {e}"))?;
        if snapshot.version != 1 {
            return Err(format!("unsupported MLS snapshot version {}", snapshot.version));
        }
        PublicKey::parse(&snapshot.identity_pubkey_hex)
            .map_err(|e| format!("invalid identity pubkey in snapshot: {e}"))?;

        let provider = OpenMlsRustCrypto::default();
        {
            let mut values = provider
                .storage()
                .values
                .write()
                .map_err(|_| "MLS storage lock poisoned".to_string())?;
            for (k_b64, v_b64) in snapshot.storage_entries {
                let k = BASE64_STANDARD
                    .decode(k_b64)
                    .map_err(|e| format!("decode storage key: {e}"))?;
                let v = BASE64_STANDARD
                    .decode(v_b64)
                    .map_err(|e| format!("decode storage value: {e}"))?;
                values.insert(k, v);
            }
        }

        let signer: SignatureKeyPair = serde_json::from_str(&snapshot.signature_keypair_json)
            .map_err(|e| format!("deserialize MLS signer: {e}"))?;
        let credential = BasicCredential::new(snapshot.identity_pubkey_hex.as_bytes().to_vec());
        let credential_with_key = CredentialWithKey {
            credential: credential.into(),
            signature_key: signer.to_public_vec().into(),
        };

        Ok(Self {
            identity_pubkey_hex: snapshot.identity_pubkey_hex,
            provider,
            signer,
            credential_with_key,
            group_index: snapshot.group_index,
        })
    }

    fn marmot_capabilities() -> Capabilities {
        Capabilities::new(
            None,
            Some(&[DEFAULT_CIPHERSUITE]),
            Some(&[
                ExtensionType::Unknown(MARMOT_GROUP_DATA_EXT_TYPE),
                ExtensionType::LastResort,
            ]),
            None,
            Some(&[CredentialType::Basic]),
        )
    }

    /// Create a fresh MLS `KeyPackage` and return the unsigned Nostr **kind `30443`**
    /// `EventBuilder` plus its `KeyPackageRef` hex (`i` tag).
    pub fn create_key_package_event(
        &self,
        slot_id: &str,
        relays: &[String],
        now_secs: u64,
    ) -> Result<(EventBuilder, String), String> {
        let kp_bundle = KeyPackage::builder()
            .leaf_node_capabilities(Self::marmot_capabilities())
            .mark_as_last_resort()
            .build(
                DEFAULT_CIPHERSUITE,
                &self.provider,
                &self.signer,
                self.credential_with_key.clone(),
            )
            .map_err(|e| format!("build MLS KeyPackage: {e:?}"))?;

        let kp = kp_bundle.key_package();
        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash KeyPackageRef: {e:?}"))?;
        let kp_ref_hex = hex::encode(kp_ref.as_slice());

        let mls_msg = MlsMessageOut::from(kp.clone());
        let bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize KeyPackage: {e}"))?;
        let content = BASE64_STANDARD.encode(&bytes);

        let mut tags = vec![
            Tag::custom("d", [slot_id.to_string()]),
            Tag::custom("encoding", ["base64".to_string()]),
            Tag::custom("mls_protocol_version", ["1.0".to_string()]),
            Tag::custom("mls_ciphersuite", ["0x0001".to_string()]),
            Tag::custom(
                "mls_extensions",
                [format!("{MARMOT_GROUP_DATA_EXT_TYPE:#06x}"), "0x000a".to_string()],
            ),
            Tag::custom("i", [kp_ref_hex.clone()]),
        ];
        if !relays.is_empty() {
            tags.push(Tag::custom("relays", relays.to_vec()));
        }

        let builder = EventBuilder::new(Kind::Custom(KIND_KEY_PACKAGE), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(now_secs));

        Ok((builder, kp_ref_hex))
    }

    /// Parse and cryptographically verify a peer's kind `30443` (or legacy `443`)
    /// KeyPackage event. Verifies both the Nostr event signature and that the
    /// MLS BasicCredential identity matches `event.pubkey`.
    pub fn parse_and_validate_key_package(&self, event: &Event) -> Result<(KeyPackage, String), String> {
        let kind = event.kind.as_u16();
        if kind != KIND_KEY_PACKAGE && kind != KIND_LEGACY_KEY_PACKAGE {
            return Err(format!(
                "expected KeyPackage kind {KIND_KEY_PACKAGE} or {KIND_LEGACY_KEY_PACKAGE}, got {kind}"
            ));
        }
        event
            .verify()
            .map_err(|e| format!("KeyPackage Nostr signature invalid: {e}"))?;

        let raw_bytes = decode_key_package_content(event)?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(&raw_bytes)
            .map_err(|e| format!("deserialize MLS KeyPackage message: {e}"))?;
        let kp_in = match mls_in.extract() {
            MlsMessageBodyIn::KeyPackage(kp) => kp,
            _ => return Err("MLS message is not a KeyPackage".to_string()),
        };

        let kp = kp_in
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|e| format!("validate MLS KeyPackage: {e:?}"))?;

        let author_hex = event.pubkey.to_hex();
        let cred_identity = extract_basic_credential_identity(kp.leaf_node().credential())?;
        if !cred_identity.eq_ignore_ascii_case(&author_hex) {
            return Err(format!(
                "KeyPackage MLS credential `{cred_identity}` does not match event pubkey `{author_hex}`"
            ));
        }

        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash peer KeyPackageRef: {e:?}"))?;
        Ok((kp, hex::encode(kp_ref.as_slice())))
    }

    /// Create a new Marmot MLS group with the local identity as founding admin.
    pub fn create_group(
        &mut self,
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
    ) -> Result<MarmotGroupSummary, String> {
        let mut nostr_group_id = [0u8; 32];
        let rand_bytes = self
            .provider
            .rand()
            .random_vec(32)
            .map_err(|e| format!("generate nostr_group_id: {e:?}"))?;
        nostr_group_id.copy_from_slice(&rand_bytes);

        let mut admin_pubkeys = vec![self.identity_pubkey_hex.clone()];
        for admin in extra_admins {
            let norm = admin.to_ascii_lowercase();
            if PublicKey::parse(&norm).is_ok() && !admin_pubkeys.contains(&norm) {
                admin_pubkeys.push(norm);
            }
        }

        let group_data = MarmotGroupData {
            version: GROUP_DATA_VERSION,
            nostr_group_id,
            name,
            description,
            admin_pubkeys,
            relays,
        };
        let ext_bytes = group_data.encode_tls()?;
        let gc_extensions = Extensions::single(Extension::Unknown(
            MARMOT_GROUP_DATA_EXT_TYPE,
            UnknownExtension(ext_bytes),
        ))
        .map_err(|e| format!("build group context extension: {e:?}"))?;

        let create_config = MlsGroupCreateConfig::builder()
            .ciphersuite(DEFAULT_CIPHERSUITE)
            .use_ratchet_tree_extension(true)
            .capabilities(Self::marmot_capabilities())
            .with_group_context_extensions(gc_extensions)
            .build();

        let group = MlsGroup::new(
            &self.provider,
            &self.signer,
            &create_config,
            self.credential_with_key.clone(),
        )
        .map_err(|e| format!("create MLS group: {e:?}"))?;

        let mls_group_id_hex = hex::encode(group.group_id().as_slice());
        self.group_index.insert(mls_group_id_hex.clone(), group_data);
        self.group_summary(&mls_group_id_hex)
    }

    /// Add a peer to an existing MLS group using their validated kind-`30443`/`443`
    /// KeyPackage event.
    ///
    /// Returns:
    /// - `commit_event_445`: ephemeral-key-signed kind `445` Commit encrypted under the
    ///   pre-commit epoch exporter key (so existing members advance cleanly).
    /// - `welcome_rumor_444`: unsigned kind `444` Welcome rumor ready to be NIP-59
    ///   gift-wrapped (`1059`) to the invited peer.
    pub fn add_member(
        &mut self,
        mls_group_id_hex: &str,
        peer_kp_event: &Event,
        now_secs: u64,
    ) -> Result<AddMemberBundle, String> {
        let (peer_kp, kp_ref_hex) = self.parse_and_validate_key_package(peer_kp_event)?;
        let invited_pubkey_hex = peer_kp_event.pubkey.to_hex();

        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;

        let mut group = self.load_group(mls_group_id_hex)?;

        // Export the CURRENT (pre-commit) epoch's group-event key BEFORE merging,
        // because existing group members peel the commit using epoch N's exporter!
        let pre_commit_key = self.export_group_event_key(&group)?;

        let (commit_out, welcome_out, _group_info) = group
            .add_members(&self.provider, &self.signer, &[peer_kp])
            .map_err(|e| format!("MLS add_members failed: {e:?}"))?;

        let commit_bytes = commit_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS commit: {e}"))?;
        let commit_event_445 =
            self.seal_kind_445(&group_data.nostr_group_id_hex(), &pre_commit_key, &commit_bytes, now_secs)?;

        group
            .merge_pending_commit(&self.provider)
            .map_err(|e| format!("merge pending add_members commit: {e:?}"))?;

        let welcome_bytes = welcome_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS welcome: {e}"))?;
        let welcome_b64 = BASE64_STANDARD.encode(&welcome_bytes);

        let mut welcome_tags = vec![
            Tag::custom("encoding", ["base64".to_string()]),
            Tag::custom("e", [peer_kp_event.id.to_hex()]),
            Tag::custom("i", [kp_ref_hex]),
        ];
        if !group_data.relays.is_empty() {
            welcome_tags.push(Tag::custom("relays", group_data.relays.clone()));
        }

        let sender_pk = PublicKey::parse(&self.identity_pubkey_hex)
            .map_err(|e| format!("parse local pubkey: {e}"))?;
        let welcome_rumor_444 = EventBuilder::new(Kind::Custom(KIND_WELCOME_RUMOR), welcome_b64)
            .tags(welcome_tags)
            .custom_created_at(Timestamp::from(now_secs))
            .finalize_unsigned(sender_pk);

        Ok(AddMemberBundle {
            commit_event_445,
            welcome_rumor_444,
            invited_pubkey_hex,
            new_epoch: group.epoch().as_u64(),
        })
    }

    /// Join an MLS group from a NIP-59 unwrapped **kind `444`** Welcome rumor.
    pub fn join_from_welcome(&mut self, welcome_rumor: &UnsignedEvent) -> Result<MarmotGroupSummary, String> {
        if welcome_rumor.kind.as_u16() != KIND_WELCOME_RUMOR {
            return Err(format!(
                "expected Welcome rumor kind {KIND_WELCOME_RUMOR}, got {}",
                welcome_rumor.kind.as_u16()
            ));
        }

        let welcome_bytes = BASE64_STANDARD
            .decode(welcome_rumor.content.trim())
            .map_err(|e| format!("decode Welcome base64: {e}"))?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(&welcome_bytes)
            .map_err(|e| format!("deserialize MLS Welcome message: {e}"))?;
        let welcome = match mls_in.extract() {
            MlsMessageBodyIn::Welcome(w) => w,
            _ => return Err("MLS message is not a Welcome".to_string()),
        };

        let join_config = MlsGroupJoinConfig::builder()
            .use_ratchet_tree_extension(true)
            .build();
        let staged = StagedWelcome::new_from_welcome(&self.provider, &join_config, welcome, None)
            .map_err(|e| format!("stage MLS Welcome: {e:?}"))?;
        let group = staged
            .into_group(&self.provider)
            .map_err(|e| format!("join MLS group from Welcome: {e:?}"))?;

        let group_data = extract_group_data_from_group(&group)?;
        let mls_group_id_hex = hex::encode(group.group_id().as_slice());
        self.group_index.insert(mls_group_id_hex.clone(), group_data);
        self.group_summary(&mls_group_id_hex)
    }

    /// Perform an MLS SelfUpdate commit (post-compromise security key rotation),
    /// returning the kind-445 Commit event to publish to group relays.
    pub fn self_update(&mut self, mls_group_id_hex: &str, now_secs: u64) -> Result<(Event, u64), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let mut group = self.load_group(mls_group_id_hex)?;
        let pre_commit_key = self.export_group_event_key(&group)?;

        let commit_bundle = group
            .self_update(
                &self.provider,
                &self.signer,
                LeafNodeParameters::default(),
            )
            .map_err(|e| format!("MLS self_update failed: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize self_update commit: {e}"))?;
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        group
            .merge_pending_commit(&self.provider)
            .map_err(|e| format!("merge self_update commit: {e:?}"))?;
        Ok((event, group.epoch().as_u64()))
    }

    /// Encrypt a plaintext chat message into an MLS ApplicationMessage wrapped inside
    /// an ephemeral-key-signed **kind `445`** Nostr group event.
    pub fn encrypt_group_message(
        &mut self,
        mls_group_id_hex: &str,
        plaintext: &str,
        now_secs: u64,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let nostr_group_id_hex = group_data.nostr_group_id_hex();
        let mut group = self.load_group(mls_group_id_hex)?;
        let epoch = group.epoch().as_u64();

        let sender_pk = PublicKey::parse(&self.identity_pubkey_hex)
            .map_err(|e| format!("parse sender pubkey: {e}"))?;
        let inner_rumor = EventBuilder::new(Kind::Custom(KIND_INNER_CHAT_RUMOR), plaintext)
            .tag(Tag::custom("h", [nostr_group_id_hex.clone()]))
            .custom_created_at(Timestamp::from(now_secs))
            .finalize_unsigned(sender_pk);
        let rumor_json = serde_json::to_string(&inner_rumor)
            .map_err(|e| format!("serialize inner chat rumor: {e}"))?;

        let mls_msg = group
            .create_message(&self.provider, &self.signer, rumor_json.as_bytes())
            .map_err(|e| format!("MLS create_message failed: {e:?}"))?;
        let mls_bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS application message: {e}"))?;

        let exporter_key = self.export_group_event_key(&group)?;
        let outer_event =
            self.seal_kind_445(&nostr_group_id_hex, &exporter_key, &mls_bytes, now_secs)?;

        let local_copy = DecryptedMarmotMessage {
            event_id: outer_event.id.to_hex(),
            mls_group_id_hex: mls_group_id_hex.to_string(),
            nostr_group_id_hex,
            sender_pubkey_hex: self.identity_pubkey_hex.clone(),
            content: plaintext.to_string(),
            created_at: now_secs,
            epoch,
        };
        Ok((outer_event, local_copy))
    }

    /// Verify, peel, and process an incoming **kind `445`** Marmot group event.
    pub fn process_group_event(&mut self, event: &Event) -> Result<MarmotProcessedEvent, String> {
        event
            .verify()
            .map_err(|e| format!("kind-445 signature invalid: {e}"))?;
        let nostr_group_id_hex = validate_kind_445_tags(event)?;

        let mls_group_id_hex = self
            .group_index
            .iter()
            .find(|(_, data)| data.nostr_group_id_hex() == nostr_group_id_hex)
            .map(|(id, _)| id.clone())
            .ok_or_else(|| format!("no joined MLS group for h={nostr_group_id_hex}"))?;

        let mut group = self.load_group(&mls_group_id_hex)?;
        let exporter_key = self.export_group_event_key(&group)?;
        let mls_bytes = peel_kind_445_content(&event.content, &exporter_key)?;

        let mls_in = MlsMessageIn::tls_deserialize_exact(&mls_bytes)
            .map_err(|e| format!("deserialize MLS message inside kind-445: {e}"))?;
        let protocol_msg: ProtocolMessage = mls_in
            .try_into_protocol_message()
            .map_err(|e| format!("expected MLS ProtocolMessage: {e:?}"))?;

        let processed = group
            .process_message(&self.provider, protocol_msg)
            .map_err(|e| format!("MLS process_message failed: {e:?}"))?;

        let sender_identity = extract_basic_credential_identity(processed.credential())?;
        let msg_epoch = processed.epoch().as_u64();

        match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(app_msg) => {
                let raw_bytes = app_msg.into_bytes();
                let rumor: UnsignedEvent = serde_json::from_slice(&raw_bytes)
                    .map_err(|e| format!("parse inner Marmot rumor JSON: {e}"))?;
                let rumor_pubkey = rumor.pubkey.to_hex();
                if !rumor_pubkey.eq_ignore_ascii_case(&sender_identity) {
                    return Err(format!(
                        "inner rumor pubkey `{rumor_pubkey}` does not match authenticated MLS sender `{sender_identity}`"
                    ));
                }
                Ok(MarmotProcessedEvent::ApplicationMessage(
                    DecryptedMarmotMessage {
                        event_id: event.id.to_hex(),
                        mls_group_id_hex,
                        nostr_group_id_hex,
                        sender_pubkey_hex: sender_identity,
                        content: rumor.content,
                        created_at: rumor.created_at.as_secs(),
                        epoch: msg_epoch,
                    },
                ))
            }
            ProcessedMessageContent::StagedCommitMessage(staged_commit) => {
                group
                    .merge_staged_commit(&self.provider, *staged_commit)
                    .map_err(|e| format!("merge staged MLS commit: {e:?}"))?;
                if let Ok(updated_data) = extract_group_data_from_group(&group) {
                    self.group_index
                        .insert(mls_group_id_hex.clone(), updated_data);
                }
                let members = collect_group_members(&group);
                Ok(MarmotProcessedEvent::EpochAdvanced {
                    mls_group_id_hex,
                    new_epoch: group.epoch().as_u64(),
                    members,
                })
            }
            ProcessedMessageContent::ProposalMessage(proposal) => {
                group
                    .store_pending_proposal(self.provider.storage(), *proposal)
                    .map_err(|e| format!("store pending MLS proposal: {e:?}"))?;
                Ok(MarmotProcessedEvent::ProposalQueued { mls_group_id_hex })
            }
            ProcessedMessageContent::ExternalJoinProposalMessage(_)
            | ProcessedMessageContent::OwnPendingCommit
            | ProcessedMessageContent::OwnPrivateMessage => {
                Ok(MarmotProcessedEvent::Ignored)
            }
        }
    }

    /// List summaries of all active groups known to this engine.
    pub fn list_groups(&self) -> Vec<MarmotGroupSummary> {
        let mut out = Vec::with_capacity(self.group_index.len());
        for mls_group_id_hex in self.group_index.keys() {
            if let Ok(summary) = self.group_summary(mls_group_id_hex) {
                out.push(summary);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.mls_group_id_hex.cmp(&b.mls_group_id_hex)));
        out
    }

    /// Return the summary of one group by its MLS group ID hex.
    pub fn group_summary(&self, mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
        let data = self
            .group_index
            .get(mls_group_id_hex)
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let group = self.load_group(mls_group_id_hex)?;
        Ok(MarmotGroupSummary {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            nostr_group_id_hex: data.nostr_group_id_hex(),
            name: data.name.clone(),
            description: data.description.clone(),
            admin_pubkeys: data.admin_pubkeys.clone(),
            relays: data.relays.clone(),
            epoch: group.epoch().as_u64(),
            members: collect_group_members(&group),
        })
    }

    fn load_group(&self, mls_group_id_hex: &str) -> Result<MlsGroup, String> {
        let bytes =
            hex::decode(mls_group_id_hex).map_err(|e| format!("invalid mls_group_id hex: {e}"))?;
        let gid = GroupId::from_slice(&bytes);
        MlsGroup::load(self.provider.storage(), &gid)
            .map_err(|e| format!("load MLS group: {e:?}"))?
            .ok_or_else(|| format!("MLS group {mls_group_id_hex} not found in keystore"))
    }

    fn export_group_event_key(&self, group: &MlsGroup) -> Result<Zeroizing<[u8; 32]>, String> {
        let exported = group
            .export_secret(
                self.provider.crypto(),
                EXPORTER_LABEL,
                EXPORTER_CONTEXT,
                32,
            )
            .map_err(|e| format!("MLS export_secret failed: {e:?}"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(exported.as_slice());
        Ok(key)
    }

    fn seal_kind_445(
        &self,
        nostr_group_id_hex: &str,
        exporter_key: &[u8; 32],
        mls_bytes: &[u8],
        now_secs: u64,
    ) -> Result<Event, String> {
        let rand_nonce = self
            .provider
            .rand()
            .random_vec(NONCE_LEN)
            .map_err(|e| format!("generate kind-445 nonce: {e:?}"))?;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&rand_nonce);

        let cipher = ChaCha20Poly1305::new_from_slice(exporter_key)
            .map_err(|e| format!("init ChaCha20Poly1305: {e}"))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: mls_bytes,
                    aad: b"",
                },
            )
            .map_err(|_| "ChaCha20Poly1305 encrypt failed".to_string())?;

        let mut framed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        framed.extend_from_slice(&nonce);
        framed.extend_from_slice(&ciphertext);
        let content = BASE64_STANDARD.encode(&framed);

        // Fresh ephemeral Nostr key per kind-445 event (never the account identity).
        let ephemeral = Keys::generate();
        EventBuilder::new(Kind::Custom(KIND_GROUP_MESSAGE), content)
            .tag(Tag::custom("h", [nostr_group_id_hex.to_string()]))
            .custom_created_at(Timestamp::from(now_secs))
            .finalize(&ephemeral)
            .map_err(|e| format!("sign ephemeral kind-445 event: {e}"))
    }
}

fn peel_kind_445_content(content: &str, exporter_key: &[u8; 32]) -> Result<Vec<u8>, String> {
    let decoded = BASE64_STANDARD
        .decode(content.trim())
        .map_err(|e| format!("kind-445 content is not valid base64: {e}"))?;
    if decoded.len() < MIN_SEALED_GROUP_BYTES {
        return Err(format!(
            "kind-445 decoded payload too short ({} bytes, need at least {MIN_SEALED_GROUP_BYTES})",
            decoded.len()
        ));
    }
    let (nonce, ciphertext) = decoded.split_at(NONCE_LEN);
    let cipher = ChaCha20Poly1305::new_from_slice(exporter_key)
        .map_err(|e| format!("init ChaCha20Poly1305: {e}"))?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: b"",
            },
        )
        .map_err(|_| "kind-445 outer ChaCha20Poly1305 decryption failed (wrong epoch or tampered)".to_string())
}

fn decode_key_package_content(event: &Event) -> Result<Vec<u8>, String> {
    let encoding = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("encoding"))
        .and_then(|t| t.as_slice().get(1))
        .map(String::as_str);

    let trimmed = event.content.trim();
    match encoding {
        Some("hex") => hex::decode(trimmed).map_err(|e| format!("decode hex KeyPackage: {e}")),
        _ => BASE64_STANDARD
            .decode(trimmed)
            .or_else(|_| hex::decode(trimmed))
            .map_err(|e| format!("decode KeyPackage payload: {e}")),
    }
}

fn extract_basic_credential_identity(credential: &Credential) -> Result<String, String> {
    let basic = BasicCredential::try_from(credential.clone())
        .map_err(|e| format!("MLS credential is not Basic: {e:?}"))?;
    String::from_utf8(basic.identity().to_vec())
        .map_err(|e| format!("MLS BasicCredential identity is not UTF-8: {e}"))
}

fn extract_group_data_from_group(group: &MlsGroup) -> Result<MarmotGroupData, String> {
    let ext = group
        .extensions()
        .unknown(MARMOT_GROUP_DATA_EXT_TYPE)
        .ok_or_else(|| "MLS group is missing Marmot 0xF2EE GroupData extension".to_string())?;
    MarmotGroupData::decode_tls(&ext.0)
}

fn collect_group_members(group: &MlsGroup) -> Vec<String> {
    let mut members: Vec<String> = group
        .members()
        .filter_map(|m| extract_basic_credential_identity(&m.credential).ok())
        .collect();
    members.sort();
    members.dedup();
    members
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_builder(builder: EventBuilder, keys: &Keys) -> Event {
        builder.finalize(keys).expect("sign event")
    }

    #[test]
    fn marmot_group_data_tls_roundtrip() {
        let alice = Keys::generate().public_key().to_hex();
        let data = MarmotGroupData {
            version: 1,
            nostr_group_id: [0xAB; 32],
            name: "Core Devs".to_string(),
            description: "Encrypted MLS room".to_string(),
            admin_pubkeys: vec![alice.clone()],
            relays: vec!["wss://relay.damus.io".to_string()],
        };
        let encoded = data.encode_tls().expect("encode tls");
        let decoded = MarmotGroupData::decode_tls(&encoded).expect("decode tls");
        assert_eq!(decoded, data);
    }

    #[test]
    fn full_alice_bob_mls_welcome_and_group_messaging_roundtrip() {
        let alice_keys = Keys::generate();
        let bob_keys = Keys::generate();
        let now = 1_770_000_000;

        let mut alice = MarmotEngine::new(alice_keys.public_key().to_hex()).unwrap();
        let mut bob = MarmotEngine::new(bob_keys.public_key().to_hex()).unwrap();

        // 1. Bob publishes a kind-30443 KeyPackage
        let (bob_kp_builder, _kp_ref) = bob
            .create_key_package_event("default", &["wss://relay.example".to_string()], now)
            .unwrap();
        let bob_kp_event = sign_builder(bob_kp_builder, &bob_keys);
        assert_eq!(bob_kp_event.kind.as_u16(), KIND_KEY_PACKAGE);

        // 2. Alice creates a Marmot MLS group
        let group = alice
            .create_group(
                "Marmot Squad".to_string(),
                "Forward-secret chat".to_string(),
                vec!["wss://relay.example".to_string()],
                vec![],
            )
            .unwrap();
        assert_eq!(group.epoch, 0);
        assert_eq!(group.members, vec![alice_keys.public_key().to_hex()]);

        // 3. Alice adds Bob -> produces kind-445 Commit + kind-444 Welcome rumor
        let bundle = alice
            .add_member(&group.mls_group_id_hex, &bob_kp_event, now + 1)
            .unwrap();
        assert_eq!(bundle.new_epoch, 1);
        assert_eq!(bundle.commit_event_445.kind.as_u16(), KIND_GROUP_MESSAGE);
        assert_eq!(bundle.welcome_rumor_444.kind.as_u16(), KIND_WELCOME_RUMOR);
        // Outer kind-445 MUST be signed by a fresh ephemeral key, NOT Alice's account key!
        assert_ne!(bundle.commit_event_445.pubkey, alice_keys.public_key());

        // 4. Bob joins from Welcome rumor
        let bob_group = bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();
        assert_eq!(bob_group.mls_group_id_hex, group.mls_group_id_hex);
        assert_eq!(bob_group.nostr_group_id_hex, group.nostr_group_id_hex);
        assert_eq!(bob_group.name, "Marmot Squad");
        assert_eq!(bob_group.epoch, 1);
        assert_eq!(bob_group.members.len(), 2);

        // 5. Alice encrypts a message -> kind-445 event with fresh ephemeral key
        let (msg1_event, local_msg1) = alice
            .encrypt_group_message(&group.mls_group_id_hex, "Hello Bob over MLS!", now + 2)
            .unwrap();
        assert_ne!(msg1_event.pubkey, alice_keys.public_key());
        assert_ne!(msg1_event.pubkey, bundle.commit_event_445.pubkey);
        assert_eq!(local_msg1.content, "Hello Bob over MLS!");

        // Bob decrypts Alice's kind-445 message
        let processed = bob.process_group_event(&msg1_event).unwrap();
        match processed {
            MarmotProcessedEvent::ApplicationMessage(dec) => {
                assert_eq!(dec.sender_pubkey_hex, alice_keys.public_key().to_hex());
                assert_eq!(dec.content, "Hello Bob over MLS!");
                assert_eq!(dec.epoch, 1);
            }
            other => panic!("expected ApplicationMessage, got {other:?}"),
        }

        // 6. Snapshot persistence round-trip: save Bob's engine, reload fresh, reply to Alice!
        let snap = bob.export_snapshot().unwrap();
        let mut bob_reloaded = MarmotEngine::import_snapshot(&snap).unwrap();

        let (reply_event, _) = bob_reloaded
            .encrypt_group_message(&bob_group.mls_group_id_hex, "Reloaded and loud!", now + 3)
            .unwrap();
        let alice_got = alice.process_group_event(&reply_event).unwrap();
        match alice_got {
            MarmotProcessedEvent::ApplicationMessage(dec) => {
                assert_eq!(dec.sender_pubkey_hex, bob_keys.public_key().to_hex());
                assert_eq!(dec.content, "Reloaded and loud!");
            }
            other => panic!("expected ApplicationMessage, got {other:?}"),
        }

        // 7. PCS key rotation: Alice performs SelfUpdate -> Bob processes Commit -> epoch 2
        let (rotate_commit, new_epoch) = alice.self_update(&group.mls_group_id_hex, now + 4).unwrap();
        assert_eq!(new_epoch, 2);
        match bob_reloaded.process_group_event(&rotate_commit).unwrap() {
            MarmotProcessedEvent::EpochAdvanced { new_epoch, .. } => assert_eq!(new_epoch, 2),
            other => panic!("expected EpochAdvanced, got {other:?}"),
        }

        // Messages after rotation succeed at epoch 2
        let (msg2_event, _) = bob_reloaded
            .encrypt_group_message(&bob_group.mls_group_id_hex, "Post-rotation secret", now + 5)
            .unwrap();
        match alice.process_group_event(&msg2_event).unwrap() {
            MarmotProcessedEvent::ApplicationMessage(dec) => {
                assert_eq!(dec.content, "Post-rotation secret");
                assert_eq!(dec.epoch, 2);
            }
            other => panic!("expected ApplicationMessage, got {other:?}"),
        }
    }

    #[test]
    fn kind_445_rejects_disallowed_tags_and_forged_key_package_impersonation() {
        let alice_keys = Keys::generate();
        let mallory_keys = Keys::generate();
        let now = 1_770_000_000;

        let alice = MarmotEngine::new(alice_keys.public_key().to_hex()).unwrap();
        let (alice_kp_builder, _) = alice
            .create_key_package_event("default", &[], now)
            .unwrap();
        // Mallory re-signs Alice's KeyPackage bytes under Mallory's Nostr pubkey -> MUST fail!
        let forged_kp = sign_builder(alice_kp_builder, &mallory_keys);
        assert!(alice.parse_and_validate_key_package(&forged_kp).is_err());

        // Kind-445 event with extra `p` tag MUST fail strict tag validation!
        let bad_445 = EventBuilder::new(Kind::Custom(KIND_GROUP_MESSAGE), "AAAA")
            .tag(Tag::custom("h", ["a".repeat(64)]))
            .tag(Tag::custom("p", [alice_keys.public_key().to_hex()]))
            .finalize(&mallory_keys)
            .unwrap();
        assert!(validate_kind_445_tags(&bad_445).is_err());
    }
}
