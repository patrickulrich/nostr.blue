//! Marmot group / 1:1 avatar component supporting:
//! - `0x8002` encrypted Blossom group avatars (decrypted lazily via `MarmotUiPort`
//!   with proper object-URL revocation on unmount)
//! - `0x8007` external HTTPS avatar URLs (validated against SSRF targets)
//! - 1:1 peer `UserAvatar` fallback for unnamed 2-member groups
//! - Multi-member stacked avatar discs for named/unnamed groups

use dioxus::prelude::*;
use nostrblue_core::hooks::{use_mute_block_cache, use_stale_guard};
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_core::stores::{auth_store, media::blossom_store, profiles};
use nostrblue_icons::LockIcon;
use nostrblue_platform::download::{create_object_url, revoke_object_url};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::MarmotGroupSummary;
use nostrblue_shared_ui::components::UserAvatar;

use super::media_attachment::is_url_on_trusted_blossom_origin;
use super::message_index::{is_safe_group_avatar_url, withholds_remote_fetches};

#[component]
pub fn MarmotGroupAvatar(
    group: MarmotGroupSummary,
    our_pubkey_hex: String,
    #[props(default = "w-10 h-10".to_string())] size_class: String,
) -> Element {
    let mut decrypted_src: Signal<Option<(String, bool)>> = use_signal(|| None);
    let stale = use_stale_guard();
    let (_, blocked_users_sig, _) = use_mute_block_cache();
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    let blocked_users = blocked_users_sig.read().clone();
    let withheld = withholds_remote_fetches(
        &group,
        &our_pubkey_hex,
        None,
        blocked_users.as_deref(),
        is_auth,
    );
    let trusted_servers = blossom_store::get_servers();
    let enc_avatar_origin_trusted = group.blossom_endpoints.is_empty()
        || group
            .blossom_endpoints
            .iter()
            .all(|ep| is_url_on_trusted_blossom_origin(ep, &trusted_servers));
    let allow_enc_avatar_fetch = !withheld && enc_avatar_origin_trusted;

    let gid = group.mls_group_id_hex.clone();
    let enc_hash = group.encrypted_avatar_hash_hex.clone();

    use_drop(move || {
        if let Some((url, is_obj)) = decrypted_src.peek().clone()
            && is_obj
        {
            revoke_object_url(Some(&url));
        }
    });

    use_effect(use_reactive(
        (&gid, &enc_hash, &allow_enc_avatar_fetch),
        move |(group_id, hash_opt, allowed)| {
            if !allowed || hash_opt.as_deref().is_none_or(|h| h.trim().is_empty()) {
                if let Some((prev, is_obj)) = decrypted_src.write().take()
                    && is_obj
                {
                    revoke_object_url(Some(&prev));
                }
                return;
            }
            let stamp = stale.bump();
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    return;
                };
                if let Ok(Some(avatar)) = port.fetch_and_decrypt_group_avatar(group_id).await {
                    if stale.is_stale(stamp) {
                        return;
                    }
                    let next = if let Some(url) = create_object_url(&avatar.bytes, &avatar.mime_type) {
                        (url, true)
                    } else {
                        use base64::Engine as _;
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&avatar.bytes);
                        (format!("data:{};base64,{b64}", avatar.mime_type), false)
                    };
                    if let Some((prev, is_obj)) = decrypted_src.write().replace(next)
                        && is_obj
                    {
                        revoke_object_url(Some(&prev));
                    }
                }
            });
        },
    ));

    // 1. Decrypted 0x8002 encrypted Blossom avatar (only when allowed by privacy wall)
    if !withheld
        && let Some((blob_url, _)) = decrypted_src.read().clone()
    {
        return rsx! {
            img {
                src: "{blob_url}",
                alt: "{group.name}",
                class: "{size_class} rounded-full object-cover border border-border/60 shrink-0",
            }
        };
    }

    // 2. Safe 0x8007 HTTPS URL avatar (strictly gated on trusted Blossom origin & privacy wall)
    if !withheld
        && let Some(ref url) = group.avatar_url
        && is_safe_group_avatar_url(url)
        && is_url_on_trusted_blossom_origin(url, &trusted_servers)
    {
        return rsx! {
            UserAvatar {
                picture: Some(url.clone()),
                name: group.name.clone(),
                class: format!("{size_class} rounded-full"),
                alt: group.name.clone(),
            }
        };
    }

    // 3. 1:1 peer avatar ONLY for *unnamed* 2-member groups when privacy wall allows
    let others: Vec<String> = group
        .members
        .iter()
        .filter(|pk| our_pubkey_hex.is_empty() || !pk.eq_ignore_ascii_case(&our_pubkey_hex))
        .cloned()
        .collect();

    if !withheld && others.len() == 1 && group.name.trim().is_empty() {
        let peer = &others[0];
        let profile = profiles::get_cached_profile_tracked(peer);
        let name = profile
            .as_ref()
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| truncate_pubkey(peer));
        let picture = profile.as_ref().and_then(|p| p.picture.clone());
        return rsx! {
            UserAvatar {
                picture,
                name,
                class: format!("{size_class} rounded-full"),
                author_pubkey: Some(peer.clone()),
            }
        };
    }

    // 4. Multi-member monogram / encrypted shield disc
    let initial = group
        .name
        .trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect::<String>());
    rsx! {
        div {
            class: "{size_class} rounded-full bg-emerald-500/15 border border-emerald-500/30 text-emerald-600 dark:text-emerald-400 font-bold text-sm flex items-center justify-center shrink-0",
            if let Some(letter) = initial {
                span { "{letter}" }
            } else {
                LockIcon { class: "w-4 h-4".to_string() }
            }
        }
    }
}
