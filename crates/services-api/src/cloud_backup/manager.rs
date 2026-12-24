use nostr::nips::nip19::ToBech32;

use super::crypto;
use super::types::{
    BackupBundle, BackupEntry, GoogleAuthResult, RestoredBackup, ZeroizeString,
};

const BACKUP_FILE_PREFIX: &str = "nostrblue_backup_";
const BACKUP_FILE_SUFFIX: &str = ".bin";



#[cfg(test)]
fn backup_filename(npub: &str) -> String {
    format!("{}{}{}", BACKUP_FILE_PREFIX, npub, BACKUP_FILE_SUFFIX)
}

fn npub_from_filename(name: &str) -> Option<String> {
    if name.starts_with(BACKUP_FILE_PREFIX) && name.ends_with(BACKUP_FILE_SUFFIX) {
        let npub = &name[BACKUP_FILE_PREFIX.len()..name.len() - BACKUP_FILE_SUFFIX.len()];
        if npub.starts_with("npub1") {
            return Some(npub.to_string());
        }
    }
    None
}

/// The bech32 npub of the key a backup is for; it names the file on Drive.
fn npub_for(nsec_hex: &str) -> Result<String, String> {
    let secret_key = nostr::key::SecretKey::from_hex(nsec_hex).map_err(|e| e.to_string())?;
    let Ok(npub) = nostr::key::Keys::new(secret_key).public_key().to_bech32();
    Ok(npub)
}

fn build_bundle(
    nsec_hex: &str,
    nwc_uri: Option<&str>,
    account_label: Option<&str>,
) -> BackupBundle {
    BackupBundle {
        nsec_hex: ZeroizeString(nsec_hex.to_string()),
        nwc_uri: nwc_uri.map(ZeroizeString::from),
        account_label: account_label.map(str::to_string),
        created_at: nostrblue_platform::timestamp::now_secs(),
    }
}

pub async fn google_sign_in() -> Result<GoogleAuthResult, String> {
    #[cfg(target_family = "wasm")]
    {
        super::web::google_sign_in().await
    }
    #[cfg(all(target_os = "android", feature = "mobile_platform"))]
    {
        tokio::task::spawn_blocking(|| super::android::google_sign_in())
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(
        target_family = "wasm",
        all(target_os = "android", feature = "mobile_platform")
    )))]
    {
        Err("Google sign-in not available on this platform".to_string())
    }
}

/// Pure helper that picks the winning backup entry per `npub` from a
/// `modified_time`-descending list of `(BackupEntry, is_v2)` candidates:
/// newest V2 strictly wins over any surviving legacy V1 file (`D8`).
fn select_preferred_entry_for_npub(mut candidates: Vec<(BackupEntry, bool)>) -> Option<BackupEntry> {
    candidates.sort_by(|(a, a_v2), (b, b_v2)| {
        b_v2.cmp(a_v2)
            .then_with(|| b.modified_time.cmp(&a.modified_time))
    });
    candidates.into_iter().next().map(|(e, _)| e)
}

pub async fn list_cloud_backups(auth: &GoogleAuthResult) -> Result<Vec<BackupEntry>, String> {
    let files = list_raw(&auth.access_token).await?;
    let mut by_npub: std::collections::BTreeMap<String, Vec<BackupEntry>> =
        std::collections::BTreeMap::new();
    for (file_id, name, modified_time) in files {
        if let Some(npub) = npub_from_filename(&name) {
            by_npub.entry(npub.clone()).or_default().push(BackupEntry {
                file_id,
                npub,
                modified_time,
                display_name: None,
                picture: None,
            });
        }
    }

    let mut entries = Vec::with_capacity(by_npub.len());
    for (_npub, mut group) in by_npub {
        group.sort_by(|a, b| b.modified_time.cmp(&a.modified_time));
        if group.len() == 1 {
            if let Some(only) = group.into_iter().next() {
                entries.push(only);
            }
        } else {
            // Multiple files exist for the same npub (e.g. a surviving legacy V1
            // alongside a newer V2). Probe envelopes so newest V2 strictly wins (`D8`).
            let mut candidates = Vec::with_capacity(group.len());
            for entry in group {
                let is_v2 = match download_raw(&auth.access_token, &entry.file_id).await {
                    Ok(payload) => crypto::parse_envelope(&payload)
                        .map(|env| !env.is_legacy())
                        .unwrap_or(false),
                    Err(_) => false,
                };
                candidates.push((entry, is_v2));
            }
            if let Some(best) = select_preferred_entry_for_npub(candidates) {
                entries.push(best);
            }
        }
    }
    entries.sort_by(|a, b| b.modified_time.cmp(&a.modified_time));
    Ok(entries)
}

