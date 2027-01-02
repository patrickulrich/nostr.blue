//! BTCMap writes are separate from Nostr publication and require explicit opt-in.
#[cfg(feature = "direct_digital_payments")]
use crate::{
    components::LightningInvoicePanel,
    services::payments::lightning_dispatch::{self, InstantLightningOutcome},
    utils::bolt11::{InvoiceExpectation, validate_invoice},
};
use crate::{
    hooks::{FilePicked, FileSpec, use_file_picker},
    services::{btcmap_account as auth, places_directory},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dioxus::prelude::*;

#[cfg(feature = "direct_digital_payments")]
const CONTRIBUTION_TABS: &[&str] = &["Verify", "Report", "Photo", "Comment", "Boost"];
#[cfg(not(feature = "direct_digital_payments"))]
const CONTRIBUTION_TABS: &[&str] = &["Verify", "Report", "Photo"];

fn is_supported_raster_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8])
        || bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

/// Fail-closed client-side EXIF/metadata scrubber for BTCMap photo uploads
/// (`Photo`, `Verify`, and `Report`). Upstream image storage serves raw
/// uploaded bytes without server-side EXIF stripping, so refuse any image
/// whose container cannot be verified and scrubbed cleanly.
fn sanitize_photo_for_btcmap(bytes: &[u8], mime_type: &str) -> Result<String, String> {
    let mime = mime_type.trim().to_ascii_lowercase();
    if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp")
        || !is_supported_raster_magic(bytes)
    {
        return Err("Choose a JPEG, PNG or WebP image".to_string());
    }
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata_strict(bytes, &mime, false)
        .map_err(|e| format!("Could not strip image metadata before upload: {e}"))?;
    Ok(STANDARD.encode(cleaned))
}

const BUTTON: &str =
    "rounded-xl bg-secondary hover:bg-accent px-3 py-2 text-sm font-medium disabled:opacity-50";
const ACTION: &str = "rounded-xl bg-primary text-primary-foreground px-3 py-2 text-sm font-medium disabled:opacity-50";
const FIELD: &str =
    "rounded-xl bg-background border border-border px-3 py-2 min-w-0 text-sm w-full";

#[component]
pub fn Connect(mut connected: Signal<bool>) -> Element {
    let mut pending = use_signal(|| false);
    let mut message = use_signal(String::new);
    let base = places_directory::client()
        .map(|c| c.base().to_string())
        .unwrap_or_default();
    rsx! {
        div { class: "rounded-2xl border border-border/60 bg-card shadow-xs p-4 space-y-2.5 text-sm",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "min-w-0",
                    p { class: "text-xs font-semibold text-foreground", "BTCMap Account" }
                    p { class: "text-xs text-muted-foreground break-all", "{base}" }
                }
                if !connected() {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-xs shadow-blue-500/25 hover:from-blue-600 hover:to-blue-700 disabled:opacity-50 transition cursor-pointer shrink-0",
                        disabled: pending() || base.is_empty(),
                        onclick: move |_| {
                            let server = base.clone();
                            pending.set(true);
                            async move {
                                match auth::connect(&server).await {
                                    Ok(name) => {
                                        connected.set(true);
                                        message.set(format!("Connected as {name}"))
                                    }
                                    Err(e) => message.set(e),
                                }
                                pending.set(false)
                            }
                        },
                        "Connect with Nostr"
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-foreground disabled:opacity-50 transition cursor-pointer shrink-0",
                        disabled: pending(),
                        onclick: move |_| async move {
                            pending.set(true);
                            let result = auth::disconnect().await;
                            connected.set(false);
                            message.set(result.err().unwrap_or_default());
                            pending.set(false)
                        },
                        "Disconnect BTCMap"
                    }
                }
            }
            if !connected() {
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Sign in with your Nostr public key to access BTCMap saves and merchant verifications. BTCMap may create an account for you."
                }
            }
            if !message().is_empty() {
                p { role: "status", class: "text-xs text-muted-foreground", "{message}" }
            }
        }
    }
}

#[component]
pub fn Contributions(id: u64) -> Element {
    let mut open = use_signal(|| false);
    let connected = use_signal(|| auth::account().is_ok());
    rsx! {
        section { class: "border border-border rounded-xl p-3 space-y-3",
            button {
                class: "font-semibold text-sm",
                aria_expanded: open(),
                onclick: move |_| open.toggle(),
                "Contribute to BTCMap"
            }
            if open() {
                Connect { connected }
                if connected() {
                    MerchantActions { id }
                }
            }
        }
    }
}

