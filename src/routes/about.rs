use crate::components::icons::{
    BookmarkIcon, CameraIcon, InfoIcon, KeyIcon, LockIcon, UsersIcon, ZapIcon,
};
use crate::components::PublishQueueIndicator;
use crate::routes::MobileMenuAvatarTrigger;
use dioxus::prelude::*;
#[component]
pub fn About() -> Element {
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 pt-safe-top lg:pt-0 z-20 bg-background/85 backdrop-blur-xl border-b border-border",
                div { class: "max-w-4xl mx-auto px-4 sm:px-6 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                            InfoIcon { class: "w-4 h-4".to_string() }
                        }
                        span { class: "text-base sm:text-lg font-bold text-foreground truncate", "About nostr.blue" }
                    }
                    PublishQueueIndicator {}
                }
            }
            div { class: "max-w-4xl mx-auto px-4 sm:px-6 py-8 sm:py-10",
                h1 { class: "text-3xl sm:text-4xl font-bold mb-6", "About nostr.blue" }
                div { class: "prose dark:prose-invert max-w-none space-y-8",
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "What is nostr.blue?" }
                        p {
                            "nostr.blue is a modern social network client built on the Nostr protocol - a decentralized, censorship-resistant social network. Unlike traditional social media platforms, Nostr gives you true ownership of your identity and content."
                        }
                        p {
                            "With nostr.blue, you can connect with people, share ideas, and participate in communities without relying on centralized corporations that control your data and censor your speech."
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Key Features" }
                        div { class: "not-prose grid md:grid-cols-2 gap-4 mt-4",
                            div { class: "border border-border bg-card rounded-2xl p-4 space-y-2",
                                div { class: "flex items-center gap-2.5",
                                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-blue-500 shrink-0",
                                        KeyIcon { class: "w-4 h-4".to_string() }
                                    }
                                    h3 { class: "font-semibold text-foreground", "True Ownership" }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "Your identity is controlled by cryptographic keys that only you possess. No company can ban, shadowban, or censor you."
                                }
                            }
                            div { class: "border border-border bg-card rounded-2xl p-4 space-y-2",
                                div { class: "flex items-center gap-2.5",
                                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-amber-500 shrink-0",
                                        ZapIcon { class: "w-4 h-4".to_string() }
                                    }
                                    h3 { class: "font-semibold text-foreground", "Lightning Zaps" }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "Send and receive Bitcoin payments directly on posts using the Lightning Network. Support creators instantly with micropayments."
                                }
                            }
                            div { class: "border border-border bg-card rounded-2xl p-4 space-y-2",
                                div { class: "flex items-center gap-2.5",
                                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-blue-500 shrink-0",
                                        UsersIcon { class: "w-4 h-4".to_string() }
                                    }
                                    h3 { class: "font-semibold text-foreground", "Communities" }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "Join NIP-72 moderated communities for topic-specific discussions and collaborations."
                                }
                            }
                            div { class: "border border-border bg-card rounded-2xl p-4 space-y-2",
                                div { class: "flex items-center gap-2.5",
                                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-emerald-500 shrink-0",
                                        LockIcon { class: "w-4 h-4".to_string() }
                                    }
                                    h3 { class: "font-semibold text-foreground", "Private Messaging" }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "End-to-end encrypted direct messages that only you and your recipient can read."
                                }
                            }
                            div { class: "border border-border bg-card rounded-2xl p-4 space-y-2",
                                div { class: "flex items-center gap-2.5",
                                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-blue-500 shrink-0",
                                        BookmarkIcon { class: "w-4 h-4".to_string() }
                                    }
                                    h3 { class: "font-semibold text-foreground", "Lists & Bookmarks" }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "Organize your Nostr experience with custom lists, bookmarks, and curated feeds."
                                }
                            }
                            div { class: "border border-border bg-card rounded-2xl p-4 space-y-2",
                                div { class: "flex items-center gap-2.5",
                                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-purple-500 shrink-0",
                                        CameraIcon { class: "w-4 h-4".to_string() }
                                    }
                                    h3 { class: "font-semibold text-foreground", "Media Support" }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "View photos and videos with NIP-71 support for rich multimedia experiences."
                                }
                            }
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Technology" }
                        p {
                            "nostr.blue (Rust Edition) is built with modern web technologies for optimal performance and user experience:"
                        }
                        ul { class: "list-disc pl-6 space-y-2",
                            li {
                                strong { "Rust: " }
                                "Systems programming language for performance and safety"
                            }
                            li {
                                strong { "Dioxus: " }
                                "Modern reactive framework for building web interfaces"
                            }
                            li {
                                strong { "rust-nostr: " }
                                "Comprehensive Nostr protocol implementation"
                            }
                            li {
                                strong { "WebAssembly: " }
                                "Near-native performance in the browser"
                            }
                            li {
                                strong { "Tailwind CSS: " }
                                "Utility-first CSS for beautiful designs"
                            }
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Open Source" }
                        p {
                            "nostr.blue is open source software. You can view, audit, and contribute to the code on GitHub. We believe in transparency and community-driven development."
                        }
                        div { class: "flex gap-4 mt-4",
                            a {
                                href: "https://github.com/patrickulrich/nostr.blue",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition-colors no-underline",
                                "View on GitHub"
                            }
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Nostr Protocol" }
                        p {
                            "Nostr (Notes and Other Stuff Transmitted by Relays) is a simple, open protocol that enables global, decentralized, and censorship-resistant social media. Learn more:"
                        }
                        p {
                            "nostr.blue is built on a number of open standards and protocols. You can learn more about them in our "
                            Link {
                                to: crate::routes::Route::NipsHome {},
                                class: "text-blue-500 hover:underline",
                                "NIPs and protocol docs"
                            }
                            "."
                        }
                        div { class: "flex gap-4 mt-4",
                            a {
                                href: "https://nostr.com",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "inline-flex items-center gap-2 px-4 py-2 border border-border rounded-lg hover:bg-accent transition-colors no-underline",
                                "nostr.com"
                            }
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Privacy & Security" }
                        p {
                            "Your privacy is our priority. nostr.blue operates as a client-side application - your private keys never leave your device, and we don't collect or store your personal data."
                        }
                        p {
                            "Read our "
                            Link {
                                to: crate::routes::Route::Privacy {},
                                class: "text-blue-500 hover:underline",
                                "Privacy Policy"
                            }
                            " and "
                            Link {
                                to: crate::routes::Route::Cookies {},
                                class: "text-blue-500 hover:underline",
                                "Cookie Policy"
                            }
                            " to learn more."
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Support the Project" }
                        p {
                            "nostr.blue is free and open source. If you'd like to support ongoing development, you can:"
                        }
                        div { class: "flex flex-wrap gap-3",
                            Link {
                                to: crate::routes::Route::AboutDonate {},
                                class: "inline-flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground no-underline transition hover:bg-primary/90",
                                ZapIcon { class: "h-4 w-4 text-current".to_string() }
                                "Donate with sats"
                            }
                        }
                        ul { class: "list-disc pl-6 space-y-2",
                            li { "Contribute code on GitHub" }
                            li { "Report bugs and suggest features" }
                            li { "Share nostr.blue with others" }
                            li { "Fund a published zap goal or send a direct Lightning zap" }
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Legal" }
                        p { "By using nostr.blue, you agree to our:" }
                        ul { class: "list-disc pl-6 space-y-2",
                            li {
                                Link {
                                    to: crate::routes::Route::Terms {},
                                    class: "text-blue-500 hover:underline",
                                    "Terms of Service"
                                }
                            }
                            li {
                                Link {
                                    to: crate::routes::Route::Privacy {},
                                    class: "text-blue-500 hover:underline",
                                    "Privacy Policy"
                                }
                            }
                            li {
                                Link {
                                    to: crate::routes::Route::Cookies {},
                                    class: "text-blue-500 hover:underline",
                                    "Cookie Policy"
                                }
                            }
                            li {
                                Link {
                                    to: crate::routes::Route::Csae {},
                                    class: "text-blue-500 hover:underline",
                                    "Child Safety Standards"
                                }
                            }
                        }
                    }
                    section { class: "space-y-4",
                        h2 { class: "text-2xl font-semibold", "Acknowledgments" }
                        p { "nostr.blue is built on the shoulders of giants. Special thanks to:" }
                        ul { class: "list-disc pl-6 space-y-2",
                            li {
                                a {
                                    href: "https://rust-nostr.org",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "text-blue-500 hover:underline",
                                    "rust-nostr"
                                }
                                " - Comprehensive Nostr protocol implementation"
                            }
                            li {
                                a {
                                    href: "https://dioxuslabs.com",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "text-blue-500 hover:underline",
                                    "Dioxus"
                                }
                                " - Modern reactive web framework"
                            }
                            li { "The Nostr Community - For building the decentralized web" }
                        }
                    }
                    footer { class: "text-center text-sm text-muted-foreground mt-12 pt-8 border-t border-border",
                        p { class: "inline-flex items-center justify-center gap-1.5",
                            "Built with"
                            ZapIcon { class: "w-4 h-4 text-amber-500 inline".to_string() }
                            "on Nostr |"
                            a {
                                href: "https://github.com/patrickulrich/nostr.blue",
                                class: "text-blue-500 hover:underline",
                                "Open Source"
                            }
                        }
                    }
                }
            }
        }
    }
}
