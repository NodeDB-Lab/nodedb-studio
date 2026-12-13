//! The staged changes live in Studio, and so does every check a review
//! makes: NodeDB has neither staging nor a dry run.
//!
//! A staged change belongs to the user, server and database it was staged
//! on (`DesignKey`). One staged on another is never listed, reviewed or
//! applied here.

use std::rc::Rc;

use async_trait::async_trait;
use nodedb_client::native::pool::PoolConfig;

use crate::models::designer::DesignSchema;
use crate::models::designer::change::{
    ApplyReport, ChangeKind, ChangeReview, DryRun, PendingChange,
};
use crate::models::designer::ddl;
use crate::services::designer_data::DesignerData;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::connection::identity_of;
use crate::services::nodedb::designer::apply::{held, refused, wraps};
use crate::services::nodedb::designer::catalog::{read, revision};
use crate::services::nodedb::designer::check::{check, warnings};
use crate::services::nodedb::service::LibraryKey;
use crate::state::staged_changes::StagedChanges;

/// Whose staged changes, on which server address, in which database. A
/// saved connection can be pointed at another server under the same name,
/// so the address is part of it.
pub(in crate::services::nodedb) type DesignKey = (LibraryKey, String, String);

/// Where one call works. Every step of the call uses this, whatever happens
/// to the session meanwhile.
pub(super) struct Scope {
    pub key: DesignKey,
    pub client: Rc<NativeClient>,
    /// Opens a connection of its own to the same database.
    pub config: PoolConfig,
}

impl Scope {
    pub fn database(&self) -> &str {
        &self.key.2
    }
}

impl NodeDbConnectionService {
    pub(super) fn design_scope(&self) -> Result<Scope, StudioError> {
        let client = self.client(None)?;
        let session = self.session.borrow();
        let s = session.as_ref().ok_or(StudioError::NotConnected)?;
        Ok(Scope {
            key: (
                (s.connection.clone(), s.tenant_id.clone(), s.user.clone()),
                s.config.addr.clone(),
                s.database.clone(),
            ),
            client,
            config: PoolConfig {
                database: Some(s.database.clone()),
                ..s.config.clone()
            },
        })
    }

    /// Run `f` on the staged changes of `key`.
    pub(super) fn staged<T>(&self, key: &DesignKey, f: impl FnOnce(&mut StagedChanges) -> T) -> T {
        f(self.designs.borrow_mut().entry(key.clone()).or_default())
    }

    /// Studio's own checks over a fresh catalog read. The staged set is read
    /// after the catalog, so the revision covers exactly what was checked.
    pub(super) async fn review_on(&self, s: &Scope) -> Result<ChangeReview, StudioError> {
        let permission = identity_of(&s.client).await?.role;
        let schema = read(&s.client, s.database()).await?;
        let pending = self.staged(&s.key, |p| p.pending().to_vec());
        let (mut blocks, unsupported) = ddl::blocks(&pending);
        // The script on the screen is the request that goes out.
        for b in &mut blocks {
            if pending
                .iter()
                .any(|p| p.id == b.change_id && wraps(&p.kind))
            {
                b.lines.splice(0..0, ["BEGIN;".to_string(), String::new()]);
                b.lines.extend([String::new(), "COMMIT;".to_string()]);
            }
        }
        let (mut noted, mut errors) = (Vec::new(), Vec::new());
        let mut kept: Vec<PendingChange> = Vec::new();
        for change in &pending {
            noted.extend(warnings(&change.kind));
            match check(&schema.with_pending(&kept), change.kind.clone()) {
                Ok(kind) if kind == change.kind => kept.push(change.clone()),
                Ok(_) => errors.push(format!(
                    "{}: the field it covers changed after this was staged. Discard it and stage it again.",
                    change.title()
                )),
                Err(e) => {
                    let held = held(&s.client, &schema, &change.kind).await?;
                    errors.push(format!("{}: {e}{held}", change.title()));
                }
            }
        }
        Ok(ChangeReview {
            revision: revision(&s.key, &schema, &pending),
            blocks,
            unsupported,
            // A create changes no object that exists.
            dependents: Vec::new(),
            scan: None,
            locks: None,
            dry_run: if errors.is_empty() {
                DryRun::Completed { warnings: noted }
            } else {
                DryRun::Failed {
                    errors,
                    warnings: noted,
                }
            },
            permission,
            target: s.database().to_string(),
            // The server judges the rights when the statement runs.
            blocked: None,
        })
    }
}

#[async_trait(?Send)]
impl DesignerData for NodeDbConnectionService {
    async fn design_schema(&self) -> Result<DesignSchema, StudioError> {
        let s = self.design_scope()?;
        read(&s.client, s.database()).await
    }

    async fn pending_changes(&self) -> Result<Vec<PendingChange>, StudioError> {
        let s = self.design_scope()?;
        Ok(self.staged(&s.key, |p| p.pending().to_vec()))
    }

    async fn stage_change(
        &self,
        replace: Option<&str>,
        kind: ChangeKind,
    ) -> Result<PendingChange, StudioError> {
        let s = self.design_scope()?;
        let schema = read(&s.client, s.database()).await?;
        self.staged(&s.key, |p| {
            p.stage(replace, kind, |others, kind| {
                check(&schema.with_pending(others), kind)
            })
        })
    }

