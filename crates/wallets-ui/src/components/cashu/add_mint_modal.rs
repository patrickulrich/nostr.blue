use crate::stores::cashu;
use crate::stores::cashu::MintInfoDisplay;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{format_cashu_unit_label, is_auth_unit, normalize_cashu_unit};
use url::Url;
use crate::components::icons::{CheckCircleIcon, PlusIcon, XCircleIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
#[component]
pub fn CashuAddMintModal(
    on_close: EventHandler<()>,
    on_mint_added: EventHandler<String>,
) -> Element {
    let open = use_signal(|| true);
    let mut mint_url = use_signal(String::new);
    let mut is_checking = use_signal(|| false);
    let mut is_adding = use_signal(|| false);
    let mut mint_info = use_signal(|| Option::<MintInfoDisplay>::None);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut is_confirmed = use_signal(|| false);
    let on_check_mint = move |_| {
        let url = mint_url.read().clone().trim().to_string();
        if url.is_empty() {
            error_message.set(Some("Please enter a mint URL".to_string()));
            return;
        }
        let parsed_url = match Url::parse(&url) {
            Ok(url) => url,
            Err(_) => {
                error_message.set(Some("Please enter a valid mint URL".to_string()));
                return;
            }
        };
        if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
            error_message.set(Some(
                "Mint URL must not include embedded credentials".to_string(),
            ));
            return;
        }
        // Plain http is for loopback mints only; the canonical classification
        // also recognizes `[::1]`, which the former `matches!` on the host
        // string never did (it is serialized with brackets).
        let is_loopback_http =
            parsed_url.scheme() == "http" && crate::utils::validation::is_loopback_host(&parsed_url);
        if parsed_url.scheme() != "https" && !is_loopback_http {
            error_message.set(Some(
                "URL must start with https:// (or http:// for localhost, 127.0.0.1, or ::1)"
                    .to_string(),
            ));
            return;
        }
        is_checking.set(true);
        error_message.set(None);
        mint_info.set(None);
        spawn(async move {
            match cashu::get_mint_info(&url).await {
                Ok(info) => {
                    mint_info.set(Some(info));
                    is_checking.set(false);
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to connect: {}", e)));
                    is_checking.set(false);
                }
            }
        });
    };
    let on_add_mint = move |_| {
        let url = mint_url.read().clone().trim().to_string();
        is_adding.set(true);
        error_message.set(None);
        spawn(async move {
            match cashu::add_mint(&url).await {
                Ok(_) => {
                    is_confirmed.set(true);
                    is_adding.set(false);
                    on_mint_added.call(url);
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to add mint: {}", e)));
                    is_adding.set(false);
                }
            }
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            on_close: move |_| {
                if !*is_checking.read() && !*is_adding.read() {
                on_close.call(());
                }
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                    PlusIcon { class: "w-5 h-5 text-blue-500".to_string() }
                    "Add Mint"
                }
                if !*is_checking.read() && !*is_adding.read() {
                    button {
                        r#type: "button",
                        aria_label: "Close",
                        class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
            div { class: "p-6 space-y-4 overflow-y-auto scrollbar-styled",
                if *is_confirmed.read() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            CheckCircleIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm font-semibold text-emerald-700 dark:text-emerald-300",
                                    "Mint added successfully!"
                                }
                                p { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-1",
                                    "You can now use this mint to receive and send ecash."
                                }
                            }
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            XCircleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                            p { class: "text-sm text-destructive",
                                "{msg}"
                            }
                        }
                    }
                }
                if !*is_confirmed.read() {
                    div {
                        label { class: "block text-sm font-semibold mb-2", "Mint URL" }
                        input {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg font-mono text-sm",
                            r#type: "url",
                            placeholder: "https://mint.example.com",
                            value: mint_url.read().clone(),
                            disabled: *is_checking.read() || *is_adding.read() || mint_info.read().is_some(),
                            oninput: move |evt| mint_url.set(evt.value()),
                        }
                    }
                }
                if let Some(info) = mint_info.read().as_ref() {
                    div { class: "bg-accent/50 rounded-lg p-4 space-y-3",
                        h4 { class: "text-sm font-semibold mb-2", "Mint Information" }
                        if let Some(name) = &info.name {
                            div { class: "flex justify-between items-center",
                                span { class: "text-sm text-muted-foreground", "Name" }
                                span { class: "text-sm font-medium", "{name}" }
                            }
                        }
                        if let Some(desc) = &info.description {
                            div { class: "text-sm text-muted-foreground", "{desc}" }
                        }
                        if !info.supported_nuts.is_empty() {
                            div {
                                span { class: "text-sm text-muted-foreground", "Supported NUTs: " }
                                span { class: "text-sm font-mono",
                                    {info.supported_nuts.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")}
                                }
                            }
                        }
                        {
                            let spendable_units: Vec<String> = info
                                .supported_units
                                .iter()
                                .map(|u| normalize_cashu_unit(u))
                                .filter(|u| !is_auth_unit(u))
                                .collect();
                            rsx! {
                                if !spendable_units.is_empty() {
                                    div { class: "flex flex-wrap items-center gap-1.5",
                                        span { class: "text-sm text-muted-foreground", "Supported Units:" }
                                        for u in spendable_units.iter() {
                                            span {
                                                key: "add-mint-unit-{u}",
                                                class: "px-2 py-0.5 rounded-full border border-border bg-background text-xs font-semibold font-mono text-foreground",
                                                "{format_cashu_unit_label(u)}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex gap-4 mt-2",
                            div { class: if info.supported_nuts.contains(&4) { "text-emerald-600 dark:text-emerald-400 text-xs font-medium inline-flex items-center gap-1" } else { "text-destructive text-xs font-medium inline-flex items-center gap-1" },
                                if info.supported_nuts.contains(&4) {
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                } else {
                                    XCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                "NUT-4 (Mint)"
                            }
                            div { class: if info.supported_nuts.contains(&5) { "text-emerald-600 dark:text-emerald-400 text-xs font-medium inline-flex items-center gap-1" } else { "text-destructive text-xs font-medium inline-flex items-center gap-1" },
                                if info.supported_nuts.contains(&5) {
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                } else {
                                    XCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                "NUT-5 (Melt)"
                            }
                        }
                        if let Some(motd) = &info.motd {
                            div { class: "mt-2 p-2 bg-background/50 rounded text-sm italic",
                                "{motd}"
                            }
                        }
                        if !info.contact.is_empty() {
                            div { class: "mt-2 pt-2 border-t border-border",
                                span { class: "text-xs text-muted-foreground", "Contact: " }
                                for (method , contact_info) in info.contact.iter() {
                                    span { class: "text-xs", "{method}: {contact_info} " }
                                }
                            }
                        }
                    }
                }
                if *is_checking.read() {
                    div { class: "flex items-center justify-center py-4",
                        span { class: "text-sm text-muted-foreground", "Checking mint..." }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                if *is_confirmed.read() {
                    button {
                        class: "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition",
                        onclick: move |_| on_close.call(()),
                        "Done"
                    }
                } else {
                    button {
                        class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                        disabled: *is_checking.read() || *is_adding.read(),
                        onclick: move |_| {
                            if mint_info.read().is_some() {
                                mint_info.set(None);
                            } else {
                                on_close.call(());
                            }
                        },
                        if mint_info.read().is_some() {
                            "Back"
                        } else {
                            "Cancel"
                        }
                    }
                    if mint_info.read().is_some() {
                        button {
                            class: if *is_adding.read() { "flex-1 px-4 py-3 bg-green-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-green-500 hover:bg-green-600 text-white font-semibold rounded-lg transition" },
                            disabled: *is_adding.read(),
                            onclick: on_add_mint,
                            if *is_adding.read() {
                                "Adding..."
                            } else {
                                "Add Mint"
                            }
                        }
                    } else {
                        button {
                            class: if *is_checking.read() || mint_url.read().is_empty() { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                            disabled: *is_checking.read() || mint_url.read().is_empty(),
                            onclick: on_check_mint,
                            if *is_checking.read() {
                                "Checking..."
                            } else {
                                "Check Mint"
                            }
                        }
                    }
                }
            }
        }
    }
}