#[component]
fn MerchantActions(id: u64) -> Element {
    let saved = use_resource(move || async move {
        auth::account()?
            .saved()
            .await
            .map(|rows| rows.iter().any(|row| row.id == id))
    });
    let mut override_saved = use_signal(|| None::<bool>);
    let current = override_saved().or_else(|| saved.read().as_ref()?.as_ref().ok().copied());
    let mut tab = use_signal(|| "Verify");
    let mut pending = use_signal(|| false);
    let mut error = use_signal(String::new);
    #[cfg(feature = "direct_digital_payments")]
    let active_tab_view = if matches!(tab(), "Boost" | "Comment") {
        rsx! {
            for _ in std::iter::once(()) {
                PaidAction { key: "{tab}", id, boost: tab() == "Boost" }
            }
        }
    } else {
        rsx! {
            for _ in std::iter::once(()) {
                Report { key: "{tab}", id, mode: tab() }
            }
        }
    };
    #[cfg(not(feature = "direct_digital_payments"))]
    let active_tab_view = rsx! {
        for _ in std::iter::once(()) {
            Report { key: "{tab}", id, mode: tab() }
        }
    };
    rsx! {
        div { class: "space-y-3 text-sm",
            div { class: "flex flex-wrap gap-2",
                if let Some(active) = current {
                    button {
                        class: BUTTON,
                        disabled: pending(),
                        onclick: move |_| async move {
                            pending.set(true);
                            let result = async { auth::account()?.save(id, !active).await }.await;
                            match result {
                                Ok(()) => {
                                    override_saved.set(Some(!active));
                                    error.set(String::new())
                                }
                                Err(e) => error.set(e),
                            }
                            pending.set(false)
                        },
                        if active {
                            "Remove from BTCMap saves"
                        } else {
                            "Save on BTCMap"
                        }
                    }
                }
                for &name in CONTRIBUTION_TABS {
                    button {
                        class: if tab() == name { ACTION } else { BUTTON },
                        onclick: move |_| tab.set(name),
                        "{name}"
                    }
                }
            }
            if !error().is_empty() {
                p { class: "text-destructive", "{error}" }
            }
            {active_tab_view}
        }
    }
}
#[component]
fn Report(id: u64, mode: &'static str) -> Element {
    let mut comment = use_signal(String::new);
    let mut photos = use_signal(Vec::<String>::new);
    let mut busy = use_signal(|| false);
    let mut status = use_signal(String::new);
    let direct = mode == "Photo";
    let verify = mode == "Verify";
    let max = if direct { 1 } else { 5 };
    let picker = use_file_picker();
    let spec = FileSpec {
        accept: "image/jpeg,image/png,image/webp",
        max_bytes: 10_000_000,
    };
    let picked = move |file: FilePicked| {
        let mut photos = photos;
        let mut status = status;
        match file {
            Ok(f) if photos.peek().len() < max => {
                match sanitize_photo_for_btcmap(&f.bytes, &f.mime_type) {
                    Ok(encoded) => {
                        photos.write().push(encoded);
                        status.set(String::new());
                    }
                    Err(e) => status.set(e),
                }
            }
            Ok(_) => status.set(format!("Up to {max} photo(s) allowed")),
            Err(e) => status.set(e),
        }
        picker.clear()
    };
    rsx! {
        div { class: "space-y-2",
            if !direct {
                textarea {
                    class: FIELD,
                    placeholder: if verify { "How did you verify Bitcoin payments?" } else { "What needs to be corrected?" },
                    value: "{comment}",
                    oninput: move |e| comment.set(e.value()),
                }
            }
            p { class: "text-xs text-muted-foreground",
                "Photos go directly to BTCMap and may be public. Remove sensitive details first."
            }
            if photos.read().len() < max {
                if cfg!(any(feature = "mobile_platform", feature = "desktop")) {
                    button {
                        class: BUTTON,
                        disabled: busy(),
                        onclick: move |_| picker.pick(spec, picked),
                        "Choose photo"
                    }
                } else {
                    input {
                        id: "{picker.input_id()}",
                        r#type: "file",
                        accept: spec.accept,
                        disabled: busy(),
                        onchange: move |_| picker.take_input(spec, picked),
                    }
                }
            }
            div { class: "flex gap-2 flex-wrap",
                for i in 0..photos.read().len() {
                    button {
                        class: BUTTON,
                        disabled: busy(),
                        onclick: move |_| {
                            photos.write().remove(i);
                        },
                        "Remove photo {i+1}"
                    }
                }
            }
            button {
                class: ACTION,
                disabled: busy() || (direct && photos.read().is_empty())
                    || (!direct && comment().trim().is_empty()),
                onclick: move |_| async move {
                    busy.set(true);
                    status.set(String::new());
                    let evidence = photos();
                    let result = async {
                        let account = auth::account()?;
                        if direct {
                            account.photo(id, evidence.first().ok_or("Choose a photo first")?).await
                        } else {
                            account.report(id, verify, &comment(), &evidence).await
                        }
                    }
                        .await;
                    busy.set(false);
                    match result {
                        Ok(()) => {
                            comment.set(String::new());
                            photos.write().clear();
                            status.set("Sent to BTCMap".into())
                        }
                        Err(e) => status.set(e),
                    }
                },
                if direct {
                    "Upload storefront photo"
                } else if verify {
                    "Send verification"
                } else {
                    "Submit report"
                }
            }
            if !status().is_empty() {
                p { role: "status", "{status}" }
            }
        }
    }
}
#[cfg(feature = "direct_digital_payments")]
type Options = Vec<(Option<u16>, u64)>;