    async fn discard_change(&self, id: &str) -> Result<(), StudioError> {
        let s = self.design_scope()?;
        // What is staged on a collection the catalog holds stays.
        let exists = match self.staged(&s.key, |p| p.carries(id)) {
            Some(name) => {
                // The outer error is the time limit.
                let schema = self
                    .limited(async { Ok(read(&s.client, s.database()).await) })
                    .await
                    .map_err(|_| {
                        refused("The server did not answer in time. Nothing was discarded.")
                    })??;
                schema.collection(&name).is_some()
            }
            None => false,
        };
        self.staged(&s.key, |p| p.discard(id, exists))
    }

    async fn discard_all_changes(&self) -> Result<(), StudioError> {
        let s = self.design_scope()?;
        self.staged(&s.key, StagedChanges::clear);
        Ok(())
    }

    async fn review_changes(&self) -> Result<ChangeReview, StudioError> {
        self.review_on(&self.design_scope()?).await
    }

    async fn apply_changes(&self, revision: u64) -> Result<ApplyReport, StudioError> {
        self.apply_design(revision).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::models::designer::new::NewCollection;
    use crate::models::designer::{DesignIndex, ObjectState};
    use crate::models::schema::IndexKind;
    use crate::services::nodedb::service::silent;

    fn change(name: &str) -> ChangeKind {
        let mut f = NewCollection::blank("default");
        f.name = name.into();
        ChangeKind::CreateCollection(f)
    }

    /// Staged on one user, database, server or connection: never listed on
    /// another, and still there on the way back.
    #[tokio::test]
    async fn staged_changes_stay_with_the_session_they_were_staged_on() {
        use crate::services::nodedb::service::Session;
        type Edit = fn(&mut Session);
        let (_server, svc) = silent();
        let listed = async || svc.pending_changes().await.expect("pending").len();
        let home = svc.design_scope().expect("a session").key;
        svc.staged(&home, |p| p.stage(None, change("a"), |_, k| Ok(k)))
            .expect("staged");
        assert_eq!(listed().await, 1);
        let elsewhere: [(Edit, Edit); 5] = [
            (
                |s| s.database = "b".into(),
                |s| s.database = "default".into(),
            ),
            (|s| s.user = "bob".into(), |s| s.user = "alice".into()),
            (
                |s| s.tenant_id = "9".into(),
                |s| s.tenant_id = String::new(),
            ),
            (
                |s| s.connection = "x".into(),
                |s| s.connection = String::new(),
            ),
            (
                |s| s.config.addr.push('1'),
                |s| {
                    s.config.addr.pop();
                },
            ),
        ];
        for (leave, back) in elsewhere {
            let with = |f: Edit| {
                let mut session = svc.session.borrow_mut();
                f(session.as_mut().expect("a session"));
            };
            with(leave);
            assert_ne!(svc.design_scope().expect("a session").key, home);
            assert_eq!(listed().await, 0);
            svc.discard_all_changes().await.expect("none there");
            with(back);
            assert_eq!(svc.design_scope().expect("a session").key, home);
            assert_eq!(listed().await, 1);
        }
    }

    /// A discard that reads the catalog ends at the limit and keeps all.
    #[tokio::test]
    async fn a_discard_does_not_wait_for_a_silent_server() {
        let (_server, svc) = silent();
        let key = svc.design_scope().expect("a session").key;
        let add = |kind| svc.staged(&key, |p| p.stage(None, kind, |_, k| Ok(k)));
        let create = add(change("a")).expect("staged");
        add(ChangeKind::CreateIndex(DesignIndex {
            name: "ix_a".into(),
            collection: "a".into(),
            kind: IndexKind::Secondary,
            unique: Some(false),
            fields: vec!["body".into()],
            vector: None,
            declared: None,
            state: ObjectState::Draft,
        }))
        .expect("staged");
        let limit = Duration::from_secs(5);
        let end = tokio::time::timeout(limit, svc.discard_change(&create.id)).await;
        let end = end.expect("ends at its limit");
        assert!(
            matches!(&end, Err(e) if e.to_string().contains("Nothing was discarded")),
            "{end:?}"
        );
        assert_eq!(svc.pending_changes().await.expect("pending").len(), 2);
    }

    #[test]
    fn the_revision_covers_the_catalog_the_staged_set_and_whose_it_is() {
        let key = |db: &str| -> DesignKey {
            (
                ("c".into(), "1".into(), "alice".into()),
                "host:1".into(),
                db.into(),
            )
        };
        let empty = DesignSchema::default();
        let staged = [PendingChange {
            id: "chg-1".into(),
            kind: change("a"),
        }];
        let base = revision(&key("a"), &empty, &staged);
        assert_eq!(base, revision(&key("a"), &empty, &staged));
        assert_ne!(base, revision(&key("b"), &empty, &staged));
        assert_ne!(base, revision(&key("a"), &empty, &[]));
        let grown = empty.with_pending(&[PendingChange {
            id: "chg-2".into(),
            kind: change("b"),
        }]);
        assert_ne!(base, revision(&key("a"), &grown, &staged));
    }
}
