//! The session's shelf of `library.json`: saved queries and dashboards.
//!
//! The file is the only copy. A change locks it, reads it, applies the
//! change and writes it back, so two Studio windows keep each other's work,
//! and the user learns of a write that failed. A file that cannot be read is
//! never written over.

use std::path::Path;

use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::saved::{blocking, unreadable};
use crate::state::library::{Library, Owner, Shelf};
use crate::state::persist::{LIBRARY, PersistError};

fn read(dir: &Path) -> Result<Library, StudioError> {
    let file = LIBRARY.read_in(dir);
    Ok(file
        .map_err(|e| unreadable("saved queries and dashboards", e))?
        .unwrap_or_default())
}

fn not_saved(e: PersistError) -> StudioError {
    StudioError::Refused {
        reason: format!("The change was not saved: {e}."),
    }
}

/// Run `f` on the library and store what it did. An error stores nothing.
pub(super) fn update<T>(
    dir: &Path,
    f: impl FnOnce(&mut Library) -> Result<T, StudioError>,
) -> Result<T, StudioError> {
    let _lock = LIBRARY.lock_in(dir).map_err(not_saved)?;
    let mut library = read(dir)?;
    let out = f(&mut library)?;
    LIBRARY.write_in(dir, &library).map_err(not_saved)?;
    Ok(out)
}

impl NodeDbConnectionService {
    /// Whose shelf the session uses, and the database it is on.
    fn shelf_of(&self) -> Result<(Owner, String), StudioError> {
        let session = self.session.borrow();
        let s = session.as_ref().ok_or(StudioError::NotConnected)?;
        Ok((s.owner(), s.database.clone()))
    }

