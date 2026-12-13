use crate::components::login_section::LoginSection;
use dioxus::prelude::*;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;

#[derive(Props, Clone, PartialEq)]
pub struct LoginModalProps {
    pub on_close: EventHandler<()>,
}

#[component]
pub fn LoginModal(props: LoginModalProps) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[90vh] overflow-y-auto".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                props.on_close.call(());
            })),
            div { class: "sticky top-0 bg-card border-b border-border px-6 py-4 flex items-center justify-between",
                DialogTitle { class: "text-xl font-bold text-foreground", "Sign In" }
                button {
                    class: "text-muted-foreground hover:text-foreground text-2xl",
                    onclick: move |_| props.on_close.call(()),
                    "×"
                }
            }
            LoginSection {}
        }
    }
}