/// Writes a passphrase-protected (V2) backup. The passphrase is never stored
/// or uploaded — it is the only thing that can open the file — so a blank or
/// too-short one is refused.
pub async fn backup_to_cloud_with_passphrase(
    nsec_hex: &str,
    nwc_uri: Option<&str>,
    account_label: Option<&str>,
    auth: &GoogleAuthResult,
    passphrase: &str,
) -> Result<(), String> {
    crypto::validate_passphrase(passphrase)?;
    let npub = npub_for(nsec_hex)?;
    let bundle = build_bundle(nsec_hex, nwc_uri, account_label);
    let envelope = crypto::seal_bundle_v2_async(
        bundle,
        ZeroizeString(passphrase.to_string()),
        auth.sub.clone(),
    )
    .await?;
    let payload = crypto::encode_envelope_v2(&envelope)?;
    upload_raw(&auth.access_token, &npub, &payload).await
}


/// Downloads and decrypts a backup, reporting whether the file was a legacy
/// V1 one (which has no passphrase and must be re-encrypted).
pub async fn restore_from_cloud_with_passphrase(
    file_id: &str,
    auth: &GoogleAuthResult,
    passphrase: &str,
) -> Result<RestoredBackup, String> {
    let payload = download_raw(&auth.access_token, file_id).await?;
    let envelope = crypto::parse_envelope(&payload)?;
    let legacy = envelope.is_legacy();
    let bundle = crypto::open_envelope_async(
        envelope,
        ZeroizeString(passphrase.to_string()),
        auth.sub.clone(),
    )
    .await?;
    Ok(RestoredBackup { bundle, legacy })
}


/// Re-encrypts an already-decrypted (legacy) payload as V2 under `passphrase`
/// and re-uploads it. The Drive upload replaces the file of the same name.
pub async fn reencrypt_cloud_backup(
    auth: &GoogleAuthResult,
    bundle: &BackupBundle,
    passphrase: &str,
) -> Result<(), String> {
    crypto::validate_passphrase(passphrase)?;
    let npub = npub_for(&bundle.nsec_hex)?;
    let envelope = crypto::seal_bundle_v2_async(
        bundle.clone(),
        ZeroizeString(passphrase.to_string()),
        auth.sub.clone(),
    )
    .await?;
    let payload = crypto::encode_envelope_v2(&envelope)?;
    upload_raw(&auth.access_token, &npub, &payload).await
}

pub async fn delete_cloud_backup(file_id: &str, auth: &GoogleAuthResult) -> Result<(), String> {
    delete_raw(&auth.access_token, file_id).await
}

#[allow(unused_variables)]
async fn list_raw(access_token: &str) -> Result<Vec<(String, String, Option<String>)>, String> {
    #[cfg(target_family = "wasm")]
    {
        super::web::list_backups(access_token).await
    }
    #[cfg(all(target_os = "android", feature = "mobile_platform"))]
    {
        let access_token = access_token.to_string();
        tokio::task::spawn_blocking(move || super::android::list_backups(&access_token))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(
        target_family = "wasm",
        all(target_os = "android", feature = "mobile_platform")
    )))]
    {
        Err("Not available on this platform".to_string())
    }
}

async fn upload_raw(access_token: &str, npub: &str, payload_b64: &str) -> Result<(), String> {
    #[cfg(target_family = "wasm")]
    {
        super::web::upload_backup(access_token, npub, payload_b64).await
    }
    #[cfg(all(target_os = "android", feature = "mobile_platform"))]
    {
        let access_token = access_token.to_string();
        let npub = npub.to_string();
        let payload_b64 = payload_b64.to_string();
        tokio::task::spawn_blocking(move || {
            super::android::upload_backup(&access_token, &npub, &payload_b64)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(
        target_family = "wasm",
        all(target_os = "android", feature = "mobile_platform")
    )))]
    {
        let _ = (access_token, npub, payload_b64);
        Err("Not available on this platform".to_string())
    }
}

async fn download_raw(access_token: &str, file_id: &str) -> Result<String, String> {
    #[cfg(target_family = "wasm")]
    {
        super::web::download_backup(access_token, file_id).await
    }
    #[cfg(all(target_os = "android", feature = "mobile_platform"))]
    {
        let access_token = access_token.to_string();
        let file_id = file_id.to_string();
        tokio::task::spawn_blocking(move || {
            super::android::download_backup(&access_token, &file_id)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(
        target_family = "wasm",
        all(target_os = "android", feature = "mobile_platform")
    )))]
    {
        let _ = (access_token, file_id);
        Err("Not available on this platform".to_string())
    }
}

