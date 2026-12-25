use crate::state::{NavState, ToastMessage};
use dioxus::prelude::*;
use std::time::Duration;

#[component]
pub fn GlobalToast() -> Element {
    let nav = use_context::<NavState>();
    let mut rendered = use_signal(|| None::<ToastMessage>);
    let mut closing = use_signal(|| false);
    let mut anim_seq = use_signal(|| 0u64);

    use_effect(move || {
        let current = nav.toast.read().clone();
        let seq = anim_seq.peek().wrapping_add(1);
        anim_seq.set(seq);
        match current {
            Some(msg) => {
                closing.set(false);
                rendered.set(Some(msg));
            }
            None => {
                if rendered.peek().is_some() {
                    closing.set(true);
                    spawn(async move {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        if *anim_seq.peek() == seq && nav.toast.peek().is_none() {
                            closing.set(false);
                            rendered.set(None);
                        }
                    });
                }
            }
        }
    });

    let Some(msg) = rendered() else {
        return rsx! {};
    };

    let mut cls = String::from("global-toast");
    if msg.is_error {
        cls.push_str(" is-error");
    }
    if closing() {
        cls.push_str(" is-closing");
    }

    rsx! {
        div { class: "global-toast-wrap", role: "status", aria_live: "polite",
            div { class: "{cls}", key: "toast-{msg.seq}", "{msg.text}" }
        }
    }
}
