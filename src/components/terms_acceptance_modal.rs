//! The one terms-acceptance dialog.
//!
//! The wallet's terms and the P2P trading terms say different things, and
//! accepting them does different things. The dialog around them — an icon, a
//! title, the terms, a warning, and one button that records the acceptance
//! and says so while it does — is the same, so it is written once.
//!
//! It cannot be dismissed: the only ways out are to accept, or to leave.

#[cfg(any(feature = "cashu", feature = "scruple"))]
use crate::components::icons::AlertTriangleIcon;
use crate::components::icons::FileTextIcon;
#[cfg(feature = "mostro")]
use crate::components::icons::UsersIcon;
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
#[cfg(feature = "mostro")]
use crate::stores::mostro::nip78;
use dioxus::prelude::*;

/// One run of text within a paragraph of the terms, and how it is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermsText {
    Plain(&'static str),
    /// The words that carry the sentence.
    Emphasis(&'static str),
    /// A loss the reader is being warned about. Only the wallet's terms have
    /// one, so without the wallet nothing builds it.
    #[cfg_attr(not(any(feature = "cashu", feature = "scruple")), allow(dead_code))]
    Danger(&'static str),
}

/// How the warning under the terms is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermsWarning {
    /// A risk to take knowingly.
    Caution,
    /// Something not to do. Only the wallet's terms end with one.
    #[cfg_attr(not(any(feature = "cashu", feature = "scruple")), allow(dead_code))]
    Danger,
}

/// Which icon badge sits above the terms dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermsIcon {
    Document,
    #[cfg(any(feature = "cashu", feature = "scruple"))]
    Warning,
    #[cfg(feature = "mostro")]
    Handshake,
}

/// What one set of terms says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermsCopy {
    pub icon: TermsIcon,
    pub title: &'static str,
    pub title_class: &'static str,
    /// The terms, paragraph by paragraph.
    pub paragraphs: Vec<Vec<TermsText>>,
    /// The paragraphs' classes: their spacing and colour.
    pub paragraphs_class: &'static str,
    /// The warning that ends them.
    pub warning: (TermsWarning, String),
    /// The label on the button that records the acceptance.
    pub accept_label: &'static str,
    /// The button's classes, without the width and the disabled state.
    pub accept_class: &'static str,
}

/// Which terms are being accepted — and, through [`Terms::accept`], what
/// accepting does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terms {
    /// Unified app-wide terms (general app use, decentralized relay/UGC
    /// moderation policy, and self-custodial Cashu/Lightning/Mostro P2P disclaimers).
    #[allow(dead_code)]
    AppWide,
    /// The wallet's: it is experimental, and may lose funds.
    #[cfg(feature = "cashu")]
    CashuWallet,
    /// The Scruple dual-layer wallet's self-custodial & experimental terms.
    #[cfg(feature = "scruple")]
    ScrupleWallet,
    /// The P2P trading disclaimer.
    #[cfg(feature = "mostro")]
    MostroTrading,
}

impl Terms {
    /// Accept: record it on the device, and publish it.
    async fn accept(self) -> Result<(), String> {
        match self {
            Self::AppWide => crate::stores::onboarding::accept_app_terms_and_sync().await,
            #[cfg(feature = "cashu")]
            Self::CashuWallet => crate::stores::cashu::accept_terms().await,
            #[cfg(feature = "scruple")]
            Self::ScrupleWallet => crate::stores::scruple::accept_terms().await,
            #[cfg(feature = "mostro")]
            Self::MostroTrading => nip78::accept_p2p_terms().await,
        }
    }

