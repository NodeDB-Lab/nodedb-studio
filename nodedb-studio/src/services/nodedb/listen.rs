//! LISTEN/NOTIFY against a real server: no source on the native protocol.
//!
//! NodeDB 0.6.2 runs LISTEN, NOTIFY and UNLISTEN on pgwire only. Over the
//! native protocol each answers error 1200 (unsupported statement), and
//! `nodedb-client` has no notification API. Studio stays native-only, so
//! every method here is `Unsupported` and `StreamsCaps::listen` hides the
//! Notifications tab.

use async_trait::async_trait;

use crate::models::listen::{ListenSession, NotifyChannel, NotifyMessage};
use crate::services::error::StudioError;
use crate::services::listen_data::ListenData;
use crate::services::nodedb::NodeDbConnectionService;

fn native_has_no_listen() -> StudioError {
    StudioError::Unsupported {
        what: "LISTEN and NOTIFY: NodeDB 0.6.2 serves them on pgwire only, and Studio talks to the server over the native protocol.".to_string(),
    }
}

#[async_trait(?Send)]
impl ListenData for NodeDbConnectionService {
    async fn notify_channels(&self) -> Result<Vec<NotifyChannel>, StudioError> {
        Err(native_has_no_listen())
    }

    async fn start_listening(&self, _channel: &str) -> Result<ListenSession, StudioError> {
        Err(native_has_no_listen())
    }

    async fn stop_listening(&self, _session: &ListenSession) -> Result<(), StudioError> {
        Err(native_has_no_listen())
    }

    async fn poll_notifications(
        &self,
        _session: &ListenSession,
    ) -> Result<Vec<NotifyMessage>, StudioError> {
        Err(native_has_no_listen())
    }

    async fn send_notification(
        &self,
        _channel: &str,
        _payload: &str,
    ) -> Result<usize, StudioError> {
        Err(native_has_no_listen())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_method_is_unsupported_even_without_a_session() {
        let svc = NodeDbConnectionService::default();
        let session = ListenSession {
            id: 1,
            channel: "c".into(),
        };
        let unsupported = |r: Result<(), StudioError>| {
            assert!(matches!(r, Err(StudioError::Unsupported { .. })), "{r:?}");
        };
        unsupported(svc.notify_channels().await.map(drop));
        unsupported(svc.start_listening("c").await.map(drop));
        unsupported(svc.stop_listening(&session).await);
        unsupported(svc.poll_notifications(&session).await.map(drop));
        unsupported(svc.send_notification("c", "{}").await.map(drop));
    }

    /// The reason for the flag: the native protocol refuses LISTEN.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.6.2 server: see `live`"]
    async fn live_listen_the_native_protocol_refuses_listen() {
        let svc = crate::services::nodedb::service::live().await;
        let client = svc.client(None).expect("a session");
        for sql in ["LISTEN studio_probe_s_ch", "NOTIFY studio_probe_s_ch, 'x'"] {
            assert!(client.query(sql).await.is_err(), "{sql} ran natively");
        }
    }
}
