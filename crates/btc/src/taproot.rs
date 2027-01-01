//! NIP-BC Deterministic Nostr-Key BIP-341 Taproot Wallet (`bc1p…`).
//!
//! Derives the BIP-341 key-path-only Taproot output key `Q = lift_x(P) + TapTweak(P)*G`
//! directly from a Nostr identity key, supporting:
//! - Watch-only mode (`NipBcTaprootWatchOnly`, e.g. for NIP-07 / NIP-46 / NIP-55 external signers)
//! - Local BIP-340 Schnorr signing (`NipBcTaprootKey`, `SighashType::Default`, 64-byte witness)

use bitcoin::hashes::Hash;
use bitcoin::key::{Keypair, TapTweak, TweakedKeypair, TweakedPublicKey};
use bitcoin::secp256k1::{Message, XOnlyPublicKey};
use bitcoin::sighash::{Prevouts, SighashCache, TapSighash, TapSighashType};
use bitcoin::{Address, Network, ScriptBuf, Transaction, TxOut, Witness};
use zeroize::Zeroizing;

use crate::hd::secp_context;
use crate::{BtcError, BtcResult};

/// Watch-only NIP-BC Taproot identity (`bc1p…`) derived strictly from a Nostr x-only public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NipBcTaprootWatchOnly {
    pub internal_pubkey: XOnlyPublicKey,
    pub output_key: TweakedPublicKey,
    pub address: String,
    pub script_pubkey: ScriptBuf,
}

impl NipBcTaprootWatchOnly {
    /// Construct from a 64-hex Nostr public key with strict secp256k1 curve validation.
    pub fn from_pubkey_hex(pk_hex: &str) -> BtcResult<Self> {
        let raw = hex::decode(pk_hex.trim())
            .map_err(|e| BtcError::InvalidKey(format!("invalid Nostr pubkey hex: {e}")))?;
        if raw.len() != 32 {
            return Err(BtcError::InvalidKey(format!(
                "Nostr pubkey must be 32 bytes (got {})",
                raw.len()
            )));
        }
        let internal_pubkey = XOnlyPublicKey::from_slice(&raw)
            .map_err(|e| BtcError::InvalidKey(format!("invalid secp256k1 x-only pubkey: {e}")))?;
        Ok(Self::from_internal_pubkey(internal_pubkey))
    }

    /// Construct directly from a validated [`XOnlyPublicKey`].
    pub fn from_internal_pubkey(internal_pubkey: XOnlyPublicKey) -> Self {
        let secp = secp_context();
        let (output_key, _parity) = internal_pubkey.tap_tweak(secp, None);
        let addr = Address::p2tr_tweaked(output_key, Network::Bitcoin);
        let script_pubkey = addr.script_pubkey();
        Self {
            internal_pubkey,
            output_key,
            address: addr.to_string(),
            script_pubkey,
        }
    }

    pub fn internal_pubkey_hex(&self) -> String {
        hex::encode(self.internal_pubkey.serialize())
    }

    pub fn output_key_bytes(&self) -> [u8; 32] {
        self.output_key.serialize()
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn script_pubkey(&self) -> &ScriptBuf {
        &self.script_pubkey
    }
}

/// Derive the 32-byte BIP-341 Taproot output key `Q` for a 64-hex Nostr pubkey.
pub fn derive_nostr_taproot_output_key(pk_hex: &str) -> BtcResult<[u8; 32]> {
    Ok(NipBcTaprootWatchOnly::from_pubkey_hex(pk_hex)?.output_key_bytes())
}

/// Derive the mainnet BIP-341 Taproot address (`bc1p…`) for a 64-hex Nostr pubkey.
pub fn derive_nostr_taproot_address(pk_hex: &str) -> BtcResult<String> {
    Ok(NipBcTaprootWatchOnly::from_pubkey_hex(pk_hex)?.address)
}

/// Derive the 34-byte P2TR `scriptPubKey` (`[0x51, 0x20, Q[0..32]]`) for a 64-hex Nostr pubkey.
pub fn derive_nostr_taproot_script_pubkey(pk_hex: &str) -> BtcResult<[u8; 34]> {
    let q = derive_nostr_taproot_output_key(pk_hex)?;
    let mut spk = [0u8; 34];
    spk[0] = 0x51;
    spk[1] = 0x20;
    spk[2..34].copy_from_slice(&q);
    Ok(spk)
}

/// Local signing NIP-BC Taproot key derived from the user's 32-byte Nostr secret key (`nsec`).
///
/// Handles BIP-341 even-y internal key parity negation automatically via `Keypair::tap_tweak`.
pub struct NipBcTaprootKey {
    secret_key_bytes: Zeroizing<[u8; 32]>,
    watch_only: NipBcTaprootWatchOnly,
}

impl std::fmt::Debug for NipBcTaprootKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NipBcTaprootKey")
            .field("address", &self.watch_only.address)
            .field("secret_key", &"[REDACTED]")
            .finish()
    }
}

