//! A button for an act that cannot be undone: the first click asks, the
//! second one acts.

use dioxus::prelude::*;

#[component]
pub fn ConfirmButton(
    /// What the button does, such as "Delete".
    label: String,
    /// What is lost, as one full sentence.
    warning: String,
    disabled: bool,
    onconfirm: EventHandler<()>,
) -> Element {
    let mut asking = use_signal(|| false);
    if !asking() {
        return rsx! {
            button {
                class: "btn sm danger",
                r#type: "button",
                disabled,
                onclick: move |_| asking.set(true),
                "{label}"
            }
        };
    }
    rsx! {
        div { class: "callout warn", role: "alertdialog", "aria-label": "{label}",
            div { class: "stack",
                span { "{warning}" }
                div { class: "row",
                    button {
                        class: "btn sm danger",
                        r#type: "button",
                        disabled,
                        onclick: move |_| {
                            asking.set(false);
                            onconfirm.call(());
                        },
                        "Yes, {label}"
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        autofocus: true,
                        onclick: move |_| asking.set(false),
                        "Cancel"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_view_asks_nothing_and_offers_no_yes() {
        fn app() -> Element {
            rsx! {
                ConfirmButton {
                    label: "Delete",
                    warning: "It is gone.",
                    disabled: false,
                    onconfirm: move |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Delete"), "{html}");
        assert!(
            !html.contains("Yes") && !html.contains("It is gone"),
            "{html}"
        );
    }
}
