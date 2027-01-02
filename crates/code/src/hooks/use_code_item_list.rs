//! The lists of issues and of pull requests: one repository's, and the
//! reader's own across all of them. What a page keeps for either — the
//! items, the load, the filters over them — is here, so the pages are the
//! frame around it.

use crate::components::code::item_list_view::{filter_items, is_closed, is_open, labels_of, CodeItem};
use crate::components::code::StatusFilter;
use crate::hooks::use_stale_guard::use_stale_guard;
use nostr::key::PublicKey;
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use std::future::Future;

/// The filters over a repository's list, as the bar over it reads and
/// changes them.
#[derive(Clone, Copy)]
pub struct ItemFilters {
    pub status: Signal<StatusFilter>,
    pub search: Signal<String>,
    /// The labels chosen, any of which an item must carry.
    pub selected_labels: Signal<Vec<String>>,
    pub open_count: Memo<usize>,
    pub closed_count: Memo<usize>,
    /// Every label on the list, each once.
    pub available_labels: Memo<Vec<String>>,
    /// Choose or drop `label`.
    pub toggle_label: Callback<String>,
}

impl PartialEq for ItemFilters {
    fn eq(&self, other: &Self) -> bool {
        self.status == other.status
            && self.search == other.search
            && self.selected_labels == other.selected_labels
            && self.open_count == other.open_count
            && self.closed_count == other.closed_count
            && self.available_labels == other.available_labels
    }
}

/// One repository's issues or pull requests, with the filters over them.
#[derive(Clone, Copy)]
pub struct CodeItemList<T: 'static> {
    /// All of them, as they came.
    pub items: Signal<Vec<T>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub filters: ItemFilters,
    /// The items that pass the filters.
    pub filtered: Memo<Vec<T>>,
    /// Load the list again.
    pub reload: Callback<()>,
}

impl<T> PartialEq for CodeItemList<T> {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
            && self.loading == other.loading
            && self.error == other.error
            && self.filters == other.filters
            && self.filtered == other.filtered
    }
}