impl NipBcTaprootKey {
    /// Initialize a signing NIP-BC Taproot key from raw 32-byte Nostr secret key bytes.
    pub fn from_nostr_secret_key(sk_bytes: &[u8; 32]) -> BtcResult<Self> {
        let secp = secp_context();
        let mut kp = Keypair::from_seckey_slice(secp, sk_bytes)
            .map_err(|e| BtcError::InvalidKey(format!("invalid Nostr secret key: {e}")))?;
        let (internal_pubkey, _parity) = XOnlyPublicKey::from_keypair(&kp);
        kp.non_secure_erase();
        let watch_only = NipBcTaprootWatchOnly::from_internal_pubkey(internal_pubkey);
        Ok(Self {
            secret_key_bytes: Zeroizing::new(*sk_bytes),
            watch_only,
        })
    }

    /// Initialize from a 64-hex Nostr secret key string.
    pub fn from_nostr_secret_hex(sk_hex: &str) -> BtcResult<Self> {
        let raw = Zeroizing::new(
            hex::decode(sk_hex.trim())
                .map_err(|e| BtcError::InvalidKey(format!("invalid secret key hex: {e}")))?,
        );
        if raw.len() != 32 {
            return Err(BtcError::InvalidKey(format!(
                "secret key must be 32 bytes (got {})",
                raw.len()
            )));
        }
        let mut arr = Zeroizing::new([0u8; 32]);
        arr.copy_from_slice(&raw);
        Self::from_nostr_secret_key(&arr)
    }

    pub fn watch_only(&self) -> &NipBcTaprootWatchOnly {
        &self.watch_only
    }

    pub fn address(&self) -> &str {
        self.watch_only.address()
    }

    pub fn script_pubkey(&self) -> &ScriptBuf {
        self.watch_only.script_pubkey()
    }

    pub fn internal_pubkey(&self) -> XOnlyPublicKey {
        self.watch_only.internal_pubkey
    }

    pub fn output_key(&self) -> TweakedPublicKey {
        self.watch_only.output_key
    }

    /// Raw 32-byte untweaked Nostr secret key (needed for BIP-352 Silent Payment derivation).
    pub fn internal_secret_bytes(&self) -> &[u8; 32] {
        &self.secret_key_bytes
    }

    /// Build the BIP-341 key-path-tweaked [`TweakedKeypair`].
    pub fn tweaked_keypair(&self) -> BtcResult<TweakedKeypair> {
        let secp = secp_context();
        let kp = Keypair::from_seckey_slice(secp, self.secret_key_bytes.as_slice())
            .map_err(|e| BtcError::InvalidKey(format!("invalid secret key: {e}")))?;
        Ok(kp.tap_tweak(secp, None))
    }

    /// Sign a BIP-341 key-path [`TapSighash`] with `TapSighashType::Default` (64-byte Schnorr sig).
    pub fn sign_keypath_sighash(&self, sighash: &TapSighash) -> BtcResult<bitcoin::taproot::Signature> {
        let secp = secp_context();
        let tweaked = self.tweaked_keypair()?;
        let mut aux_rand = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(aux_rand.as_mut())
            .map_err(|e| BtcError::Crypto(format!("CSPRNG aux_rand failed: {e}")))?;
        let msg = Message::from_digest(*sighash.as_byte_array());
        let sig = secp.sign_schnorr_with_aux_rand(&msg, tweaked.as_keypair(), &aux_rand);
        let mut inner_kp = tweaked.to_keypair();
        inner_kp.non_secure_erase();

        // Self-verify against the expected output key before returning.
        secp.verify_schnorr(&sig, &msg, self.watch_only.output_key.as_x_only_public_key())
            .map_err(|e| BtcError::Crypto(format!("Taproot Schnorr self-verify failed: {e}")))?;

        Ok(bitcoin::taproot::Signature {
            signature: sig,
            sighash_type: TapSighashType::Default,
        })
    }

