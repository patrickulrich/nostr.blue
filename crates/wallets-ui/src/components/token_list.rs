use crate::components::icons::{
    ChevronDownIcon, ChevronRightAltIcon, InfoIcon, RefreshIcon, TrashIcon, WalletIcon, XIcon,
};
use crate::stores::cashu;
use crate::stores::cashu::{
    normalize_mint_url, MintInfoDisplay, ProofState, TokenData, WalletTokensStoreStoreExt,
};
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_amount, format_cashu_unit_label, is_auth_unit,
    normalize_cashu_unit,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

#[component]
fn MintRow(
    mint_url: String,
    tokens_for_mint: Rc<Vec<TokenData>>,
    is_expanded: bool,
    on_toggle: EventHandler<()>,
) -> Element {
    let mut is_cleaning = use_signal(|| false);
    let mut cleanup_message = use_signal(|| Option::<String>::None);
    let mut is_removing = use_signal(|| false);
    let mut show_confirm = use_signal(|| false);
    let mut remove_error = use_signal(|| Option::<String>::None);
    let mut show_mint_info = use_signal(|| false);
    let mut mint_info = use_signal(|| Option::<MintInfoDisplay>::None);
    let mut mint_info_loading = use_signal(|| false);
    let mut mint_info_error = use_signal(|| Option::<String>::None);

    let mut per_unit_map: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for token in tokens_for_mint.iter() {
        let unit = normalize_cashu_unit(&token.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        let spendable = token
            .proofs
            .iter()
            .filter(|p| p.state == ProofState::Unspent)
            .map(|p| p.amount)
            .fold(0u64, u64::saturating_add);
        let pending = token
            .proofs
            .iter()
            .filter(|p| p.state.is_pending())
            .map(|p| p.amount)
            .fold(0u64, u64::saturating_add);
        if spendable > 0 || pending > 0 {
            let entry = per_unit_map.entry(unit).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(spendable);
            entry.1 = entry.1.saturating_add(pending);
        }
    }
    let mut unit_balances: Vec<(String, u64, u64)> = per_unit_map
        .into_iter()
        .map(|(u, (s, p))| (u, s, p))
        .collect();
    unit_balances.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    let funded_spendable: Vec<(String, u64)> = unit_balances
        .iter()
        .filter(|(_, s, _)| *s > 0)
        .map(|(u, s, _)| (u.clone(), *s))
        .collect();
    let pending_units: Vec<(String, u64)> = unit_balances
        .iter()
        .filter(|(_, _, p)| *p > 0)
        .map(|(u, _, p)| (u.clone(), *p))
        .collect();
    let primary_balance_str = funded_spendable
        .first()
        .map(|(u, amt)| format_cashu_amount(*amt, u))
        .unwrap_or_else(|| format_cashu_amount(0, "sat"));
    let secondary_balances: Vec<String> = funded_spendable
        .iter()
        .skip(1)
        .map(|(u, amt)| format_cashu_amount(*amt, u))
        .collect();
    let proof_count: usize = tokens_for_mint
        .iter()
        .flat_map(|t| &t.proofs)
        .filter(|p| p.state == ProofState::Unspent)
        .count();

    rsx! {
        div {
            class: "bg-card border border-border/70 rounded-2xl overflow-hidden shadow-xs",
            button {
                r#type: "button",
                class: "w-full px-4 py-3.5 flex items-center justify-between hover:bg-accent/50 transition text-left cursor-pointer",
                onclick: move |_| on_toggle.call(()),
                div { class: "flex-1 min-w-0",
                    div {
                        class: "font-semibold text-sm text-foreground truncate",
                        title: "{mint_url}",
                        "{shorten_mint_url(&mint_url)}"
                    }
                    div { class: "text-xs text-muted-foreground mt-0.5 tabular-nums", "{proof_count} proofs" }
                }
                div { class: "flex items-center gap-3 shrink-0",
                    div { class: "text-right space-y-0.5",
                        div { class: "font-bold text-sm text-foreground font-mono tabular-nums",
                            "{primary_balance_str}"
                        }
                        if !secondary_balances.is_empty() {
                            div { class: "flex flex-wrap justify-end gap-1",
                                for extra in secondary_balances.iter() {
                                    span {
                                        key: "mint-bal-{mint_url}-{extra}",
                                        class: "px-1.5 py-0.5 rounded-full bg-muted text-[10px] font-semibold font-mono tabular-nums text-foreground",
                                        "+ {extra}"
                                    }
                                }
                            }
                        }
                        for (p_unit, p_amt) in pending_units.iter() {
                            div {
                                key: "mint-pend-{mint_url}-{p_unit}",
                                class: "text-[11px] text-amber-600 dark:text-amber-400 font-mono tabular-nums",
                                "+{format_cashu_amount(*p_amt, p_unit)} pending"
                            }
                        }
                    }
                    div { class: "text-muted-foreground",
                        if is_expanded {
                            ChevronDownIcon { class: "w-4 h-4".to_string() }
                        } else {
                            ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }
            if is_expanded {
                div { class: "border-t border-border/70",
                    if tokens_for_mint.is_empty() {
                        div { class: "px-4 py-6 text-center",
                            p { class: "text-muted-foreground text-sm", "No tokens for this mint" }
                            p { class: "text-xs text-muted-foreground mt-1",
                                "You can remove this mint or deposit tokens to it."
                            }
                        }
                    }
                    for (i, token) in tokens_for_mint.iter().enumerate() {
                        div {
                            key: "{token.event_id}",
                            class: if i > 0 { "border-t border-border/50 px-4 py-3" } else { "px-4 py-3" },
                            div { class: "flex items-start justify-between mb-2",
                                div { class: "flex items-center gap-1.5 text-xs font-medium text-muted-foreground",
                                    span { "Token Event" }
                                    if normalize_cashu_unit(&token.unit) != "sat" {
                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-foreground font-mono text-[10px] font-semibold",
                                            "{format_cashu_unit_label(&token.unit)}"
                                        }
                                    }
                                }
                                div { class: "text-xs font-mono text-muted-foreground",
                                    "{truncate_string(&token.event_id, 12)}…"
                                }
                            }
                            div { class: "space-y-1.5",
                                for (proof_idx, proof) in token.proofs.iter().enumerate() {
                                    div {
                                        key: "{proof_idx}",
                                        class: "bg-muted/40 border border-border/50 rounded-xl p-2.5 text-xs",
                                        div { class: "flex justify-between items-center gap-2",
                                            div { class: "font-mono text-muted-foreground flex items-center gap-1.5",
                                                span { "Proof #{proof_idx + 1}" }
                                                if proof.state != ProofState::Unspent {
                                                    span { class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-600 dark:text-amber-400 font-sans text-[10px] font-medium",
                                                        {match proof.state {
                                                            ProofState::Unspent => "Unspent",
                                                            ProofState::Pending => "Pending",
                                                            ProofState::Reserved => "Reserved",
                                                            ProofState::PendingSpent => "Pending Spent",
                                                            ProofState::Spent => "Spent",
                                                        }}
                                                    }
                                                }
                                            }
                                            div { class: "font-bold text-foreground font-mono tabular-nums",
                                                "{format_cashu_amount(proof.amount, &token.unit)}"
                                            }
                                        }
                                        div { class: "mt-1 text-muted-foreground truncate font-mono text-[11px]",
                                            "ID: {&proof.id}"
                                        }
                                    }
                                }
                            }
                            {
                                let token_total: u64 = token
                                    .proofs
                                    .iter()
                                    .map(|p| p.amount)
                                    .fold(0u64, u64::saturating_add);
                                rsx! {
                                    div { class: "mt-2.5 text-xs text-muted-foreground font-mono tabular-nums",
                                        "Total: {format_cashu_amount(token_total, &token.unit)} · {token.proofs.len()} proofs"
                                    }
                                }
                            }
                        }
                    }
                    if *show_mint_info.read() {
                        div { class: "px-4 py-3.5 border-t border-border/70 bg-blue-500/8",
                            if *mint_info_loading.read() {
                                div { class: "flex items-center justify-center gap-2 py-2",
                                    RefreshIcon { class: "animate-spin h-4 w-4 text-blue-500".to_string() }
                                    span { class: "text-xs text-muted-foreground",
                                        "Loading mint info…"
                                    }
                                }
                            }
                            if let Some(err) = mint_info_error.read().as_ref() {
                                div { class: "text-xs text-destructive text-center py-2",
                                    "Error: {err}"
                                }
                            }
                            if let Some(info) = mint_info.read().as_ref() {
                                div { class: "space-y-2",
                                    div { class: "flex items-center justify-between",
                                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-blue-600 dark:text-blue-400",
                                            "Mint Information"
                                        }
                                        button {
                                            r#type: "button",
                                            aria_label: "Close mint info",
                                            class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                            onclick: move |_| show_mint_info.set(false),
                                            XIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                    div { class: "flex justify-between text-sm",
                                        if let Some(name) = &info.name {
                                            span { class: "font-semibold text-foreground", "{name}" }
                                        } else {
                                            span { class: "text-muted-foreground", "Unknown Mint" }
                                        }
                                        if let Some(version) = &info.version {
                                            span { class: "text-xs text-muted-foreground font-mono",
                                                "v{version}"
                                            }
                                        }
                                    }
                                    if let Some(desc) = &info.description {
                                        div { class: "text-xs text-muted-foreground", "{desc}" }
                                    }
                                    if let Some(desc_long) = &info.description_long {
                                        if info.description.as_ref() != Some(desc_long) {
                                            div { class: "text-xs text-muted-foreground mt-1 bg-background/60 border border-border/50 rounded-xl p-2.5",
                                                "{desc_long}"
                                            }
                                        }
                                    }
                                    if !info.supported_nuts.is_empty() {
                                        div { class: "text-xs",
                                            span { class: "text-muted-foreground", "NUTs: " }
                                            span { class: "font-mono text-foreground",
                                                {info.supported_nuts.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")}
                                            }
                                        }
                                    }
                                    {
                                        let units: Vec<String> = info
                                            .supported_units
                                            .iter()
                                            .map(|u| normalize_cashu_unit(u))
                                            .filter(|u| !is_auth_unit(u))
                                            .collect();
                                        rsx! {
                                            if !units.is_empty() {
                                                div { class: "flex flex-wrap items-center gap-1 text-xs",
                                                    span { class: "text-muted-foreground", "Units:" }
                                                    for u in units.iter() {
                                                        span {
                                                            key: "info-unit-{mint_url}-{u}",
                                                            class: "px-1.5 py-0.5 rounded-full border border-border bg-background font-mono text-[11px] font-semibold text-foreground",
                                                            "{format_cashu_unit_label(u)}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(motd) = &info.motd {
                                        div { class: "text-xs italic bg-background/60 border border-border/50 rounded-xl p-2.5 mt-2 text-foreground/90",
                                            "{motd}"
                                        }
                                    }
                                    if !info.contact.is_empty() {
                                        div { class: "text-xs text-muted-foreground mt-2",
                                            for (method, contact_info) in info.contact.iter() {
                                                span { "{method}: {contact_info} " }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "px-4 py-3 border-t border-border/70 bg-muted/25 flex flex-wrap gap-2",
                        button {
                            r#type: "button",
                            aria_label: "Mint info",
                            title: "Mint info",
                            class: if *mint_info_loading.read() {
                                "px-3 py-2 text-xs font-semibold bg-blue-500 text-white rounded-xl opacity-50 cursor-not-allowed inline-flex items-center gap-1.5"
                            } else if *show_mint_info.read() {
                                "px-3 py-2 text-xs font-semibold bg-blue-600 text-white rounded-xl inline-flex items-center gap-1.5 cursor-pointer"
                            } else {
                                "px-3 py-2 text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 rounded-xl transition inline-flex items-center gap-1.5 cursor-pointer"
                            },
                            disabled: *mint_info_loading.read(),
                            onclick: {
                                let mint_url_clone = mint_url.clone();
                                move |_| {
                                    if *show_mint_info.read() {
                                        show_mint_info.set(false);
                                    } else {
                                        show_mint_info.set(true);
                                        if mint_info.read().is_none() {
                                            let mint_url = mint_url_clone.clone();
                                            mint_info_loading.set(true);
                                            mint_info_error.set(None);
                                            spawn(async move {
                                                match cashu::get_mint_info(&mint_url).await {
                                                    Ok(info) => {
                                                        mint_info.set(Some(info));
                                                        mint_info_loading.set(false);
                                                    }
                                                    Err(e) => {
                                                        mint_info_error.set(Some(e));
                                                        mint_info_loading.set(false);
                                                    }
                                                }
                                            });
                                        }
                                    }
                                }
                            },
                            InfoIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Info" }
                        }
                        div { class: "flex-1 min-w-[110px]",
                            button {
                                r#type: "button",
                                class: if *is_cleaning.read() {
                                    "w-full px-3 py-2 text-xs font-semibold bg-muted text-muted-foreground rounded-xl opacity-50 cursor-not-allowed"
                                } else {
                                    "w-full px-3 py-2 text-xs font-semibold bg-card border border-border hover:bg-accent text-foreground rounded-xl transition cursor-pointer"
                                },
                                disabled: *is_cleaning.read(),
                                onclick: {
                                    let mint_url_clone = mint_url.clone();
                                    move |_| {
                                        let mint_url = mint_url_clone.clone();
                                        is_cleaning.set(true);
                                        cleanup_message.set(None);
                                        let session_gen = crate::stores::auth_store::session_generation();
                                        crate::platform::spawn::spawn_forever_catch_unwind("cashu_cleanup_spent_proofs", async move {
                                            let outcome = cashu::cleanup_spent_proofs(mint_url).await;
                                            if !crate::stores::auth_store::session_current(session_gen) {
                                                return;
                                            }
                                            match outcome {
                                                Ok((count, amount)) if count > 0 => {
                                                    let summary = if amount > 0 {
                                                        format!(
                                                            "Cleaned {count} proofs ({})",
                                                            format_cashu_amount(amount, "sat")
                                                        )
                                                    } else {
                                                        format!("Cleaned {count} spent proof(s)")
                                                    };
                                                    let _ = cleanup_message.try_write().map(|mut w| {
                                                        *w = Some(summary);
                                                    });
                                                }
                                                Ok(_) => {
                                                    let _ = cleanup_message.try_write().map(|mut w| {
                                                        *w = Some("No spent proofs found".to_string());
                                                    });
                                                }
                                                Err(e) => {
                                                    let _ = cleanup_message.try_write().map(|mut w| {
                                                        *w = Some(format!("Error: {e}"));
                                                    });
                                                }
                                            }
                                            let _ = is_cleaning.try_write().map(|mut w| *w = false);
                                        });
                                    }
                                },
                                if *is_cleaning.read() {
                                    "Cleaning…"
                                } else {
                                    "Cleanup Spent"
                                }
                            }
                            if let Some(msg) = cleanup_message.read().as_ref() {
                                div { class: "mt-1 text-[11px] text-center text-muted-foreground",
                                    "{msg}"
                                }
                            }
                        }
                        div { class: "flex-1 min-w-[120px]",
                            if *show_confirm.read() {
                                div { class: "flex flex-col gap-2",
                                    p { class: "text-xs text-destructive text-center font-medium",
                                        "Remove all tokens from this mint?"
                                    }
                                    if let Some(error) = remove_error.read().as_ref() {
                                        div { class: "text-xs text-destructive text-center bg-destructive/10 border border-destructive/25 rounded-lg p-2",
                                            "Failed: {error}"
                                        }
                                    }
                                    div { class: "flex gap-2",
                                        button {
                                            r#type: "button",
                                            class: "flex-1 px-3 py-1.5 text-xs font-semibold bg-destructive hover:bg-destructive/90 text-white rounded-xl transition cursor-pointer disabled:opacity-50",
                                            onclick: {
                                                let mint_url_clone = mint_url.clone();
                                                move |_| {
                                                    let mint_url = mint_url_clone.clone();
                                                    is_removing.set(true);
                                                    remove_error.set(None);
                                                    let session_gen = crate::stores::auth_store::session_generation();
                                                    crate::platform::spawn::spawn_forever_catch_unwind("cashu_remove_mint", async move {
                                                        let outcome = cashu::remove_mint(&mint_url).await;
                                                        if !crate::stores::auth_store::session_current(session_gen) {
                                                            return;
                                                        }
                                                        match outcome {
                                                            Ok((count, amount)) => {
                                                                log::info!(
                                                                    "Removed mint: {} events, {} sats",
                                                                    count,
                                                                    amount
                                                                );
                                                                let _ = is_removing.try_write().map(|mut w| *w = false);
                                                                let _ = show_confirm.try_write().map(|mut w| *w = false);
                                                                let _ = remove_error.try_write().map(|mut w| *w = None);
                                                            }
                                                            Err(e) => {
                                                                log::error!("Failed to remove mint: {}", e);
                                                                let _ = is_removing.try_write().map(|mut w| *w = false);
                                                                let _ = remove_error.try_write().map(|mut w| *w = Some(e.to_string()));
                                                            }
                                                        }
                                                    });
                                                }
                                            },
                                            disabled: *is_removing.read(),
                                            if *is_removing.read() {
                                                "Removing…"
                                            } else {
                                                "Remove"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "flex-1 px-3 py-1.5 text-xs font-medium bg-card border border-border hover:bg-accent rounded-xl transition cursor-pointer",
                                            onclick: move |_| {
                                                show_confirm.set(false);
                                                remove_error.set(None);
                                            },
                                            "Cancel"
                                        }
                                    }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "w-full px-3 py-2 text-xs font-semibold bg-destructive/12 hover:bg-destructive/20 text-destructive border border-destructive/25 rounded-xl transition inline-flex items-center justify-center gap-1.5 cursor-pointer",
                                    onclick: move |_| {
                                        show_confirm.set(true);
                                        remove_error.set(None);
                                    },
                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Remove Mint" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn TokenList() -> Element {
    let tokens = cashu::WALLET_TOKENS.resolve();
    let mut expanded_mints = use_signal(std::collections::HashSet::<String>::new);
    let grouped_mints = use_memo(move || {
        let tokens = cashu::WALLET_TOKENS.resolve();
        let data = tokens.data();
        let tokens_data = data.read();
        let mut tokens_by_mint: HashMap<String, Vec<TokenData>> = HashMap::new();
        for token in tokens_data.iter() {
            let normalized_url = normalize_mint_url(&token.mint);
            tokens_by_mint
                .entry(normalized_url)
                .or_default()
                .push(token.clone());
        }
        let wallet_mints = cashu::get_mints();
        for mint_url in wallet_mints {
            let normalized_url = normalize_mint_url(&mint_url);
            tokens_by_mint.entry(normalized_url).or_default();
        }
        let mut sorted_mints: Vec<(String, Rc<Vec<TokenData>>)> = tokens_by_mint
            .into_iter()
            .map(|(mint_url, tokens_vec)| (mint_url, Rc::new(tokens_vec)))
            .collect();
        sorted_mints.sort_compact_by(|a, b| {
            let key = |tokens: &[TokenData]| -> (bool, u64, usize) {
                let mut sat_balance = 0u64;
                let mut non_sat_units: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                for t in tokens {
                    let u = normalize_cashu_unit(&t.unit);
                    if is_auth_unit(&u) {
                        continue;
                    }
                    let sum: u64 = t
                        .proofs
                        .iter()
                        .filter(|p| p.state == ProofState::Unspent)
                        .map(|p| p.amount)
                        .fold(0u64, u64::saturating_add);
                    if sum > 0 {
                        if u == "sat" {
                            sat_balance = sat_balance.saturating_add(sum);
                        } else {
                            non_sat_units.insert(u);
                        }
                    }
                }
                let has_any = sat_balance > 0 || !non_sat_units.is_empty();
                (has_any, sat_balance, non_sat_units.len())
            };
            let ka = key(&a.1);
            let kb = key(&b.1);
            kb.0.cmp(&ka.0)
                .then_with(|| kb.1.cmp(&ka.1))
                .then_with(|| kb.2.cmp(&ka.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        sorted_mints
    });

    let has_tokens = !tokens.data().read().is_empty();
    let has_mints = !cashu::get_mints().is_empty();

    if !has_tokens && !has_mints {
        return rsx! {
            div { class: "bg-card border border-border/70 rounded-2xl p-8 text-center shadow-xs",
                div { class: "w-12 h-12 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mx-auto mb-3",
                    WalletIcon { class: "w-5 h-5".to_string() }
                }
                p { class: "text-sm font-semibold text-foreground", "No tokens yet" }
                p { class: "text-xs text-muted-foreground mt-1",
                    "Add a mint or receive ecash tokens to get started."
                }
            }
        };
    }

    rsx! {
        div { class: "flex flex-col gap-3",
            for (mint_url, tokens_for_mint) in grouped_mints.read().iter() {
                {
                    let mint_url = mint_url.clone();
                    let tokens_rc = tokens_for_mint.clone();
                    let is_expanded = expanded_mints.read().contains(&mint_url);
                    rsx! {
                        MintRow {
                            key: "{mint_url}",
                            mint_url: mint_url.clone(),
                            tokens_for_mint: tokens_rc,
                            is_expanded,
                            on_toggle: move |_| {
                                let mut expanded = expanded_mints.write();
                                if expanded.contains(&mint_url) {
                                    expanded.remove(&mint_url);
                                } else {
                                    expanded.insert(mint_url.clone());
                                }
                            },
                        }
                    }
                }
            }
        }
    }
}

fn truncate_string(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        s
    } else {
        let mut end = max_len;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }
}

fn shorten_mint_url(url: &str) -> String {
    if url.is_empty() {
        return "Unknown mint".to_string();
    }
    let url = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    if url.is_empty() {
        return "Unknown mint".to_string();
    }
    if url.len() > 40 {
        format!("{}…", truncate_string(url, 37))
    } else {
        url.to_string()
    }
}
