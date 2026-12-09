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

/// The repository at `naddr`, read once the client is up — and, when
/// `signed_in_only`, only for a signed-in reader — and read again when the
/// address changes or the reader signs in or asks again. A load that lands
/// after that is dropped as the previous one's.
pub fn use_code_repo(naddr: &str, signed_in_only: bool) -> CodeRepo {
    let mut loaded = use_signal(|| None::<Result<Repository, String>>);
    let load = use_stale_guard();
    let retry = use_stale_guard();

    // Owned for the dependency: it is compared with the last one on every render.
    let naddr = naddr.to_string();
    use_effect(use_reactive(&naddr, move |naddr| {
        let initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let signed_in = auth_store::AUTH_STATE.read().is_authenticated;
        retry.track();
        let stamp = load.bump();
        loaded.set(None);
        if !initialized || (signed_in_only && !signed_in) {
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