    /// Sign a BIP-341 key-path Taproot transaction input in-place, attaching the exact 64-byte
    /// Schnorr witness (`TapSighashType::Default`).
    pub fn sign_taproot_input(
        &self,
        tx: &mut Transaction,
        input_index: usize,
        prevouts: &[TxOut],
    ) -> BtcResult<bitcoin::taproot::Signature> {
        if input_index >= tx.input.len() || prevouts.len() != tx.input.len() {
            return Err(BtcError::InvalidTransaction(
                "Taproot input index or prevouts length mismatch".into(),
            ));
        }
        if prevouts[input_index].script_pubkey != self.watch_only.script_pubkey {
            return Err(BtcError::InvalidTransaction(
                "Prevout scriptPubKey does not match this NIP-BC Taproot address".into(),
            ));
        }
        let sighash = {
            let mut cache = SighashCache::new(&*tx);
            cache
                .taproot_key_spend_signature_hash(
                    input_index,
                    &Prevouts::All(prevouts),
                    TapSighashType::Default,
                )
                .map_err(|e| BtcError::Crypto(format!("Taproot sighash failed: {e}")))?
        };
        let sig = self.sign_keypath_sighash(&sighash)?;
        let sig_bytes = sig.to_vec();
        debug_assert_eq!(sig_bytes.len(), 64);
        tx.input[input_index].witness = Witness::from_slice(&[sig_bytes]);
        Ok(sig)
    }
}

/// Active NIP-BC Taproot wallet mode (watch-only vs local signing key).
#[derive(Debug)]
pub enum NipBcSignerMode {
    WatchOnly(NipBcTaprootWatchOnly),
    LocalKey(NipBcTaprootKey),
}

impl NipBcSignerMode {
    pub fn watch_only(&self) -> &NipBcTaprootWatchOnly {
        match self {
            Self::WatchOnly(w) => w,
            Self::LocalKey(k) => k.watch_only(),
        }
    }

    pub fn can_sign_locally(&self) -> bool {
        matches!(self, Self::LocalKey(_))
    }

    pub fn as_local_key(&self) -> Option<&NipBcTaprootKey> {
        match self {
            Self::WatchOnly(_) => None,
            Self::LocalKey(k) => Some(k),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::transaction::Version;
    use bitcoin::{Amount, OutPoint, Sequence, TxIn, Txid};
    use std::str::FromStr;

    #[test]
    fn taproot_derivation_matches_bip341_vector_and_signs_valid_64b_witness() {
        // BIP-341 vector #1
        let internal_hex = "d6889cb081036e0faefa3a35157ad71086b123b2b144b649798b494c300a961d";
        let watch = NipBcTaprootWatchOnly::from_pubkey_hex(internal_hex).unwrap();
        assert_eq!(
            watch.address(),
            "bc1p2wsldez5mud2yam29q22wgfh9439spgduvct83k3pm50fcxa5dps59h4z5"
        );
        assert_eq!(
            hex::encode(watch.output_key_bytes()),
            "53a1f6e454df1aa2776a2814a721372d6258050de330b3c6d10ee8f4e0dda343"
        );

        // Test signing with both an even-y and an odd-y internal Nostr secret key (d = 6 has double odd-y!)
        for sk_byte in [0x01u8, 0x06u8, 0x42u8] {
            let mut sk = [0u8; 32];
            sk[31] = sk_byte;
            let key = NipBcTaprootKey::from_nostr_secret_key(&sk).unwrap();
            let prevout = TxOut {
                value: Amount::from_sat(50_000),
                script_pubkey: key.script_pubkey().clone(),
            };
            let mut tx = Transaction {
                version: Version::TWO,
                lock_time: LockTime::ZERO,
                input: vec![TxIn {
                    previous_output: OutPoint::new(
                        Txid::from_str(&"11".repeat(32)).unwrap(),
                        0,
                    ),
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness: Witness::new(),
                }],
                output: vec![TxOut {
                    value: Amount::from_sat(49_000),
                    script_pubkey: key.script_pubkey().clone(),
                }],
            };

            let sig = key.sign_taproot_input(&mut tx, 0, &[prevout.clone()]).unwrap();
            assert_eq!(sig.sighash_type, TapSighashType::Default);
            assert_eq!(tx.input[0].witness.len(), 1);
            assert_eq!(tx.input[0].witness[0].len(), 64);

            // Independently verify BIP-341 Schnorr signature against output key Q
            let mut cache = SighashCache::new(&tx);
            let sighash = cache
                .taproot_key_spend_signature_hash(0, &Prevouts::All(&[prevout]), TapSighashType::Default)
                .unwrap();
            let msg = Message::from_digest(*sighash.as_byte_array());
            secp_context()
                .verify_schnorr(&sig.signature, &msg, key.output_key().as_x_only_public_key())
                .expect("Schnorr signature must verify against tweaked Taproot output key");
        }
    }
}