    /// Read the session's shelf. `f` also gets the session's database.
    pub(super) async fn read_shelf<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Shelf, &str) -> Result<T, StudioError> + Send + 'static,
    ) -> Result<T, StudioError> {
        let (owner, database) = self.shelf_of()?;
        let Some(persist) = &self.persist else {
            return f(self.library.borrow_mut().shelf(&owner), &database);
        };
        let dir = persist.dir()?.to_owned();
        blocking(move || f(read(&dir)?.shelf(&owner), &database)).await?
    }

    /// Change the session's shelf. The answer comes once it is on disk.
    pub(super) async fn change_shelf<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Shelf, &str) -> Result<T, StudioError> + Send + 'static,
    ) -> Result<T, StudioError> {
        let (owner, database) = self.shelf_of()?;
        let Some(persist) = &self.persist else {
            return f(self.library.borrow_mut().shelf(&owner), &database);
        };
        let dir = persist.dir()?.to_owned();
        blocking(move || update(&dir, |l| f(l.shelf(&owner), &database))).await?
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::models::connections::{AuthMethod, ConnectionDraft, ConnectionTarget, TlsConfig};
    use crate::models::timeseries::TimeSpan;
    use crate::models::timeseries::dashboard::Dashboard;
    use crate::models::workbench::console::{HistoryQuery, HistoryWindow, Protocol};
    use crate::models::workbench::saved_query::SaveQuery;
    use crate::services::connection_service::ConnectionService;
    use crate::services::nodedb::saved::{Fake, Vault};
    use crate::services::nodedb::service::{Session, pool_config};
    use crate::services::timeseries_data::TimeseriesData;
    use crate::services::workbench_data::WorkbenchData;
    use crate::state::connections_registry::Credentials;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("nodedb-studio-library-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn draft(name: &str) -> ConnectionDraft {
        ConnectionDraft {
            name: name.into(),
            target: ConnectionTarget::Origin {
                host: "127.0.0.1".into(),
                port: 1,
            },
            database: String::new(),
            auth: AuthMethod::UserPassword,
            username: "alice".into(),
            keychain: false,
            tls: TlsConfig::default(),
            auth_url: None,
            auth_metrics_url: None,
        }
    }

    /// A Studio window on `dir`, signed in to the connection made at
    /// `connection`. No server.
    fn window(dir: &Path, connection: i64) -> NodeDbConnectionService {
        let vault = Vault::Fake(Arc::new(Fake::default()));
        let svc = NodeDbConnectionService::persistent_in(dir.to_path_buf(), vault);
        let d = draft("a");
        let config =
            pool_config(&d.target, d.auth, &d.username, None, &d.tls, "").expect("a config");
        let mut session = Session::new(config, "main".into(), "0.7.0".into(), "alice");
        session.connection = connection;
        session.tenant_id = "1".into();
        *svc.session.borrow_mut() = Some(session);
        svc
    }

    fn query(name: &str) -> SaveQuery {
        SaveQuery {
            id: None,
            name: name.into(),
            folder: None,
            database: "main".into(),
            sql: "SELECT 1".into(),
            params: Vec::new(),
            tags: Vec::new(),
        }
    }

    fn untitled() -> Dashboard {
        Dashboard::untitled(TimeSpan::new(0, 86_400))
    }

    async fn names(svc: &NodeDbConnectionService) -> (Vec<String>, Vec<String>) {
        let queries = svc.query_library().await.expect("reads").queries;
        let dashboards = svc.dashboards().await.expect("reads");
        (
            queries.into_iter().map(|q| q.name).collect(),
            dashboards.into_iter().map(|d| d.name).collect(),
        )
    }

    #[tokio::test]
    async fn a_restart_finds_queries_and_dashboards_but_no_history() {
        let dir = scratch("restart");
        let one = window(&dir, 1);
        one.create_query_folder("Finance").await.expect("folder");
        let made = one.save_query(&query("Weekly")).await.expect("saves");
        let board = one
            .save_dashboard_as("Sales", &untitled())
            .await
            .expect("saves");
        // Recorded before the statement fails to reach a server.
        let _ = one.console_run(Protocol::Sql, "", "SELECT 'typed'").await;

        let two = window(&dir, 1);
        let lib = two.query_library().await.expect("reads");
        assert_eq!(
            (lib.folders, lib.queries),
            (vec!["Finance".into()], vec![made.clone()])
        );
        assert_eq!(
            two.saved_query_versions(&made.id)
                .await
                .expect("reads")
                .len(),
            1
        );
        let id = board.id.clone().expect("an id");
        assert_eq!(two.dashboard(&id).await.expect("reads"), board);
        // New names go on from the stored ones, on the wall clock.
        let next = two.save_query(&query("Daily")).await.expect("saves");
        assert_ne!(next.id, made.id);
        assert!(next.updated_at >= made.updated_at);

        let text = std::fs::read_to_string(dir.join("library.json")).expect("the file");
        assert!(!text.contains("typed"), "the history reached the disk");
        let all = HistoryQuery {
            protocol: None,
            window: HistoryWindow::AllTime,
        };
        assert!(two.console_history(&all).await.expect("reads").is_empty());
        // Another connection has a shelf of its own.
        assert_eq!(names(&window(&dir, 2)).await, (vec![], vec![]));
    }

    /// Saves that run at the same moment, in two windows, all land.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_windows_keep_each_others_work() {
        let dir = scratch("windows");
        let (one, two) = (window(&dir, 1), window(&dir, 1));
        for n in 0..10 {
            let (a, b) = (query(&format!("one {n}")), query(&format!("two {n}")));
            let (name, doc) = (format!("board {n}"), untitled());
            let (a, b, c) = tokio::join!(
                one.save_query(&a),
                two.save_query(&b),
                two.save_dashboard_as(&name, &doc)
            );
            assert_ne!(a.expect("saves").id, b.expect("saves").id);
            c.expect("saves");
        }
        let (queries, dashboards) = names(&one).await;
        assert_eq!((queries.len(), dashboards.len()), (20, 10));
    }

    /// What files a shelf is fixed when the connection is made, and no other
    /// connection has it. So a rename hides nothing, in any window.
    #[tokio::test]
    async fn a_connection_keeps_its_place_when_it_is_renamed() {
        let dir = scratch("rename");
        let svc = window(&dir, 1);
        let save = |name: &str, old: Option<&str>| {
            svc.save_connection(draft(name), Credentials::default(), old.map(Into::into))
        };
        let a = save("a", None).await.expect("saves");
        // Made in the same second.
        let b = save("b", None).await.expect("saves");
        assert_ne!(a.created, b.created);
        let renamed = save("c", Some("a")).await.expect("renames");
        assert_eq!(renamed.created, a.created);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_never_written_over() {
        let dir = scratch("damaged");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("library.json");
        std::fs::write(&path, "{not json").expect("write");
        let svc = window(&dir, 1);
        let err = svc.query_library().await.expect_err("damaged").to_string();
        assert!(err.contains("saved queries and dashboards"), "{err}");
        assert!(err.contains("library.json"), "{err}");
        assert!(svc.save_query(&query("Lost")).await.is_err());
        assert!(svc.save_dashboard_as("Lost", &untitled()).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), "{not json");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_file_is_for_its_user_only_and_a_failed_write_is_told() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let svc = window(&dir, 1);
        svc.save_query(&query("Kept")).await.expect("saves");
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join("library.json")), 0o600);
        let set = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m));
        set(0o555).expect("read only");
        let err = svc.save_query(&query("Lost")).await.expect_err("no write");
        set(0o755).expect("writable");
        assert!(
            err.to_string().contains("The change was not saved"),
            "{err}"
        );
        assert_eq!(names(&svc).await.0, ["Kept"]);
    }

    /// The file as the first version that wrote one left it. It must read
    /// for good: a user's queries are in it. When this fails, give the new
    /// field a `serde` default, or keep the old name as an alias.
    #[test]
    fn the_first_file_format_still_reads() {
        let dir = scratch("format");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("library.json"), include_str!("library_v1.json")).expect("write");
        let mut library = read(&dir).expect("reads");
        let shelf = library.shelf(&Owner {
            connection: 1,
            tenant: "1".into(),
            user: "alice".into(),
        });
        let queries = shelf.queries.library().queries;
        assert_eq!(queries[0].params[0].name, "c");
        let board = shelf.dashboards.get("main", "dash-1").expect("reads");
        assert_eq!(board.panels[0].query.filters[0].value, "USD");
    }
}
