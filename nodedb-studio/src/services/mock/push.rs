//! `PushData` implementation for `MockConnectionService`.

use async_trait::async_trait;

use crate::models::admin::password::Secret;
use crate::models::push::{
    FcmProviderView, PushDeliveryRow, PushDeviceRow, TestPushRequest, TestPushResult,
};
use crate::services::error::StudioError;
use crate::services::mock::MockConnectionService;
use crate::services::push_data::PushData;

#[async_trait(?Send)]
impl PushData for MockConnectionService {
    async fn get_fcm_provider(&self) -> Result<FcmProviderView, StudioError> {
        Ok(FcmProviderView {
            configured: true,
            project_id: "nodedb-demo-push".into(),
            client_email: "fcm@nodedb-demo-push.iam.gserviceaccount.com".into(),
            private_key_id: "mock-key-01".into(),
            configured_at_ms: 1_760_000_000_000,
            last_ok_at_ms: Some(1_760_000_120_000),
            last_error: None,
        })
    }

    async fn put_fcm_provider(
        &self,
        _service_account_json: Secret,
    ) -> Result<FcmProviderView, StudioError> {
        self.get_fcm_provider().await
    }

    async fn delete_fcm_provider(&self) -> Result<(), StudioError> {
        Ok(())
    }

    async fn send_test_push(&self, _req: TestPushRequest) -> Result<TestPushResult, StudioError> {
        Ok(TestPushResult {
            status: "sent".into(),
            fcm_message_id: Some("projects/nodedb-demo-push/messages/mock-12345".into()),
            error_code: None,
        })
    }

    async fn list_push_devices(
        &self,
        user_id: Option<String>,
        limit: u32,
    ) -> Result<Vec<PushDeviceRow>, StudioError> {
        let mut rows = vec![
            PushDeviceRow {
                user_id: "alice".into(),
                device_id: "ios-01".into(),
                platform: "ios".into(),
                token_suffix: "a9f2".into(),
                updated_at: "1766106000000".into(),
                invalidated_at: None,
            },
            PushDeviceRow {
                user_id: "bob".into(),
                device_id: "android-02".into(),
                platform: "android".into(),
                token_suffix: "7c1d".into(),
                updated_at: "1766096100000".into(),
                invalidated_at: Some("1766102700000".into()),
            },
        ];
        if let Some(filter) = user_id.as_deref().filter(|s| !s.trim().is_empty()) {
            rows.retain(|r| r.user_id == filter.trim());
        }
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn list_push_deliveries(
        &self,
        status: Option<String>,
        limit: u32,
    ) -> Result<Vec<PushDeliveryRow>, StudioError> {
        let mut rows = vec![
            PushDeliveryRow {
                outbox_id: "ob-101".into(),
                target_key: "user:alice".into(),
                user_id: Some("alice".into()),
                platform: Some("ios".into()),
                status: "sent".into(),
                fcm_message_id: Some("projects/nodedb-demo-push/messages/101".into()),
                error_code: None,
                attempts: 1,
                updated_at: "1766106120000".into(),
            },
            PushDeliveryRow {
                outbox_id: "ob-102".into(),
                target_key: "user:bob".into(),
                user_id: Some("bob".into()),
                platform: Some("android".into()),
                status: "failed".into(),
                fcm_message_id: None,
                error_code: Some("UNREGISTERED".into()),
                attempts: 5,
                updated_at: "1766103000000".into(),
            },
        ];
        if let Some(filter) = status.as_deref().filter(|s| !s.trim().is_empty()) {
            rows.retain(|r| r.status.eq_ignore_ascii_case(filter.trim()));
        }
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn replay_push_dlq(&self, _limit: Option<u32>) -> Result<u64, StudioError> {
        Ok(1)
    }
}