    fn copy(self) -> TermsCopy {
        match self {
            Self::AppWide => TermsCopy {
                icon: TermsIcon::Document,
                title: "nostr.blue — Terms of Use",
                title_class: "text-xl font-bold text-center mb-4 text-foreground",
                paragraphs: vec![
                    vec![
                        TermsText::Plain("nostr.blue is a "),
                        TermsText::Emphasis("decentralized Nostr client"),
                        TermsText::Plain(
                            ". Content is served directly from independent relays chosen by you; you can mute, block, and report objectionable content at any time.",
                        ),
                    ],
                    vec![
                        TermsText::Plain("Financial features (Cashu ecash, Lightning zaps, and Mostro P2P trades) are "),
                        TermsText::Emphasis("strictly self-custodial"),
                        TermsText::Plain(
                            ". nostr.blue never holds your keys or funds and cannot reverse, cancel, or recover lost keys or trades.",
                        ),
                    ],
                ],
                paragraphs_class: "space-y-3 text-sm text-muted-foreground mb-6",
                warning: (
                    TermsWarning::Caution,
                    "Back up your Nostr key and your 24-word Funds Recovery Phrase safely. Start with small amounts while exploring financial tools."
                        .to_string(),
                ),
                accept_label: "I Agree & Continue",
                accept_class: "w-full py-3 bg-primary hover:bg-primary/90 \
                    text-primary-foreground rounded-lg font-semibold transition \
                    disabled:opacity-50 disabled:cursor-not-allowed",
            },
            #[cfg(feature = "cashu")]
            Self::CashuWallet => TermsCopy {
                icon: TermsIcon::Warning,
                title: "Experimental Wallet - Read Carefully",
                title_class: "text-xl font-bold text-center mb-4 text-destructive",
                paragraphs: vec![
                    vec![
                        TermsText::Plain("This Cashu wallet is a "),
                        TermsText::Emphasis("work in progress"),
                        TermsText::Plain(" that has been \"vibe coded\" and "),
                        TermsText::Danger("may lose your funds"),
                        TermsText::Plain("."),
                    ],
                    vec![
                        TermsText::Plain("You should "),
                        TermsText::Emphasis("only interact with disposable amounts"),
                        TermsText::Plain(" that you fully intend to lose."),
                    ],
                ],
                paragraphs_class: "space-y-4 text-sm text-muted-foreground mb-6",
                warning: (
                    TermsWarning::Danger,
                    "Do NOT use this with accounts containing NIP-60 balances you cannot \
                     afford to lose."
                        .to_string(),
                ),
                accept_label: "I Understand & Accept the Risks",
                accept_class: "w-full py-3 bg-destructive hover:bg-destructive/90 \
                    text-destructive-foreground rounded-lg font-semibold transition \
                    disabled:opacity-50 disabled:cursor-not-allowed",
            },
            #[cfg(feature = "scruple")]
            Self::ScrupleWallet => TermsCopy {
                icon: TermsIcon::Warning,
                title: "Scruple Wallet — Experimental Self-Custody",
                title_class: "text-xl font-bold text-center mb-4 text-foreground",
                paragraphs: vec![
                    vec![
                        TermsText::Plain("The Scruple (℈ / XSL) wallet combines "),
                        TermsText::Emphasis("self-custodial L1 on-chain keys"),
                        TermsText::Plain(" with "),
                        TermsText::Emphasis("federated SIP-0002 post-quantum eCash"),
                        TermsText::Plain("."),
                    ],
                    vec![
                        TermsText::Plain("nostr.blue never holds your 24-word recovery phrase or coins. "),
                        TermsText::Danger("Federated eCash depends on third-party federation guardians"),
                        TermsText::Plain(", and early post-quantum wallet software "),
                        TermsText::Danger("may contain bugs that risk funds"),
                        TermsText::Plain("."),
                    ],
                ],
                paragraphs_class: "space-y-3 text-sm text-muted-foreground mb-6",
                warning: (
                    TermsWarning::Caution,
                    "Back up your 24-word BIP-39 Funding Recovery Phrase offline and only store amounts you can afford to risk while testing Scruple."
                        .to_string(),
                ),
                accept_label: "I Understand & Enable Scruple Wallet",
                accept_class: "w-full py-3 bg-primary hover:bg-primary/90 \
                    text-primary-foreground rounded-lg font-semibold transition \
                    disabled:opacity-50 disabled:cursor-not-allowed",
            },
            #[cfg(feature = "mostro")]
            Self::MostroTrading => TermsCopy {
                icon: TermsIcon::Handshake,
                title: "P2P Trading — Terms of Use",
                title_class: "text-xl font-bold text-center mb-4 text-foreground",
                paragraphs: vec![
                    vec![
                        TermsText::Plain("P2P trades on nostr.blue occur "),
                        TermsText::Emphasis("directly between you and other users"),
                        TermsText::Plain(", facilitated by a Mostro node you connect to."),
                    ],
                    vec![
                        TermsText::Plain("nostr.blue is "),
                        TermsText::Emphasis("not a counterparty"),
                        TermsText::Plain(
                            " to any trade. We only render Mostro protocol data and relay \
                             GiftWrapped messages.",
                        ),
                    ],
                    vec![
                        TermsText::Plain("nostr.blue "),
                        TermsText::Emphasis("cannot reverse, cancel, or refund"),
                        TermsText::Plain(
                            " trades. Hold invoices, bonds, and escrow are managed by the \
                             Mostro node.",
                        ),
                    ],
                ],
                paragraphs_class: "space-y-3 text-sm text-muted-foreground mb-6",
                warning: (
                    TermsWarning::Caution,
                    "By proceeding you trade at your own risk. Start with small amounts while \
                     you learn the protocol."
                        .to_string(),
                ),
                accept_label: "I Understand & Accept",
                accept_class: "w-full py-3 bg-primary hover:bg-primary/90 \
                    text-primary-foreground rounded-lg font-semibold transition \
                    disabled:opacity-50 disabled:cursor-not-allowed",
            },
        }
    }
}

