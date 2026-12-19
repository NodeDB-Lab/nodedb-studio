//! `PushData` implementation for `NodeDbConnectionService`.
//!
//! All statements bypass workbench query history so service account JSON
//! credentials never enter history or logs.

use async_trait::async_trait;

use crate::models::push::{
    FcmProviderView, PushDeliveryRow, PushDeviceRow, TestPushRequest, TestPushResult,
    TestPushTarget,
};
use crate::services::decode::Table;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::sql::literal;
use crate::services::push_data::PushData;

/// Probe whether the connected server supports FCM push administration.
///
/// Returns `true` only when `SHOW PUSH PROVIDERS` returns provider columns
/// (`project_id` or `provider`) or fails with `PermissionDenied`. Returns
/// `false` on older servers' `["setting"]` fallback or unknown-statement errors.
pub(super) async fn probe_push(client: &NativeClient) -> bool {
    match client.query("SHOW PUSH PROVIDERS").await {
        Ok(result) => {
            if result.columns.as_slice() == ["setting"] {
                false
            } else {
                result
                    .columns
                    .iter()
                    .any(|c| c == "project_id" || c == "provider")
            }
        }
        Err(e) => e.code() == nodedb_types::error::ErrorCode::AUTHORIZATION_DENIED,
    }
}

fn col_idx(table: &Table, name: &str) -> Option<usize> {
    table.columns.iter().position(|c| c == name)
}

fn cell(table: &Table, row: &[String], name: &str) -> String {
    col_idx(table, name)
        .and_then(|i| row.get(i))
        .cloned()
        .unwrap_or_default()
}

fn opt_cell(table: &Table, row: &[String], name: &str) -> Option<String> {
    let v = cell(table, row, name);
    if v.is_empty() || v == "null" || v == "NULL" {
        None
    } else {
        Some(v)
    }
}

fn decode_provider(table: &Table) -> FcmProviderView {
    let Some(row) = table.rows.iter().find(|r| {
        let p = cell(table, r, "provider");
        p.is_empty() || p.eq_ignore_ascii_case("fcm")
    }) else {
        return FcmProviderView::default();
    };
    let project_id = cell(table, row, "project_id");
    FcmProviderView {
        configured: !project_id.is_empty(),
        project_id,
        client_email: cell(table, row, "client_email"),
        private_key_id: cell(table, row, "private_key_id"),
        configured_at_ms: cell(table, row, "configured_at_ms").parse().unwrap_or(0),
        last_ok_at_ms: opt_cell(table, row, "last_ok_at_ms").and_then(|v| v.parse().ok()),
        last_error: opt_cell(table, row, "last_error"),
    }
}

#[async_trait(?Send)]
impl PushData for NodeDbConnectionService {
    async fn get_fcm_provider(&self) -> Result<FcmProviderView, StudioError> {
        let table = self.table("SHOW PUSH PROVIDERS").await?;
        Ok(decode_provider(&table))
    }

    async fn put_fcm_provider(
        &self,
        service_account_json: String,
    ) -> Result<FcmProviderView, StudioError> {
        let sql = format!(
            "CREATE OR REPLACE PUSH PROVIDER fcm WITH (service_account_json = {})",
            literal(&service_account_json)
        );
        self.table(&sql).await?;
        self.get_fcm_provider().await
    }

    async fn delete_fcm_provider(&self) -> Result<(), StudioError> {
        self.table("DROP PUSH PROVIDER fcm").await?;
        Ok(())
    }

    async fn send_test_push(&self, req: TestPushRequest) -> Result<TestPushResult, StudioError> {
        let target_clause = match req.target {
            TestPushTarget::User(u) => format!("USER {}", literal(&u)),
            TestPushTarget::Token(t) => format!("TOKEN {}", literal(&t)),
        };
        let mut sql = format!(
            "TEST PUSH TO {target_clause} TITLE {} BODY {}",
            literal(&req.title),
            literal(&req.body)
        );
        if let Some(data) = req.data_json.as_deref().filter(|s| !s.trim().is_empty()) {
            sql.push_str(&format!(" DATA {}", literal(data)));
        }
        let table = self.table(&sql).await?;
        let Some(row) = table.rows.first() else {
            return Ok(TestPushResult {
                status: "sent".into(),
                fcm_message_id: None,
                error_code: None,
            });
        };
        Ok(TestPushResult {
            status: cell(&table, row, "status"),
            fcm_message_id: opt_cell(&table, row, "fcm_message_id"),
            error_code: opt_cell(&table, row, "error_code"),
        })
    }

    async fn list_push_devices(
        &self,
        user_id: Option<String>,
        limit: u32,
    ) -> Result<Vec<PushDeviceRow>, StudioError> {
        let mut sql = String::from("SHOW PUSH DEVICES");
        if let Some(u) = user_id.as_deref().filter(|s| !s.trim().is_empty()) {
            sql.push_str(&format!(" WHERE user_id = {}", literal(u.trim())));
        }
        sql.push_str(&format!(" LIMIT {limit}"));
        let table = self.table(&sql).await?;
        Ok(table
            .rows
            .iter()
            .map(|row| PushDeviceRow {
                user_id: cell(&table, row, "user_id"),
                device_id: cell(&table, row, "device_id"),
                platform: cell(&table, row, "platform"),
                token_suffix: cell(&table, row, "token_suffix"),
                updated_at: cell(&table, row, "updated_at"),
                invalidated_at: opt_cell(&table, row, "invalidated_at"),
            })
            .collect())
    }

    async fn list_push_deliveries(
        &self,
        status: Option<String>,
        limit: u32,
    ) -> Result<Vec<PushDeliveryRow>, StudioError> {
        let mut sql = String::from("SHOW PUSH DELIVERIES");
        if let Some(s) = status.as_deref().filter(|s| !s.trim().is_empty()) {
            sql.push_str(&format!(" WHERE status = {}", literal(s.trim())));
        }
        sql.push_str(&format!(" LIMIT {limit}"));
        let table = self.table(&sql).await?;
        Ok(table
            .rows
            .iter()
            .map(|row| PushDeliveryRow {
                outbox_id: cell(&table, row, "outbox_id"),
                target_key: cell(&table, row, "target_key"),
                user_id: opt_cell(&table, row, "user_id"),
                platform: opt_cell(&table, row, "platform"),
                status: cell(&table, row, "status"),
                fcm_message_id: opt_cell(&table, row, "fcm_message_id"),
                error_code: opt_cell(&table, row, "error_code"),
                attempts: cell(&table, row, "attempts").parse().unwrap_or(0),
                updated_at: cell(&table, row, "updated_at"),
            })
            .collect())
    }

    async fn replay_push_dlq(&self, limit: Option<u32>) -> Result<u64, StudioError> {
        let sql = match limit {
            Some(n) => format!("REQUEUE PUSH DLQ LIMIT {n}"),
            None => String::from("REQUEUE PUSH DLQ"),
        };
        let table = self.table(&sql).await?;
        let count = table
            .rows
            .first()
            .map(|row| {
                cell(&table, row, "requeued")
                    .parse::<u64>()
                    .or_else(|_| cell(&table, row, "count").parse::<u64>())
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        Ok(count)
    }
}
