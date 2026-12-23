//! The one impersonation session Studio holds open.

use crate::models::auth::{ImpersonateRequest, ImpersonationGrant};
use crate::models::format::now_epoch;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::auth::AuthApiClient;

/// A grant and the client of the server that issued it. The token goes to no
/// other server, whatever connection is open when the session ends.
#[derive(Clone)]
pub(in crate::services::nodedb) struct ActiveGrant {
    pub grant: ImpersonationGrant,
    pub api: AuthApiClient,
    /// When the token ends by itself, in seconds since the epoch.
    pub ends_at: i64,
}

impl ActiveGrant {
    pub(super) fn new(grant: ImpersonationGrant, api: AuthApiClient) -> Self {
        let life = i64::try_from(grant.expires_in_secs).unwrap_or(i64::MAX);
        Self {
            ends_at: now_epoch().saturating_add(life),
            grant,
            api,
        }
    }
}

/// End the session `token` opened. A 401 is an ended session too: the server
/// takes the token no more, as after its time limit.
async fn end(active: &ActiveGrant) -> Result<(), StudioError> {
    match active
        .api
        .stop_impersonating(&active.grant.access_token)
        .await
    {
        Err(StudioError::AuthService { status: 401, .. }) => Ok(()),
        other => other,
    }
}

impl NodeDbConnectionService {
    fn session_number(&self) -> Option<u64> {
        self.session.borrow().as_ref().map(|s| s.id)
    }

    /// The open session. One past its time limit has ended by itself, also
    /// when its server cannot be reached to say so.
    pub(super) fn listed_grant(&self) -> Option<ActiveGrant> {
        let mut listed = self.impersonation.borrow_mut();
        if listed.as_ref().is_some_and(|l| l.ends_at <= now_epoch()) {
            *listed = None;
        }
        listed.clone()
    }

    pub(super) async fn start_impersonation(
        &self,
        api: AuthApiClient,
        req: &ImpersonateRequest,
    ) -> Result<ImpersonationGrant, StudioError> {
        if let Some(active) = self.listed_grant() {
            return Err(StudioError::Refused {
                reason: format!(
                    "Already impersonating {}. Stop that session first.",
                    active.grant.target_label
                ),
            });
        }
        let asked_in = self.session_number();
        let grant = api.impersonate_user(req, req.user_id.clone()).await?;
        let active = ActiveGrant::new(grant.clone(), api);
        let same = self.session_number() == asked_in;
        if same && self.listed_grant().is_none() {
            *self.impersonation.borrow_mut() = Some(active);
            return Ok(grant);
        }
        // Nobody on the new connection asked for this session.
        let why = if same {
            "Another impersonation session opened first"
        } else {
            "The connection changed while the server answered"
        };
        let ended = self.end_or_keep(active).await;
        Err(StudioError::Refused {
            reason: match ended {
                Ok(()) => format!("{why}, so Studio ended the new impersonation session."),
                Err(e) => format!(
                    "{why}, and Studio could not end the new impersonation session: {e}. It ends by itself within {} seconds.",
                    grant.expires_in_secs
                ),
            },
        })
    }

    /// End `active`. One that does not end is listed, so the user can stop
    /// it, unless another session is listed already.
    pub(super) async fn end_or_keep(&self, active: ActiveGrant) -> Result<(), StudioError> {
        let ended = end(&active).await;
        if ended.is_err() && self.listed_grant().is_none() {
            *self.impersonation.borrow_mut() = Some(active);
        }
        ended
    }

    /// End the listed session, if any. It leaves the list only once the
    /// server says it ended.
    pub(super) async fn end_impersonation(&self) -> Result<(), StudioError> {
        let Some(active) = self.listed_grant() else {
            return Ok(());
        };
        end(&active).await?;
        let mut listed = self.impersonation.borrow_mut();
        if listed
            .as_ref()
            .is_some_and(|l| l.grant.session_id == active.grant.session_id)
        {
            *listed = None;
        }
        Ok(())
    }
}