/// One run of the terms as it is drawn.
fn terms_run(run: &TermsText) -> Element {
    match run {
        TermsText::Plain(text) => rsx! { "{text}" },
        TermsText::Emphasis(text) => rsx! { strong { class: "text-foreground", "{text}" } },
        TermsText::Danger(text) => rsx! { strong { class: "text-destructive", "{text}" } },
    }
}

/// Asks the user to accept `terms`. Non-dismissible: the only ways out are to
/// accept — which [`Terms::accept`] records and publishes, then calls
/// `on_accept` — or to leave the page.
#[component]
pub fn TermsAcceptanceModal(terms: Terms, on_accept: EventHandler<()>) -> Element {
    let mut is_accepting = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let open = use_signal(|| true);
    let copy = terms.copy();

    let handle_accept = move |_| {
        if *is_accepting.read() {
            return;
        }
        is_accepting.set(true);
        error_message.set(None);
        spawn(async move {
            match terms.accept().await {
                Ok(()) => on_accept.call(()),
                Err(e) => {
                    error_message.set(Some(e));
                    is_accepting.set(false);
                }
            }
        });
    };

    let (warning_tone, warning_text) = &copy.warning;
    let (warning_box, warning_text_class) = match warning_tone {
        TermsWarning::Caution => (
            "bg-amber-500/10 border border-amber-500/30 rounded-lg p-3",
            "text-amber-700 dark:text-amber-300 font-medium text-xs",
        ),
        TermsWarning::Danger => (
            "bg-destructive/10 border border-destructive/30 rounded-lg p-3",
            "text-destructive font-medium",
        ),
    };

    rsx! {
        Modal {
            open,
            dismissible: false,
            class: "w-full max-w-md p-6 rounded-2xl".to_string(),
            div { class: "flex justify-center mb-4",
                match copy.icon {
                    TermsIcon::Document => rsx! {
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                            FileTextIcon { class: "w-7 h-7".to_string() }
                        }
                    },
                    #[cfg(any(feature = "cashu", feature = "scruple"))]
                    TermsIcon::Warning => rsx! {
                        div { class: "w-14 h-14 rounded-full bg-destructive/12 border border-destructive/25 flex items-center justify-center text-destructive",
                            AlertTriangleIcon { class: "w-7 h-7".to_string() }
                        }
                    },
                    #[cfg(feature = "mostro")]
                    TermsIcon::Handshake => rsx! {
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                            UsersIcon { class: "w-7 h-7".to_string() }
                        }
                    },
                }
            }
            DialogTitle { class: "{copy.title_class}", "{copy.title}" }
            DialogDescription { class: "sr-only", "The terms, and a warning. Read them before accepting." }
            div { class: "{copy.paragraphs_class}",
                for paragraph in &copy.paragraphs {
                    p {
                        for run in paragraph {
                            {terms_run(run)}
                        }
                    }
                }
                div { class: "{warning_box}",
                    p { class: "{warning_text_class}", "{warning_text}" }
                }
            }
            if let Some(err) = error_message.read().as_ref() {
                div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/30 rounded-lg",
                    p { class: "text-destructive text-sm", "{err}" }
                }
            }
            button {
                class: "{copy.accept_class}",
                disabled: *is_accepting.read(),
                onclick: handle_accept,
                if *is_accepting.read() {
                    "Saving Agreement..."
                } else {
                    "{copy.accept_label}"
                }
            }
        }
    }
}
