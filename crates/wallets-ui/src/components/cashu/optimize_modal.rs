use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu;
use crate::stores::cashu::ConsolidationResult;
use crate::utils::shorten_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;
use crate::components::icons::{AlertTriangleIcon, SparklesIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
#[component]
pub fn CashuOptimizeModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut is_optimizing = use_signal(|| false);
    let mut results = use_signal(Vec::<(String, ConsolidationResult)>::new);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut is_complete = use_signal(|| false);
    let toast = consume_toast();
    // Memo recomputes only when get_mints() signal changes
    let mint_proof_counts = use_memo(move || {
        let mints = cashu::get_mints();
        mints
            .iter()
            .map(|m| (m.clone(), cashu::get_mint_proof_count(m)))
            .collect::<Vec<(String, usize)>>()
    });
    // Access memoized value
    let total_proofs: usize = mint_proof_counts().iter().map(|(_, c)| *c).sum();
    let on_optimize = move |_| {
        if *is_optimizing.read() {
            return;
        }
        is_optimizing.set(true);
        error_message.set(None);
        results.set(Vec::new());
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_consolidate_all_mints", async move {
            let outcome = cashu::consolidate_all_mints().await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(consolidation_results) => {
                    let count = consolidation_results.len();
                    let mounted = results.try_write().map(|mut w| *w = consolidation_results).is_ok();
                    if let Ok(mut w) = is_complete.try_write() {
                        *w = true;
                    }
                    if let Ok(mut w) = is_optimizing.try_write() {
                        *w = false;
                    }
                    if !mounted {
                        toast_api.success(
                            format!("Wallet optimization finished ({count} mint(s))"),
                            ToastOptions::new().duration(Duration::from_secs(4)),
                        );
                    }
                }
                Err(e) => {
                    let msg = format!("Optimization failed: {}", e);
                    let mounted = error_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                    if let Ok(mut w) = is_optimizing.try_write() {
                        *w = false;
                    }
                    if !mounted {
                        toast_api.error(msg, ToastOptions::new().duration(Duration::from_secs(5)));
                    }
                }
            }
        });
    };
    let total_before: usize = results.read().iter().map(|(_, r)| r.proofs_before).sum();
    let total_after: usize = results.read().iter().map(|(_, r)| r.proofs_after).sum();
    let total_fees: u64 = results.read().iter().map(|(_, r)| r.fee_paid).sum();
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            on_close: Some(EventHandler::new(move |_| {
                if !*is_optimizing.read() {
                on_close.call(());
                }
            })),
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                    SparklesIcon { class: "w-5 h-5 text-blue-500".to_string() }
                    "Optimize Wallet"
                }
                if !*is_optimizing.read() {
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
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                            p { class: "text-sm text-destructive",
                                "{msg}"
                            }
                        }
                    }
                }
                if *is_complete.read() && !results.read().is_empty() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            SparklesIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm font-semibold text-emerald-700 dark:text-emerald-300",
                                    "Optimization complete!"
                                }
                                p { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-1",
                                    "Consolidated {total_before} proofs to {total_after} proofs"
                                }
                                if total_fees > 0 {
                                    p { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-1",
                                        "Fee paid: {total_fees} sats"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "space-y-2",
                        for (mint , result) in results.read().iter() {
                            div {
                                key: "{mint}",
                                class: "flex flex-col py-2 border-b border-border last:border-0",
                                div { class: "flex justify-between items-center text-sm",
                                    span { class: "text-muted-foreground truncate max-w-[200px]",
                                        "{shorten_url(mint, 30)}"
                                    }
                                    span { class: "font-mono",
                                        "{result.proofs_before} → {result.proofs_after}"
                                    }
                                }
                                if result.fee_paid > 0 {
                                    div { class: "text-xs text-muted-foreground mt-1",
                                        "Fee: {result.fee_paid} sats"
                                    }
                                }
                            }
                        }
                    }
                }
                if !*is_complete.read() {
                    div { class: "bg-accent/50 rounded-lg p-4 space-y-2",
                        h4 { class: "text-sm font-semibold mb-3", "Current Proof Distribution" }
                        div { class: "space-y-2 text-sm",
                            for (mint , count) in mint_proof_counts().iter() {
                                div {
                                    key: "{mint}",
                                    class: "flex justify-between",
                                    span { class: "text-muted-foreground truncate max-w-[200px]",
                                        "{shorten_url(mint, 30)}"
                                    }
                                    span { class: if *count > 8 { "font-mono text-orange-500" } else { "font-mono text-green-500" },
                                        "{count} proofs"
                                    }
                                }
                            }
                            div { class: "flex justify-between border-t border-border pt-2 mt-2",
                                span { class: "font-semibold", "Total" }
                                span { class: "font-mono font-semibold", "{total_proofs} proofs" }
                            }
                        }
                    }
                    div { class: "text-sm text-muted-foreground",
                        p {
                            "Optimization consolidates many small proofs into fewer larger ones, "
                            "making your wallet more efficient for future transactions."
                        }
                    }
                    if *is_optimizing.read() {
                        div { class: "flex items-center justify-center py-4",
                            span { class: "text-sm text-muted-foreground", "Optimizing..." }
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    disabled: *is_optimizing.read(),
                    onclick: move |_| on_close.call(()),
                    if *is_complete.read() {
                        "Done"
                    } else {
                        "Cancel"
                    }
                }
                if !*is_complete.read() {
                    button {
                        class: if *is_optimizing.read() || total_proofs <= 8 { "flex-1 px-4 py-3 bg-purple-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-purple-500 hover:bg-purple-600 text-white font-semibold rounded-lg transition" },
                        disabled: *is_optimizing.read() || total_proofs <= 8,
                        onclick: on_optimize,
                        if *is_optimizing.read() {
                            "Optimizing..."
                        } else if total_proofs <= 8 {
                            "Already Optimal"
                        } else {
                            "Optimize Now"
                        }
                    }
                }
            }
        }
    }
}
