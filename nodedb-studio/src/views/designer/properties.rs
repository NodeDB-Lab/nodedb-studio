//! The Properties panel: the selected object's definition and DDL, or the
//! form that stages a new index or reference.

use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::components::panel::{Panel, PanelSize};
use crate::models::designer::change::{ChangeKind, PendingChange};
use crate::models::designer::{DesignIndex, DesignSchema, ObjectState};
use crate::state::caps::designer::designer_caps;
use crate::state::designer::{DesignerState, Inspector, InspectorTab, Target};
use crate::state::gates::use_caps;
use crate::views::designer::properties_collection::{CollectionInspector, ReferenceInspector};
use crate::views::designer::properties_index::{IndexInspector, NewIndexForm, NewReferenceForm};

pub const SURFACE: crate::state::workspace::Surface = crate::state::workspace::Surface::Designer;
pub const PROPERTIES_SIZE: PanelSize = PanelSize::width(300.0, 280.0, 520.0);

/// The heading of an inspector: what kind of object, its name, its state.
#[component]
pub fn InspectorHead(icon: Icon, kind: String, title: String, state: ObjectState) -> Element {
    rsx! {
        div { class: "insp-head",
            div { class: "insp-kind",
                span { class: "insp-glyph", Ico { icon, size: 18 } }
                span { "{kind}" }
            }
            div { class: "insp-title",
                h3 { "{title}" }
                if state.is_draft() {
                    span { class: "badge outline", "Draft" }
                }
            }
        }
    }
}

/// The open tab of an object, and whether it has a DDL tab: a staged one
/// has, and one that exists where the server knows its statement.
pub fn use_tab(draft: bool) -> (InspectorTab, bool) {
    let ddl = designer_caps(use_caps().as_ref()).ddl || draft;
    let tab = use_context::<Signal<DesignerState>>().read().tab;
    (if ddl { tab } else { InspectorTab::Definition }, ddl)
}

/// Definition and DDL.
#[component]
pub fn InspectorTabs(active: InspectorTab, ddl: bool) -> Element {
    let mut state = use_context::<Signal<DesignerState>>();
    rsx! {
        div { class: "tab-bar sub insp-tabs", role: "tablist",
            for tab in InspectorTab::ALL.into_iter().filter(|t| ddl || *t != InspectorTab::Ddl) {
                button {
                    key: "{tab.label()}",
                    class: if tab == active { "tab active" } else { "tab" },
                    role: "tab",
                    "aria-selected": "{tab == active}",
                    onclick: move |_| state.write().tab = tab,
                    "{tab.label()}"
                }
            }
        }
    }
}

/// The staged index `name`, with the id of its change.
pub fn staged_index(pending: &[PendingChange], name: &str) -> Option<(String, DesignIndex)> {
    pending.iter().find_map(|p| match &p.kind {
        ChangeKind::CreateIndex(i) => (i.name == name).then(|| (p.id.clone(), i.clone())),
        ChangeKind::CreateCollection(_) | ChangeKind::AddReference(_) => None,
    })
}

#[component]
pub fn PropertiesPanel(schema: DesignSchema, pending: Vec<PendingChange>) -> Element {
    let state = use_context::<Signal<DesignerState>>();
    let (inspector, selected) = {
        let s = state.read();
        (s.inspector.clone(), s.selected.clone())
    };
    rsx! {
        Panel {
            surface: SURFACE,
            id: "properties",
            title: "Properties",
            size: PROPERTIES_SIZE,
            match inspector {
                Inspector::NewIndex(form) => rsx! { NewIndexForm { form, schema } },
                Inspector::NewReference(form) => rsx! { NewReferenceForm { form, schema } },
                Inspector::Selection => match selected {
                    Some(Target::Index(name)) => rsx! { IndexInspector { name, schema, pending } },
                    Some(Target::Collection(name)) => rsx! { CollectionInspector { name, schema, pending } },
                    Some(Target::Reference(id)) => rsx! { ReferenceInspector { id, schema, pending } },
                    None => rsx! {
                        div { class: "async-empty",
                            "Select a collection, index, or reference to see its definition."
                        }
                    },
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::time::Duration;

    use dioxus::dioxus_core::NoOpMutations;
    use dioxus::prelude::*;
    use dioxus::router::RouterContext;

    use crate::app::scope_tests::{CONNECTION, at_app, connect, in_studio, mount};
    use crate::models::designer::change::ChangeKind;
    use crate::models::designer::new::NewCollection;
    use crate::models::designer::{LogicalReference, ObjectState};
    use crate::models::schema::FieldType;
    use crate::routes::Route;
    use crate::services::backend::Backend;
    use crate::state::designer::{DesignerState, Target};

    /// Draw until nothing is left to do.
    async fn settle(dom: &mut VirtualDom) {
        dom.render_immediate(&mut NoOpMutations);
        while tokio::time::timeout(Duration::from_millis(20), dom.wait_for_work())
            .await
            .is_ok()
        {
            dom.render_immediate(&mut NoOpMutations);
        }
    }

    /// One component shows a staged object and one that exists, so both
    /// have to call the same hooks. A hook less for one of them unmounts the
    /// app, with every staged change and the open query text.
    #[tokio::test]
    async fn the_selection_moves_between_staged_and_existing_objects() {
        let mut dom = mount();
        connect(&mut dom, CONNECTION, false).await;
        let backend: Rc<dyn Backend> = at_app(&dom);
        let exists = backend.design_schema().await.expect("reads");
        let reference = exists.references.first().expect("a reference");
        let index = (exists.collections.iter())
            .find_map(|c| c.indexes.first())
            .expect("an index");

        let mut form = NewCollection::blank(&exists.database);
        form.name = "staged_one".into();
        form.add_field("code", FieldType::Uuid, false, false);
        let mut staged_index = index.clone();
        staged_index.name = "staged_index".into();
        staged_index.state = ObjectState::Draft;
        let staged_reference = LogicalReference {
            id: String::new(),
            from_collection: form.name.clone(),
            from_field: "code".into(),
            state: ObjectState::Draft,
            ..reference.clone()
        };
        let mut staged = Vec::new();
        for kind in [
            ChangeKind::CreateCollection(form),
            ChangeKind::CreateIndex(staged_index),
            ChangeKind::AddReference(staged_reference),
        ] {
            let change = backend.stage_change(None, kind).await.expect("stages");
            staged.push(Target::of(&change));
        }
        let existing = [
            Target::Collection(exists.collections[0].name().to_string()),
            Target::Index(index.name.clone()),
            Target::Reference(reference.id.clone()),
        ];

        let mut state: Signal<DesignerState> = in_studio(&dom).expect("a studio");
        let nav: RouterContext = in_studio(&dom).expect("a router");
        dom.in_scope(ScopeId::APP, || nav.push(Route::Designer {}));
        settle(&mut dom).await;
        for (staged, existing) in staged.into_iter().zip(existing) {
            for (target, draft) in [(staged.clone(), true), (existing, false), (staged, true)] {
                dom.in_runtime(|| state.write().select(target.clone()));
                settle(&mut dom).await;
                let html = dioxus_ssr::render(&dom);
                let title = html.split("insp-title").nth(1);
                let title = title.and_then(|t| t.split("</div>").next());
                let shown = title.map(|t| t.contains("Draft"));
                assert_eq!(shown, Some(draft), "{target:?}: {title:?}");
            }
        }
    }
}