#[cfg(feature = "direct_digital_payments")]
async fn quotes(boost: bool) -> Result<Options, String> {
    let account = auth::account()?;
    if boost {
        let q = account.boosts().await?;
        Ok(vec![
            (Some(30), q.quote_30d_sat),
            (Some(90), q.quote_90d_sat),
            (Some(365), q.quote_365d_sat),
        ])
    } else {
        Ok(vec![(None, account.comment_quote().await?.quote_sat)])
    }
}

#[cfg(feature = "direct_digital_payments")]
fn checked(invoice: &str, sats: u64) -> Result<(), String> {
    if sats == 0 {
        return Err("Invalid BTCMap quote".into());
    }
    validate_invoice(invoice, InvoiceExpectation::for_sats(sats)?).map(|_| ())
}

#[cfg(feature = "direct_digital_payments")]
#[component]
fn PaidAction(id: u64, boost: bool) -> Element {
    let options = use_resource(move || quotes(boost));
    let mut comment = use_signal(String::new);
    let mut invoice = use_signal(|| None::<(String, u64)>);
    let mut pending = use_signal(|| false);
    let mut error = use_signal(String::new);
    rsx! {
        div { class: "space-y-2",
            if let Some((bolt, sats)) = invoice() {
                PayInvoice { bolt, sats }
            } else {
                if !boost {
                    p { class: "text-sm",
                        "The comment is anonymous to readers. BTCMap records your account."
                    }
                    textarea {
                        class: FIELD,
                        placeholder: "Payment experience",
                        value: "{comment}",
                        oninput: move |e| comment.set(e.value()),
                    }
                }
                match &*options.read() {
                    None => rsx! {
                        p { "Loading current price…" }
                    },
                    Some(Err(e)) => rsx! {
                        p { "{e}" }
                    },
                    Some(Ok(prices)) => rsx! {
                        p { class: "text-sm", "Request a Lightning invoice. You choose whether to pay it." }
                        div { class: "flex flex-wrap gap-2",
                            for &(days, sats) in prices {
                                button {
                                    class: BUTTON,
                                    disabled: pending() || sats == 0 || (!boost && comment().trim().is_empty()),
                                    onclick: move |_| async move {
                                        pending.set(true);
                                        let result = async {
                                            let bolt = auth::account()?.order(id, days, &comment()).await?;
                                            checked(&bolt, sats)?;
                                            Ok::<_, String>(bolt)
                                        }
                                            .await;
                                        pending.set(false);
                                        match result {
                                            Ok(b) => invoice.set(Some((b, sats))),
                                            Err(e) => error.set(e),
                                        }
                                    },
                                    if let Some(days) = days {
                                        "{days} days · "
                                    }
                                    "{sats} sats"
                                }
                            }
                        }
                    },
                }
                if !error().is_empty() {
                    p { class: "text-destructive", "{error}" }
                }
            }
        }
    }
}

