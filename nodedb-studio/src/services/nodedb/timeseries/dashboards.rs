//! Dashboards are Studio's own data: NodeDB 0.6.2 has nothing to store
//! them in, and Studio writes nothing of its own into the user's database.

use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::state::dashboards::Dashboards;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl NodeDbConnectionService {
    /// Run `f` on the signed-in user's dashboards, with the session's
    /// database. The one place dashboards are kept: a store on disk
    /// replaces this body, and no seam method changes.
    pub(in crate::services::nodedb) fn dash<T>(
        &self,
        f: impl FnOnce(&mut Dashboards, &str) -> Result<T, StudioError>,
    ) -> Result<T, StudioError> {
        let (key, database) = {
            let session = self.session.borrow();
            let s = session.as_ref().ok_or(StudioError::NotConnected)?;
            (
                (s.connection.clone(), s.tenant_id.clone(), s.user.clone()),
                s.database.clone(),
            )
        };
        let mut all = self.dashboards.borrow_mut();
        f(
            all.entry(key).or_insert_with(|| Dashboards::empty(now)),
            &database,
        )
    }
}
