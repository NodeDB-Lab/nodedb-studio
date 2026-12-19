//! Backend seam trait for FCM push notification administration.

use async_trait::async_trait;

use crate::models::admin::password::Secret;
use crate::models::push::{
    FcmProviderView, PushDeliveryRow, PushDeviceRow, TestPushRequest, TestPushResult,
};
use crate::services::error::StudioError;

/// Async seam for FCM provider configuration, test pushes, device listing,
/// delivery inspection, and dead-letter queue replay.
#[async_trait(?Send)]
pub trait PushData {
    async fn get_fcm_provider(&self) -> Result<FcmProviderView, StudioError>;
    async fn put_fcm_provider(
        &self,
        service_account_json: Secret,
    ) -> Result<FcmProviderView, StudioError>;
    async fn delete_fcm_provider(&self) -> Result<(), StudioError>;
    async fn send_test_push(&self, req: TestPushRequest) -> Result<TestPushResult, StudioError>;
    async fn list_push_devices(
        &self,
        user_id: Option<String>,
        limit: u32,
    ) -> Result<Vec<PushDeviceRow>, StudioError>;
    async fn list_push_deliveries(
        &self,
        status: Option<String>,
        limit: u32,
    ) -> Result<Vec<PushDeliveryRow>, StudioError>;
    async fn replay_push_dlq(&self, limit: Option<u32>) -> Result<u64, StudioError>;
}
