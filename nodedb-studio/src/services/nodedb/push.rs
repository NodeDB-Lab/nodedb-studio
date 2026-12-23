//! `PushData` implementation for `NodeDbConnectionService`.
//!
//! All statements bypass workbench query history so service account JSON
//! credentials never enter history or logs.

use async_trait::async_trait;
use nodedb_types::Value;

use crate::models::admin::password::Secret;
use crate::models::push::{
    FcmProviderView, PushDeliveryRow, PushDeviceRow, TestPushRequest, TestPushResult,
    TestPushTarget,
};
use crate::services::decode::Table;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::service::to_table;
use crate::services::push_data::PushData;

/// Probe whether the connected server supports FCM push administration.
///
/// Returns `true` only when `SHOW PUSH PROVIDERS` returns provider columns
/// (`project_id` or `provider`). Returns `false` on older servers' `["setting"]`
/// fallback, unknown-statement errors, or `AUTHORIZATION_DENIED` (matching
/// `SHOW CLUSTER` superuser gating).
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
        Err(_) => false,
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

impl NodeDbConnectionService {
    async fn table_params(&self, sql: &str, params: &[Value]) -> Result<Table, StudioError> {
        let client = self.client(None)?;
        Ok(to_table(&client.execute_sql(sql, params).await?))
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
        service_account_json: Secret,
    ) -> Result<FcmProviderView, StudioError> {
        let params = [Value::String(service_account_json.expose().to_string())];
        let table = self
            .table_params(
                "CREATE OR REPLACE PUSH PROVIDER fcm WITH (service_account_json = $1)",
                &params,
            )
            .await?;
        if table.rows.is_empty() || col_idx(&table, "project_id").is_none() {
            self.get_fcm_provider().await
        } else {
            Ok(decode_provider(&table))
        }
    }

    async fn delete_fcm_provider(&self) -> Result<(), StudioError> {
        self.table("DROP PUSH PROVIDER fcm").await?;
        Ok(())
    }

    async fn send_test_push(&self, req: TestPushRequest) -> Result<TestPushResult, StudioError> {
        let mut params = Vec::with_capacity(4);
        let target_clause = match req.target {
            TestPushTarget::User(u) => {
                params.push(Value::String(u));
                "USER $1"
            }
            TestPushTarget::Token(t) => {
                params.push(Value::String(t));
                "TOKEN $1"
            }
        };
        params.push(Value::String(req.title));
        params.push(Value::String(req.body));
        let mut sql = format!("TEST PUSH TO {target_clause} TITLE $2 BODY $3");
        if let Some(data) = req.data_json.filter(|s| !s.trim().is_empty()) {
            params.push(Value::String(data));
            sql.push_str(" DATA $4");
        }
        let table = self.table_params(&sql, &params).await?;
        let Some(row) = table.rows.first() else {
            return Err(StudioError::MalformedRows {
                reason: "TEST PUSH returned an empty response".into(),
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
        let table = if let Some(u) = user_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let sql = format!("SHOW PUSH DEVICES WHERE user_id = $1 LIMIT {limit}");
            let params = [Value::String(u.to_string())];
            self.table_params(&sql, &params).await?
        } else {
            let sql = format!("SHOW PUSH DEVICES LIMIT {limit}");
            self.table(&sql).await?
        };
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
        let table = if let Some(s) = status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let sql = format!("SHOW PUSH DELIVERIES WHERE status = $1 LIMIT {limit}");
            let params = [Value::String(s.to_string())];
            self.table_params(&sql, &params).await?
        } else {
            let sql = format!("SHOW PUSH DELIVERIES LIMIT {limit}");
            self.table(&sql).await?
        };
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
        let Some(row) = table.rows.first() else {
            return Err(StudioError::MalformedRows {
                reason: "REQUEUE PUSH DLQ returned no rows".into(),
            });
        };
        cell(&table, row, "requeued")
            .parse::<u64>()
            .or_else(|_| cell(&table, row, "count").parse::<u64>())
            .map_err(|_| StudioError::MalformedRows {
                reason: "REQUEUE PUSH DLQ returned an unparseable requeued/count value".into(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::nodedb::service::live;

    fn to(target: TestPushTarget) -> TestPushRequest {
        TestPushRequest {
            target,
            title: "it's a title".into(),
            body: "body".into(),
            data_json: None,
        }
    }

    /// A server with no provider: each read is empty, and nothing reaches FCM.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_push_without_a_provider() {
        let svc = live().await;
        assert!(probe_push(&svc.client(None).expect("a client")).await);
        let provider = svc.get_fcm_provider().await.expect("no provider");
        assert!(!provider.configured, "{provider:?}");

        // The values travel as parameters, a quote included.
        let nobody = "o'brien' OR '1'='1";
        let devices = svc.list_push_devices(Some(nobody.into()), 5).await;
        assert!(devices.expect("devices").is_empty());
        let deliveries = svc.list_push_deliveries(Some("failed".into()), 5).await;
        assert!(deliveries.expect("deliveries").is_empty());
        assert_eq!(svc.replay_push_dlq(Some(10)).await.expect("requeues"), 0);

        let sent = svc.send_test_push(to(TestPushTarget::User(nobody.into())));
        let sent = sent.await.expect("an outcome");
        assert_eq!(sent.status, "no_devices");
        assert_eq!(sent.error_code.as_deref(), Some("NO_ACTIVE_DEVICE"));
        let sent = svc.send_test_push(to(TestPushTarget::Token("tok".into())));
        let e = sent.await.expect_err("no provider").to_string();
        assert!(e.contains("not configured"), "{e}");
    }

    /// The server checks the shape of the account before it calls Google.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_push_a_refused_service_account_is_not_repeated() {
        let svc = live().await;
        let json = r#"{"private_key":"DO-NOT-REPEAT"}"#;
        let e = svc
            .put_fcm_provider(Secret::new(json.to_string()))
            .await
            .expect_err("no project_id");
        let shown = format!("{e} {e:?}");
        assert!(shown.contains("project_id"), "{shown}");
        assert!(!shown.contains("DO-NOT-REPEAT"), "{shown}");
        assert!(!svc.get_fcm_provider().await.expect("reads").configured);
    }
}
