//! A repository page's copy of its repository: the load every page that
//! shows a repository's name, or checks who may change it, began with.

use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::fetch_repository;
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip34::Repository;
use dioxus::prelude::*;

/// The repository a page is about.
#[derive(Clone, Copy, PartialEq)]
pub struct CodeRepo {
    /// `None` until it loads; then what came back.
    pub loaded: Signal<Option<Result<Repository, String>>>,
    /// Read it again.
    pub reload: Callback<()>,
}

/// The repository at `naddr`, read once the client (and user relays if signed in)
/// are ready — and, when `signed_in_only`, only for a signed-in reader.
pub fn use_code_repo(naddr: &str, signed_in_only: bool) -> CodeRepo {
    let mut loaded = use_signal(|| None::<Result<Repository, String>>);
    let load = use_stale_guard();
    let retry = use_stale_guard();

    let naddr = naddr.to_string();
    use_effect(use_reactive(&naddr, move |naddr| {
        let initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *nostr_client::USER_RELAYS_APPLIED.read();
        let signed_in = auth_store::AUTH_STATE.read().is_authenticated;
        retry.track();
        let stamp = load.bump();
        loaded.set(None);
        if !initialized || (has_signer && !user_relays_applied) || (signed_in_only && !signed_in) {
            return;
        }
        spawn(async move {
            let result = fetch_repository(&naddr).await;
            if load.is_stale(stamp) {
                return;
            }
            loaded.set(Some(result));
        });
    }));

    let reload = use_callback(move |()| {
        retry.bump();
    });
    CodeRepo { loaded, reload }
}
