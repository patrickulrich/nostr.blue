use crate::components::icons::XIcon;
use crate::components::login_section::AuthSignInCard;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::routes::Route;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct LoginModalProps {
    pub on_close: EventHandler<()>,
}

#[component]
pub fn LoginModal(props: LoginModalProps) -> Element {
    let navigator = use_navigator();
    let open = use_signal(|| true);
    let on_close_for_auth = props.on_close;
    let on_close_for_welcome = props.on_close;
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                props.on_close.call(());
            })),
            div { class: "sticky top-0 z-10 bg-card/95 backdrop-blur-md border-b border-border px-6 py-4 flex items-center justify-between",
                DialogTitle { class: "text-xl font-bold text-foreground", "Sign In" }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| props.on_close.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            AuthSignInCard {
                in_modal: true,
                on_authenticated: move |_| on_close_for_auth.call(()),
                on_open_welcome: Some(EventHandler::new(move |_| {
                    on_close_for_welcome.call(());
                    navigator.push(Route::Welcome {});
                })),
            }
        }
    }
}