async fn delete_raw(access_token: &str, file_id: &str) -> Result<(), String> {
    #[cfg(target_family = "wasm")]
    {
        super::web::delete_backup(access_token, file_id).await
    }
    #[cfg(all(target_os = "android", feature = "mobile_platform"))]
    {
        let access_token = access_token.to_string();
        let file_id = file_id.to_string();
        tokio::task::spawn_blocking(move || super::android::delete_backup(&access_token, &file_id))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(
        target_family = "wasm",
        all(target_os = "android", feature = "mobile_platform")
    )))]
    {
        let _ = (access_token, file_id);
        Err("Not available on this platform".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drives a future that resolves without ever awaiting (both compatibility
    /// shims do) — no runtime or Dioxus needed.
    fn poll_once<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut fut = std::pin::pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("future must resolve without awaiting"),
        }
    }

    fn auth() -> GoogleAuthResult {
        GoogleAuthResult {
            sub: "unit-test-sub".to_string(),
            access_token: ZeroizeString::from("token"),
        }
    }

    #[test]
    fn test_backup_filename() {
        assert_eq!(backup_filename("npub1abc"), "nostrblue_backup_npub1abc.bin");
    }

    #[test]
    fn test_npub_from_filename() {
        assert_eq!(
            npub_from_filename("nostrblue_backup_npub1abc.bin"),
            Some("npub1abc".to_string())
        );
        assert_eq!(npub_from_filename("other_file.bin"), None);
        assert_eq!(npub_from_filename("nostrblue_backup_hex123.bin"), None);
    }

    #[test]
    fn npub_for_names_the_file_after_the_key() {
        let npub =
            npub_for("3501454135014541350145413501453fefb02227e449e57cf4d3a3ce05378683").unwrap();
        assert!(npub.starts_with("npub1"), "{npub}");
        assert_eq!(
            backup_filename(&npub),
            format!("nostrblue_backup_{npub}.bin")
        );
        assert!(npub_for("not-hex").is_err());
        assert!(npub_for("").is_err());
    }

    #[test]
    fn build_bundle_keeps_secrets_as_zeroize_strings() {
        let bundle = build_bundle(
            "a".repeat(64).as_str(),
            Some("nostr+walletconnect://x"),
            None,
        );
        assert_eq!(&*bundle.nsec_hex, "a".repeat(64));
        assert_eq!(bundle.nwc_uri.as_deref(), Some("nostr+walletconnect://x"));
        assert!(bundle.account_label.is_none());
        assert!(!format!("{bundle:?}").contains("nostr+walletconnect://x"));

        let bare = build_bundle("b".repeat(64).as_str(), None, Some("label"));
        assert!(bare.nwc_uri.is_none());
        assert_eq!(bare.account_label.as_deref(), Some("label"));
    }

    /// The V1 write path is gone: without a passphrase nothing is written.

    #[test]
    fn passphrase_backup_refuses_blank_before_touching_the_network() {
        for blank in ["", "   "] {
            let err = poll_once(backup_to_cloud_with_passphrase(
                "3501454135014541350145413501453fefb02227e449e57cf4d3a3ce05378683",
                None,
                None,
                &auth(),
                blank,
            ))
            .unwrap_err();
            assert!(err.contains("required"), "{blank:?}: {err}");
        }
        let err = poll_once(backup_to_cloud_with_passphrase(
            "not-a-key",
            None,
            None,
            &auth(),
            "a-long-enough-passphrase",
        ))
        .unwrap_err();
        assert!(err.contains("secret key"), "{err}");
    }

    #[test]
    fn duplicate_npub_prefers_newest_v2_over_surviving_legacy_v1() {
        let entry = |id: &str, ts: &str| BackupEntry {
            file_id: id.to_string(),
            npub: "npub1same".to_string(),
            modified_time: Some(ts.to_string()),
            display_name: None,
            picture: None,
        };
        // Even if a legacy V1 somehow has a newer mtime, V2 strictly wins (`D8`).
        let winner = select_preferred_entry_for_npub(vec![
            (entry("v1-newer", "2026-12-24T10:00:00Z"), false),
            (entry("v2-older", "2026-12-20T10:00:00Z"), true),
            (entry("v2-newest", "2026-12-23T10:00:00Z"), true),
        ])
        .unwrap();
        assert_eq!(winner.file_id, "v2-newest");
    }
}
