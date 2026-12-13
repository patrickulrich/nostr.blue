use nostr::nips::nip19::ToBech32;

use super::crypto;
use super::types::{
    BackupBundle, BackupEntry, GoogleAuthResult, RestoredBackup, ZeroizeString,
};

const BACKUP_FILE_PREFIX: &str = "nostrblue_backup_";
const BACKUP_FILE_SUFFIX: &str = ".bin";



#[allow(dead_code)]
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
    nostr::key::Keys::new(secret_key)
        .public_key()
        .to_bech32()
        .map_err(|e| e.to_string())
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

pub async fn list_cloud_backups(auth: &GoogleAuthResult) -> Result<Vec<BackupEntry>, String> {
    let files = list_raw(&auth.access_token).await?;
    let mut entries = Vec::new();
    for (file_id, name) in files {
        if let Some(npub) = npub_from_filename(&name) {
            entries.push(BackupEntry {
                file_id,
                npub,
                display_name: None,
                picture: None,
            });
        }
    }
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
    let envelope = crypto::seal_bundle_v2(&bundle, passphrase, &auth.sub)?;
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
    let bundle = crypto::open_envelope(&envelope, passphrase, &auth.sub)?;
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
    let envelope = crypto::seal_bundle_v2(bundle, passphrase, &auth.sub)?;
    let payload = crypto::encode_envelope_v2(&envelope)?;
    upload_raw(&auth.access_token, &npub, &payload).await
}

#[allow(dead_code)]
pub async fn delete_cloud_backup(file_id: &str, auth: &GoogleAuthResult) -> Result<(), String> {
    delete_raw(&auth.access_token, file_id).await
}

#[allow(unused_variables)]
async fn list_raw(access_token: &str) -> Result<Vec<(String, String)>, String> {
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

#[allow(dead_code)]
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
}