#[cfg(feature = "direct_digital_payments")]
#[component]
fn PayInvoice(bolt: String, sats: u64) -> Element {
    let mut busy = use_signal(|| false);
    let mut done = use_signal(|| false);
    let mut message = use_signal(String::new);
    let bolt_for_pay = bolt.clone();
    let top_rail = lightning_dispatch::top_ready_instant_rail_label(sats, true);
    #[cfg(feature = "cashu")]
    let mut cashu = use_signal(|| false);
    rsx! {
        div { class: "space-y-2",
            strong { "BTCMap · {sats} sats" }
            if !message().is_empty() {
                p { role: "status", "{message}" }
            }
            if !done() && !busy() {
                if let Some(rail_label) = top_rail {
                    button {
                        class: ACTION,
                        onclick: move |_| {
                            let invoice = bolt_for_pay.clone();
                            busy.set(true);
                            async move {
                                if let Err(e) = checked(&invoice, sats) {
                                    message.set(e)
                                } else {
                                    match lightning_dispatch::pay_bolt11_by_priority(&invoice, sats, true).await {
                                        InstantLightningOutcome::Paid { rail_label, .. } => {
                                            done.set(true);
                                            message.set(format!("Payment sent via {rail_label}"))
                                        }
                                        InstantLightningOutcome::AllFailed(errs) => {
                                            let detail = errs
                                                .into_iter()
                                                .map(|(r, e)| format!("{r}: {e}"))
                                                .collect::<Vec<_>>()
                                                .join("; ");
                                            message.set(detail)
                                        }
                                        InstantLightningOutcome::NoReadyRail => {
                                            message.set("No instant Lightning wallet ready".into())
                                        }
                                        InstantLightningOutcome::Ambiguous { reason, .. } => {
                                            done.set(true);
                                            message.set(format!(
                                                "Payment status unknown ({reason}). Check your wallet before paying again."
                                            ))
                                        }
                                    }
                                }
                                busy.set(false)
                            }
                        },
                        "Pay {sats} sats with {rail_label}"
                    }
                }
                {
                    #[cfg(feature = "cashu")]
                    rsx! {
                        if crate::lifecycle::cashu_ecash_port()
                            .is_some_and(|p| !p.get_mints_with_balances().is_empty())
                        {
                            button { class: BUTTON, onclick: move |_| cashu.set(true), "Open Cashu wallet" }
                        }
                        if cashu() {
                            crate::components::CashuSendLightningModal { initial_invoice: bolt.clone(), on_close: move |_| cashu.set(false) }
                        }
                    }
                    #[cfg(not(feature = "cashu"))]
                    {
                        rsx! {}
                    }
                }
                LightningInvoicePanel {
                    invoice: bolt,
                    expected_sats: sats,
                    on_paid: move |_| {
                        done.set(true);
                        message.set("Payment sent".into())
                    },
                    on_failed: move |e| message.set(e),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contribution_tabs_respect_direct_digital_payments_feature() {
        #[cfg(feature = "direct_digital_payments")]
        assert_eq!(
            CONTRIBUTION_TABS,
            &["Verify", "Report", "Photo", "Comment", "Boost"]
        );

        #[cfg(not(feature = "direct_digital_payments"))]
        {
            assert_eq!(CONTRIBUTION_TABS, &["Verify", "Report", "Photo"]);
            assert!(!CONTRIBUTION_TABS.contains(&"Comment"));
            assert!(!CONTRIBUTION_TABS.contains(&"Boost"));
        }
    }

    #[test]
    fn btcmap_photo_upload_strips_exif_and_fails_closed_on_malformed_image() {
        // Minimal valid JPEG carrying an APP1 EXIF segment with GPS-like PII.
        let exif_payload = b"Exif\0\0GPS_SECRET_COORDS";
        let app1_len = (2 + exif_payload.len()) as u16;
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI
        jpeg.extend_from_slice(&[0xFF, 0xE1]); // APP1
        jpeg.extend_from_slice(&app1_len.to_be_bytes());
        jpeg.extend_from_slice(exif_payload);
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]); // SOS
        jpeg.push(0x55); // entropy-coded scan byte
        jpeg.extend_from_slice(&[0xFF, 0xD9]); // EOI

        let encoded =
            sanitize_photo_for_btcmap(&jpeg, "image/jpeg").expect("valid jpeg must scrub cleanly");
        let decoded = STANDARD.decode(&encoded).expect("valid base64");
        assert!(decoded.starts_with(&[0xFF, 0xD8]));
        assert!(decoded.ends_with(&[0xFF, 0xD9]));
        assert!(
            !decoded
                .windows(b"GPS_SECRET_COORDS".len())
                .any(|w| w == b"GPS_SECRET_COORDS"),
            "EXIF metadata must be stripped before upload"
        );

        // Truncated/malformed JPEG must fail closed instead of uploading raw bytes.
        let truncated_jpeg = &[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x20, b'E', b'x'];
        assert!(
            sanitize_photo_for_btcmap(truncated_jpeg, "image/jpeg").is_err(),
            "malformed JPEG must be rejected fail-closed"
        );

        // Unsupported container disguised as image/jpeg must be rejected.
        assert!(sanitize_photo_for_btcmap(b"%PDF-1.7\n", "image/jpeg").is_err());
    }
}
