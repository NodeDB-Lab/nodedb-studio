//! Index and reference forms in Properties: a staged index edited in place,
//! and the forms that stage a new one.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::designer::change::{ChangeKind, PendingChange};
use crate::models::designer::ddl;
use crate::models::designer::form::{IndexForm, ReferenceForm};
use crate::models::designer::{DesignSchema, IndexChoice, VectorMetric};
use crate::services::backend::Backend;
use crate::state::designer::{DesignerState, Inspector, InspectorTab};
use crate::views::designer::card::index_icon;
use crate::views::designer::ddl_view::Ddl;
use crate::views::designer::properties::{InspectorHead, InspectorTabs, staged_index, use_tab};
use crate::views::designer::tasks;

fn metric_of(label: &str) -> VectorMetric {
    VectorMetric::ALL
        .into_iter()
        .find(|m| m.ddl() == label)
        .unwrap_or(VectorMetric::Cosine)
}

fn choice_of(label: &str) -> IndexChoice {
    IndexChoice::ALL
        .into_iter()
        .find(|c| c.label() == label)
        .unwrap_or(IndexChoice::Secondary)
}

/// Name, collection, field, and index type.
#[component]
fn IndexFields(
    form: IndexForm,
    schema: DesignSchema,
    disabled: bool,
    /// Off: an index of the catalog, which lists no metric.
    metric_known: bool,
    on_name: EventHandler<String>,
    on_change: EventHandler<IndexForm>,
) -> Element {
    let owner = schema.collection(&form.collection);
    let fields: Vec<String> = owner
        .map(|c| {
            c.fields_for(form.choice)
                .iter()
                .map(|f| f.name().to_string())
                .collect()
        })
        .unwrap_or_default();
    let edit = {
        let (form, schema) = (form.clone(), schema.clone());
        move |change: Box<dyn FnOnce(&mut IndexForm)>| {
            let mut next = form.clone();
            next.edit(&schema, change);
            on_change.call(next);
        }
    };
    let (e1, e2, e3, e4) = (edit.clone(), edit.clone(), edit.clone(), edit);
    rsx! {
        div { class: "field",
            label { r#for: "ix-name", "Name" }
            input {
                id: "ix-name",
                class: "input mono",
                value: "{form.name}",
                disabled,
                spellcheck: "false",
                onchange: move |e| on_name.call(e.value()),
            }
        }
        div { class: "field",
            label { r#for: "ix-collection", "Collection" }
            select {
                id: "ix-collection",
                class: "select native",
                disabled,
                onchange: move |e| {
                    let v = e.value();
                    e1(Box::new(move |f| f.collection = v));
                },
                for c in schema.collections.iter() {
                    option {
                        key: "{c.name()}",
                        value: "{c.name()}",
                        selected: c.name() == form.collection,
                        "{c.name()}"
                    }
                }
            }
        }
        div { class: "field",
            label { r#for: "ix-field", "Field" }
            select {
                id: "ix-field",
                class: "select native",
                disabled: disabled || fields.is_empty(),
                onchange: move |e| {
                    let v = e.value();
                    e2(Box::new(move |f| f.field = v));
                },
                if fields.is_empty() {
                    option { value: "", selected: true, "No field fits" }
                }
                for f in fields.iter() {
                    option { key: "{f}", value: "{f}", selected: *f == form.field, "{f}" }
                }
            }
        }
        div { class: "field",
            label { r#for: "ix-type", "Index type" }
            select {
                id: "ix-type",
                class: "select native",
                disabled,
                onchange: move |e| {
                    let v = choice_of(&e.value());
                    e3(Box::new(move |f| f.choice = v));
                },
                for c in IndexChoice::ALL {
                    option {
                        key: "{c.label()}",
                        value: "{c.label()}",
                        selected: c == form.choice,
                        "{c.label()}"
                    }
                }
            }
        }
        if form.choice == IndexChoice::Vector {
            div { class: "field",
                label { r#for: "ix-metric", "Metric" }
                select {
                    id: "ix-metric",
                    class: "select native",
                    disabled,
                    onchange: move |e| {
                        let v = metric_of(&e.value());
                        e4(Box::new(move |f| f.metric = v));
                    },
                    if !metric_known {
                        option { value: "", selected: true, "Not reported" }
                    }
                    for m in VectorMetric::ALL {
                        option {
                            key: "{m.ddl()}",
                            value: "{m.ddl()}",
                            selected: metric_known && m == form.metric,
                            "{m.ddl()}"
                        }
                    }
                }
            }
        }
    }
}

fn preview(form: &IndexForm, schema: &DesignSchema) -> Vec<String> {
    ddl::index_lines(&form.to_index(schema))
}

/// The New index form.
#[component]
pub fn NewIndexForm(form: IndexForm, schema: DesignSchema) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let mut state = use_context::<Signal<DesignerState>>();
    let issues = form.issues(&schema);
    let error = state.read().form_error.clone();
    let lines = preview(&form, &schema);
    let stage = {
        let (form, schema) = (form.clone(), schema.clone());
        move |_| {
            let kind = ChangeKind::CreateIndex(form.to_index(&schema));
            tasks::stage(state, backend.clone(), None, kind);
        }
    };
    rsx! {
        div { class: "inspector insp-form",
            div { class: "insp-head",
                div { class: "insp-title", h3 { "New index" } }
                p { class: "insp-sub", "Staged first. The database changes only after review." }
            }
            IndexFields {
                form: form.clone(),
                schema: schema.clone(),
                disabled: false,
                metric_known: true,
                on_name: {
                    let form = form.clone();
                    move |name: String| {
                        let mut next = form.clone();
                        next.name = name;
                        state.write().inspector = Inspector::NewIndex(next);
                    }
                },
                on_change: move |next| state.write().inspector = Inspector::NewIndex(next),
            }
            for message in issues.iter() {
                div { key: "{message}", class: "field-error", "{message}" }
            }
            if let Some(e) = error {
                div { class: "field-error", role: "alert", "{e}" }
            }
            div { class: "insp-label", "DDL preview" }
            Ddl { lines }
            div { class: "inspector-actions",
                button {
                    class: "btn primary",
                    disabled: !issues.is_empty() || state.read().staging,
                    onclick: stage,
                    "Stage index"
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        let mut s = state.write();
                        s.inspector = Inspector::Selection;
                        s.form_error = None;
                    },
                    "Cancel"
                }
            }
        }
    }
}

/// The New reference form: workspace metadata, not a constraint.
#[component]
pub fn NewReferenceForm(form: ReferenceForm, schema: DesignSchema) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let mut state = use_context::<Signal<DesignerState>>();
    let issues = form.issues(&schema);
    let error = state.read().form_error.clone();
    let fields_of = |c: &str| -> Vec<String> {
        schema
            .collection(c)
            .map(|c| c.fields.iter().map(|f| f.name().to_string()).collect())
            .unwrap_or_default()
    };
    let (from_fields, to_fields) = (
        fields_of(&form.from_collection),
        fields_of(&form.to_collection),
    );
    let edit = {
        let (form, schema) = (form.clone(), schema.clone());
        move |change: Box<dyn FnOnce(&mut ReferenceForm)>| {
            let mut next = form.clone();
            change(&mut next);
            next.settle(&schema);
            state.write().inspector = Inspector::NewReference(next);
        }
    };
    let (mut e1, mut e2, mut e3, mut e4) = (edit.clone(), edit.clone(), edit.clone(), edit);
    let stage = {
        let form = form.clone();
        move |_| {
            let kind = ChangeKind::AddReference(form.to_reference());
            tasks::stage(state, backend.clone(), None, kind);
        }
    };
    rsx! {
        div { class: "inspector insp-form",
            div { class: "insp-head",
                div { class: "insp-title", h3 { "New logical reference" } }
                p { class: "insp-sub",
                    "A design annotation. NodeDB does not enforce it, and no DDL runs."
                }
            }
            div { class: "field",
                label { r#for: "rf-from-c", "From collection" }
                select {
                    id: "rf-from-c",
                    class: "select native",
                    onchange: move |e| {
                        let v = e.value();
                        e1(Box::new(move |f| f.from_collection = v));
                    },
                    for c in schema.collections.iter() {
                        option { key: "{c.name()}", value: "{c.name()}", selected: c.name() == form.from_collection, "{c.name()}" }
                    }
                }
            }
            div { class: "field",
                label { r#for: "rf-from-f", "Field that holds it" }
                select {
                    id: "rf-from-f",
                    class: "select native",
                    onchange: move |e| {
                        let v = e.value();
                        e2(Box::new(move |f| f.from_field = v));
                    },
                    for f in from_fields.iter() {
                        option { key: "{f}", value: "{f}", selected: *f == form.from_field, "{f}" }
                    }
                }
            }
            div { class: "field",
                label { r#for: "rf-to-c", "References collection" }
                select {
                    id: "rf-to-c",
                    class: "select native",
                    onchange: move |e| {
                        let v = e.value();
                        e3(Box::new(move |f| f.to_collection = v));
                    },
                    for c in schema.collections.iter() {
                        option { key: "{c.name()}", value: "{c.name()}", selected: c.name() == form.to_collection, "{c.name()}" }
                    }
                }
            }
            div { class: "field",
                label { r#for: "rf-to-f", "References field" }
                select {
                    id: "rf-to-f",
                    class: "select native",
                    onchange: move |e| {
                        let v = e.value();
                        e4(Box::new(move |f| f.to_field = v));
                    },
                    for f in to_fields.iter() {
                        option { key: "{f}", value: "{f}", selected: *f == form.to_field, "{f}" }
                    }
                }
            }
            for message in issues.iter() {
                div { key: "{message}", class: "field-error", "{message}" }
            }
            if let Some(e) = error {
                div { class: "field-error", role: "alert", "{e}" }
            }
            div { class: "inspector-actions",
                button {
                    class: "btn primary",
                    disabled: !issues.is_empty() || state.read().staging,
                    onclick: stage,
                    "Stage reference"
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        let mut s = state.write();
                        s.inspector = Inspector::Selection;
                        s.form_error = None;
                    },
                    "Cancel"
                }
            }
        }
    }
}

/// A selected index. A staged one edits in place. An applied one reads.
#[component]
pub fn IndexInspector(name: String, schema: DesignSchema, pending: Vec<PendingChange>) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let state = use_context::<Signal<DesignerState>>();
    // The catalog can hold an index of the same name. An edit starts from
    // what is staged.
    let (change_id, index) = staged_index(&pending, &name).unzip();
    let Some(index) = index.or_else(|| schema.index(&name).cloned()) else {
        return rsx! { div { class: "async-empty", "`{name}` is no longer in the schema." } };
    };
    let (error, staging) = {
        let s = state.read();
        (s.form_error.clone(), s.staging)
    };
    // An index a staged collection brings is a draft with no change of its own.
    let draft = index.state.is_draft();
    let (tab, ddl) = use_tab(draft);
    let form = IndexForm::of(&index, change_id.as_deref().unwrap_or_default());
    let editable = change_id.is_some();
    let lines = ddl::index_lines(&index);
    let kind = index
        .choice()
        .map(|c| format!("{} index", c.label()))
        .unwrap_or_else(|| "Index".to_string());
    // Drafts never list their own name as a clash: the server compares
    // against every other staged change.
    let restage = {
        let (backend, schema) = (backend.clone(), schema.clone());
        move |next: IndexForm| {
            let kind = ChangeKind::CreateIndex(next.to_index(&schema));
            tasks::stage(state, backend.clone(), next.replace, kind);
        }
    };
    let rename = {
        let (restage, form) = (restage.clone(), form.clone());
        move |name: String| {
            let mut next = form.clone();
            next.name = name;
            restage(next);
        }
    };
    let discard = {
        let backend = backend.clone();
        let id = change_id.clone().unwrap_or_default();
        move |_| {
            let (backend, id) = (backend.clone(), id.clone());
            spawn_forever(async move { tasks::discard(state, backend, id).await });
        }
    };
    rsx! {
        div { class: "inspector",
            InspectorHead {
                icon: index_icon(&index),
                kind,
                title: index.name.clone(),
                state: index.state,
            }
            InspectorTabs { active: tab, ddl }
            match tab {
                InspectorTab::Definition => rsx! {
                    div { class: "insp-form",
                        IndexFields {
                            form: form.clone(),
                            schema: schema.clone(),
                            disabled: !editable || staging,
                            metric_known: index.vector.is_some(),
                            on_name: rename,
                            on_change: restage,
                        }
                        if let Some(e) = error {
                            div { class: "field-error", role: "alert", "{e}" }
                        }
                        if ddl {
                            div { class: "insp-label", "DDL preview" }
                            Ddl { lines }
                        }
                    }
                },
                InspectorTab::Ddl => rsx! {
                    div { class: "insp-form",
                        Ddl { lines }
                        if !draft {
                            p { class: "insp-sub",
                                "Generated from the catalog. The server does not store the statement."
                            }
                        }
                    }
                },
            }
            div { class: "inspector-note insp-note",
                if draft {
                    span { class: "insp-status",
                        crate::components::icon::Ico { icon: crate::components::icon::Icon::Info, size: 16 }
                        "Not applied to database"
                    }
                    if editable {
                        button { class: "link-btn", onclick: discard, "Discard draft" }
                    }
                } else {
                    span { class: "insp-status",
                        crate::components::icon::Ico { icon: crate::components::icon::Icon::CircleCheck, size: 16 }
                        "Applied to database"
                    }
                    button {
                        class: "link-btn",
                        disabled: true,
                        title: "Dropping an index has no designed flow yet",
                        "Drop index"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::collection::Attached;
    use crate::models::designer::new::NewCollection;
    use crate::models::designer::{DesignIndex, ObjectState};
    use crate::models::schema::{FieldType, IndexKind};
    use crate::services::nodedb::NodeDbConnectionService;
    use crate::state::caps::designer::DesignerCaps;
    use crate::state::connection::ActiveConnection;
    use crate::state::gates::test_caps;

    fn render(caps: DesignerCaps, applied: bool, pending: Vec<PendingChange>) -> String {
        #[derive(Clone, PartialEq)]
        struct Seed(DesignerCaps, bool, Vec<PendingChange>);
        fn app(seed: Seed) -> Element {
            let mut caps = test_caps();
            caps.designer_caps = seed.0;
            use_context_provider(|| {
                Signal::new(Some(ActiveConnection {
                    name: "c".into(),
                    sub: String::new(),
                    display_name: "alice".into(),
                    user: "alice".into(),
                    role: "readwrite".into(),
                    capabilities: caps,
                    current_database: "default".into(),
                }))
            });
            // The tab stays open from an object that has one.
            use_context_provider(|| {
                Signal::new(DesignerState {
                    tab: InspectorTab::Ddl,
                    ..DesignerState::default()
                })
            });
            use_context_provider(|| Rc::new(NodeDbConnectionService::default()) as Rc<dyn Backend>);
            let mut form = NewCollection::blank("default");
            form.name = "a".into();
            form.add_field("body", FieldType::String { max: None }, false, false);
            let mut other = form.clone();
            other.name = "b".into();
            let other = other.to_design().applied();
            form.set_attached(Attached::FullText, true);
            let mut c = form.to_design();
            if seed.1 {
                c = c.applied();
            }
            let schema = DesignSchema {
                collections: vec![c, other],
                ..DesignSchema::default()
            };
            // As the page draws it.
            let schema = schema.with_pending(&seed.2);
            rsx! { IndexInspector { name: "idx_a_body", schema, pending: seed.2 } }
        }
        let mut dom = VirtualDom::new_with_props(app, Seed(caps, applied, pending));
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    /// NodeDB returns no DDL of an object, so Studio shows none of its own
    /// for one that exists. A staged one shows what goes out.
    #[test]
    fn an_index_that_exists_on_a_server_shows_no_statement() {
        let real = DesignerCaps::nodedb_0_7();
        let html = render(real, true, vec![]);
        assert!(html.contains("Applied to database"), "{html}");
        assert!(!html.contains("DDL") && !html.contains("CREATE"), "{html}");
        let html = render(real, false, vec![]);
        assert!(html.contains("Not applied to database"), "{html}");
        assert!(html.contains("DDL") && html.contains("CREATE"), "{html}");
        let html = render(DesignerCaps::all(), true, vec![]);
        assert!(html.contains("DDL") && html.contains("CREATE"), "{html}");
    }

    /// The catalog can hold an index of the staged one's name: another
    /// session made it, or an apply lost its answer. A rename starts from
    /// what Properties shows, and the catalog does not list UNIQUE.
    #[test]
    fn a_staged_index_shows_itself_not_the_one_of_its_name() {
        let staged = PendingChange {
            id: "chg-1".into(),
            kind: ChangeKind::CreateIndex(DesignIndex {
                name: "idx_a_body".into(),
                collection: "b".into(),
                kind: IndexKind::Secondary,
                unique: Some(true),
                fields: vec!["body".into()],
                vector: None,
                declared: None,
                state: ObjectState::Draft,
            }),
        };
        let html = render(DesignerCaps::nodedb_0_7(), true, vec![staged]);
        assert!(html.contains("Unique index"), "{html}");
        assert!(html.contains("Not applied to database"), "{html}");
        assert!(html.contains("Discard draft"), "{html}");
        assert!(html.contains("CREATE UNIQUE INDEX"), "{html}");
    }
}
