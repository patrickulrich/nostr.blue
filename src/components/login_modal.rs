use crate::components::icons::XIcon;
use crate::components::login_section::AuthSignInCard;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::routes::Route;
use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginModalMode {
    #[default]
    SignIn,
    AddAccount,
}

#[derive(Props, Clone, PartialEq)]
pub struct LoginModalProps {
    pub on_close: EventHandler<()>,
    #[props(default)]
    pub mode: LoginModalMode,
}

#[component]
pub fn LoginModal(props: LoginModalProps) -> Element {
    let navigator = use_navigator();
    let open = use_signal(|| true);
    let mut close_locked = use_signal(|| false);
    let is_add_account = props.mode == LoginModalMode::AddAccount;
    let on_close_for_auth = props.on_close;
    let on_close_for_welcome = props.on_close;
    let locked = *close_locked.read();

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            dismissible: !locked,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*close_locked.peek() {
                    props.on_close.call(());
                }
            })),
            div { class: "sticky top-0 z-10 bg-card/95 backdrop-blur-md border-b border-border px-6 py-4 flex items-center justify-between gap-3",
                div { class: "min-w-0",
                    DialogTitle { class: "text-xl font-bold text-foreground",
                        if is_add_account { "Add Account" } else { "Sign In" }
                    }
                    if is_add_account {
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Your active session stays undisturbed if you cancel."
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    title: if locked { "Confirm saving your recovery key before closing" } else { "Close" },
                    disabled: locked,
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed shrink-0",
                    onclick: move |_| {
                        if !*close_locked.peek() {
                            props.on_close.call(());
                        }
                    },
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            AuthSignInCard {
                in_modal: true,
                add_account_mode: is_add_account,
                on_authenticated: move |_| on_close_for_auth.call(()),
                on_lock_close: Some(EventHandler::new(move |is_locked| {
                    close_locked.set(is_locked);
                })),
                on_open_welcome: (!is_add_account).then(|| {
                    EventHandler::new(move |_| {
                        on_close_for_welcome.call(());
                        navigator.push(Route::Welcome {});
                    })
                }),
            }
        }
    }
}