/// The issues — or the pull requests — of the repository at `naddr`, read
/// with `fetch` once the client is up, and read again when the repository
/// changes or the reader asks. A load that lands after that is dropped as
/// the previous one's.
pub fn use_code_item_list<T, F, Fut>(naddr: &str, fetch: F) -> CodeItemList<T>
where
    T: CodeItem,
    F: Fn(String) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<Vec<T>, String>> + 'static,
{
    let mut items = use_signal(Vec::<T>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut status = use_signal(|| StatusFilter::Open);
    let mut search = use_signal(String::new);
    let mut selected_labels = use_signal(Vec::<String>::new);
    let load = use_stale_guard();
    let retry = use_stale_guard();

    // Reset user filters ONLY when switching to a different repository (not on reload).
    let naddr = naddr.to_string();
    let mut last_naddr = use_signal(|| naddr.clone());
    use_effect(use_reactive(&naddr, move |naddr| {
        let initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *nostr_client::USER_RELAYS_APPLIED.read();
        retry.track();
        let stamp = load.bump();
        let switched_repo = *last_naddr.peek() != naddr;
        if switched_repo {
            last_naddr.set(naddr.clone());
            items.set(Vec::new());
            selected_labels.set(Vec::new());
            status.set(StatusFilter::Open);
            search.set(String::new());
        }
        error.set(None);
        if !initialized || (has_signer && !user_relays_applied) {
            loading.set(true);
            return;
        }
        loading.set(true);
        let fetch = fetch.clone();
        spawn(async move {
            let result = fetch(naddr).await;
            if load.is_stale(stamp) {
                return;
            }
            match result {
                Ok(fetched) => {
                    items.set(fetched);
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    let filtered = use_memo(move || {
        filter_items(
            &items.read(),
            *status.read(),
            &search.read(),
            &selected_labels.read(),
        )
    });
    let open_count = use_memo(move || items.read().iter().filter(|item| is_open(item.status())).count());
    let closed_count =
        use_memo(move || items.read().iter().filter(|item| is_closed(item.status())).count());
    let available_labels = use_memo(move || labels_of(&items.read()));

    // A chosen label that the list no longer has is not a filter.
    use_effect(move || {
        let available = available_labels.read();
        let kept: Vec<String> = selected_labels
            .read()
            .iter()
            .filter(|label| available.contains(label))
            .cloned()
            .collect();
        if kept != *selected_labels.peek() {
            selected_labels.set(kept);
        }
    });

    let toggle_label = use_callback(move |label: String| {
        let mut labels = selected_labels.write();
        if labels.contains(&label) {
            labels.retain(|kept| *kept != label);
        } else {
            labels.push(label);
        }
    });
    let reload = use_callback(move |()| {
        retry.bump();
    });

    CodeItemList {
        items,
        loading,
        error,
        filters: ItemFilters {
            status,
            search,
            selected_labels,
            open_count,
            closed_count,
            available_labels,
            toggle_label,
        },
        filtered,
        reload,
    }
}

/// Which of the reader's lists a page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobalTab {
    /// The ones the reader created.
    Created,
    // NIP-34 uses p-tags for both assignment and mentions with no
    // protocol-level distinction, so a separate "Mentioned" tab would
    // duplicate "Assigned".
    /// The ones assigned to the reader.
    Assigned,
}

/// The status a page of the reader's items is narrowed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenClosed {
    Open,
    Closed,
}

/// The filters over the reader's list, as the page reads and changes them.
#[derive(Clone, Copy)]
pub struct GlobalFilters {
    pub tab: Signal<GlobalTab>,
    pub status: Signal<OpenClosed>,
    pub search: Signal<String>,
    /// The one label narrowed to, if any.
    pub label: Signal<Option<String>>,
    pub open_count: Memo<usize>,
    pub closed_count: Memo<usize>,
    /// Every label on the tab's items, each once.
    pub labels: Memo<Vec<String>>,
    /// Show `tab`, with no label chosen.
    pub choose_tab: Callback<GlobalTab>,
    /// Narrow to `label`, or to none.
    pub choose_label: Callback<Option<String>>,
}

impl PartialEq for GlobalFilters {
    fn eq(&self, other: &Self) -> bool {
        self.tab == other.tab
            && self.status == other.status
            && self.search == other.search
            && self.label == other.label
            && self.open_count == other.open_count
            && self.closed_count == other.closed_count
            && self.labels == other.labels
    }
}

/// The reader's own issues or pull requests, as the page reads them.
#[derive(Clone, Copy)]
pub struct CodeGlobalList<T: 'static> {
    pub loading: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub filters: GlobalFilters,
    /// The tab's items that pass the filters.
    pub filtered: Memo<Vec<T>>,
}

/// The reader's items — `fetch_created` for those they created and
/// `fetch_assigned` for those assigned to them, each asked for the pubkey
/// and a limit — read once the client is up and the reader is known, and
/// read again when either changes. A load that lands after that is dropped
/// as the previous one's.
pub fn use_code_global_list<T, FC, FutC, FA, FutA>(fetch_created: FC, fetch_assigned: FA) -> CodeGlobalList<T>
where
    T: CodeItem,
    FC: Fn(PublicKey, usize) -> FutC + Clone + 'static,
    FA: Fn(PublicKey, usize) -> FutA + Clone + 'static,
    FutC: Future<Output = Result<Vec<T>, String>> + 'static,
    FutA: Future<Output = Result<Vec<T>, String>> + 'static,
{
    let mut created = use_signal(Vec::<T>::new);
    let mut assigned = use_signal(Vec::<T>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut tab = use_signal(|| GlobalTab::Created);
    let status = use_signal(|| OpenClosed::Open);
    let search = use_signal(String::new);
    let mut label = use_signal(|| None::<String>);
    let load = use_stale_guard();

    let pubkey = auth_store::AUTH_STATE.read().pubkey.clone().unwrap_or_default();
    let initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let user_relays_applied = *nostr_client::USER_RELAYS_APPLIED.read();
    use_effect(use_reactive(
        (&pubkey, &initialized, &has_signer, &user_relays_applied),
        move |(pubkey, initialized, has_signer, user_relays_applied)| {
            let stamp = load.bump();
            created.set(Vec::new());
            assigned.set(Vec::new());
            label.set(None);
            error.set(None);
            if pubkey.is_empty() {
                loading.set(false);
                return;
            }
            if !initialized || (has_signer && !user_relays_applied) {
                loading.set(true);
                return;
            }
            loading.set(true);
            let fetch_created = fetch_created.clone();
            let fetch_assigned = fetch_assigned.clone();
            spawn(async move {
                let fetched = match PublicKey::from_hex(&pubkey) {
                    Ok(public_key) => {
                        let (own, assigned_to) = futures::join!(
                            fetch_created(public_key, 100),
                            fetch_assigned(public_key, 100)
                        );
                        (own, assigned_to)
                    }
                    Err(e) => (Err(format!("Invalid public key: {e}")), Ok(Vec::new())),
                };
                if load.is_stale(stamp) {
                    return;
                }
                let mut errors = Vec::new();
                match fetched.0 {
                    Ok(items) => created.set(items),
                    Err(e) => errors.push(format!("Created: {e}")),
                }
                match fetched.1 {
                    Ok(items) => assigned.set(items),
                    Err(e) => errors.push(format!("Assigned: {e}")),
                }
                if !errors.is_empty() {
                    error.set(Some(errors.join("; ")));
                }
                loading.set(false);
            });
        },
    ));

    let shown = use_memo(move || -> Vec<T> {
        match *tab.read() {
            GlobalTab::Created => created.read().clone(),
            GlobalTab::Assigned => assigned.read().clone(),
        }
    });
    let filtered = use_memo(move || {
        let status = match *status.read() {
            OpenClosed::Open => StatusFilter::Open,
            OpenClosed::Closed => StatusFilter::Closed,
        };
        let labels: Vec<String> = label.read().iter().cloned().collect();
        filter_items(&shown.read(), status, &search.read(), &labels)
    });
    let open_count =
        use_memo(move || shown.read().iter().filter(|item| is_open(item.status())).count());
    let closed_count =
        use_memo(move || shown.read().iter().filter(|item| is_closed(item.status())).count());
    let labels = use_memo(move || labels_of(&shown.read()));

    let choose_tab = use_callback(move |tab_chosen: GlobalTab| {
        label.set(None);
        tab.set(tab_chosen);
    });
    let choose_label = use_callback(move |label_chosen: Option<String>| label.set(label_chosen));

    CodeGlobalList {
        loading,
        error,
        filters: GlobalFilters {
            tab,
            status,
            search,
            label,
            open_count,
            closed_count,
            labels,
            choose_tab,
            choose_label,
        },
        filtered,
    }
}
