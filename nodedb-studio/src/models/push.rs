//! Models for FCM push notification administration.

use serde::{Deserialize, Serialize};

/// Status and non-secret metadata for the configured FCM provider.
///
/// Service Account JSON and private key material are never stored in this view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FcmProviderView {
    pub configured: bool,
    pub project_id: String,
    pub client_email: String,
    pub private_key_id: String,
    pub configured_at_ms: i64,
    pub last_ok_at_ms: Option<i64>,
    pub last_error: Option<String>,
}

/// A registered push device row returned by `SHOW PUSH DEVICES`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDeviceRow {
    pub user_id: String,
    pub device_id: String,
    pub platform: String,
    pub token_suffix: String,
    pub updated_at: String,
    pub invalidated_at: Option<String>,
}

/// A push delivery outbox row returned by `SHOW PUSH DELIVERIES`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDeliveryRow {
    pub outbox_id: String,
    pub target_key: String,
    pub user_id: Option<String>,
    pub platform: Option<String>,
    pub status: String,
    pub fcm_message_id: Option<String>,
    pub error_code: Option<String>,
    pub attempts: u32,
    pub updated_at: String,
}

/// Target for an admin test push notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestPushTarget {
    User(String),
    Token(String),
}

/// Request payload for `PushData::send_test_push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestPushRequest {
    pub target: TestPushTarget,
    pub title: String,
    pub body: String,
    pub data_json: Option<String>,
}

/// Outcome returned by `TEST PUSH ...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestPushResult {
    pub status: String,
    pub fcm_message_id: Option<String>,
    pub error_code: Option<String>,
}
