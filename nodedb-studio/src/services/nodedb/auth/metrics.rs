//! Lightweight Prometheus text exposition parser for `nodedb-auth` `/metrics`.

use crate::models::auth::AuthMetricsSummary;
use crate::models::format::now_epoch;

/// Parse key operational counters/gauges from Prometheus text format.
pub(super) fn parse_summary(source_url: String, body: &str) -> AuthMetricsSummary {
    let mut http_requests_total: Option<f64> = None;
    let mut http_errors_total: Option<f64> = None;
    let mut auth_failures_total: Option<f64> = None;
    let mut active_sessions: Option<f64> = None;
    let mut dlq_depth: Option<f64> = None;
    let mut key_rewrap_total: Option<f64> = None;
    let mut raw_line_count = 0usize;

    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        raw_line_count += 1;
        let Some((metric_and_labels, value_str)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(value) = value_str.trim().parse::<f64>() else {
            continue;
        };
        let name = metric_and_labels
            .split('{')
            .next()
            .unwrap_or(metric_and_labels);
        match name {
            n if n.contains("http_requests_total") => {
                *http_requests_total.get_or_insert(0.0) += value;
                if metric_and_labels.contains("status=\"5")
                    || metric_and_labels.contains("status=\"4")
                {
                    *http_errors_total.get_or_insert(0.0) += value;
                }
            }
            n if n.contains("auth_failure") || n.contains("login_failure") => {
                *auth_failures_total.get_or_insert(0.0) += value;
            }
            n if n.contains("active_sessions") || n.contains("sessions_active") => {
                *active_sessions.get_or_insert(0.0) += value;
            }
            n if n.contains("dlq") => {
                *dlq_depth.get_or_insert(0.0) += value;
            }
            n if n.contains("rewrap") => {
                *key_rewrap_total.get_or_insert(0.0) += value;
            }
            _ => {}
        }
    }

    AuthMetricsSummary {
        source_url,
        scraped_at: now_epoch().to_string(),
        http_requests_total,
        http_errors_total,
        auth_failures_total,
        active_sessions,
        dlq_depth,
        key_rewrap_total,
        raw_line_count,
    }
}
