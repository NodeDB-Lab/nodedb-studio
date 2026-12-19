//! Minimal base64url + JWT payload decoder for live RLS claim inspection.

use std::collections::BTreeMap;

use sonic_rs::{JsonContainerTrait, JsonValueTrait, Value};

use crate::models::auth::RlsPreviewClaims;
use crate::services::error::StudioError;

/// Decodes RFC 4648 base64url (with or without `=` padding).
pub fn decode_base64url(input: &str) -> Result<Vec<u8>, StudioError> {
    let trimmed = input.trim_end_matches('=');
    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in trimmed.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => {
                return Err(StudioError::AuthService {
                    status: 0,
                    code: "invalid_jwt".to_string(),
                    message: format!("invalid base64url character: {:?}", b as char),
                });
            }
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }
    Ok(out)
}

/// Decodes the middle JSON payload segment of a compact JWT via `sonic_rs`.
///
/// This does NOT verify the signature — it is used solely to inspect the
/// exact claims just issued by `nodedb-auth` in the current HTTPS response.
pub fn decode_jwt_payload(token: &str) -> Result<Value, StudioError> {
    let mut parts = token.split('.');
    let _header = parts.next();
    let payload_b64 = parts.next().ok_or_else(|| StudioError::AuthService {
        status: 0,
        code: "invalid_jwt".to_string(),
        message: "JWT is missing payload segment".to_string(),
    })?;
    if parts.next().is_none() {
        return Err(StudioError::AuthService {
            status: 0,
            code: "invalid_jwt".to_string(),
            message: "JWT must contain three dot-separated segments".to_string(),
        });
    }
    let raw = decode_base64url(payload_b64)?;
    sonic_rs::from_slice(&raw).map_err(|e| StudioError::AuthService {
        status: 0,
        code: "invalid_jwt".to_string(),
        message: format!("invalid JSON in JWT payload: {e}"),
    })
}

fn str_vec(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    )
}

fn scopes_from_payload(payload: &Value) -> Option<Vec<String>> {
    if let Some(arr) = str_vec(payload.get("scopes")) {
        return Some(arr);
    }
    let scope_str = payload.get("scope").and_then(Value::as_str)?;
    Some(scope_str.split_whitespace().map(str::to_string).collect())
}

fn metadata_from_payload(payload: &Value) -> Option<BTreeMap<String, String>> {
    let obj = payload.get("metadata")?.as_object()?;
    let mut map = BTreeMap::new();
    for (k, v) in obj.iter() {
        let rendered = if let Some(s) = v.as_str() {
            s.to_string()
        } else {
            sonic_rs::to_string(v).unwrap_or_default()
        };
        map.insert(k.to_string(), rendered);
    }
    Some(map)
}

fn act_from_payload(payload: &Value) -> Option<String> {
    let act = payload.get("act")?;
    if let Some(s) = act.as_str() {
        return Some(s.to_string());
    }
    if let Some(sub) = act.get("sub").and_then(Value::as_str) {
        return Some(sub.to_string());
    }
    sonic_rs::to_string(act).ok()
}

/// Projects decoded `nodedb-auth` JWT payload claims onto `RlsPreviewClaims`,
/// preserving fallback fields only where the token omits them.
pub fn claims_from_jwt_payload(payload: &Value, mut claims: RlsPreviewClaims) -> RlsPreviewClaims {
    if let Some(sub) = payload.get("sub").and_then(Value::as_str) {
        claims.id = Some(sub.to_string());
    }
    if let Some(email) = payload.get("email").and_then(Value::as_str) {
        claims.email = Some(email.to_string());
        if claims.username.is_none() {
            claims.username = Some(email.to_string());
        }
    }
    if let Some(v) = payload.get("tenant_id").and_then(Value::as_u64) {
        claims.tenant_id = Some(v);
    }
    if let Some(v) = payload.get("tenant_key").and_then(Value::as_str) {
        claims.tenant_key = Some(v.to_string());
    }
    if let Some(v) = payload.get("org_id").and_then(Value::as_str) {
        claims.org_id = Some(v.to_string());
    }
    if let Some(v) = str_vec(payload.get("org_ids")) {
        claims.org_ids = v;
    }
    if let Some(v) = str_vec(payload.get("roles")) {
        claims.roles = v;
    }
    if let Some(v) = str_vec(payload.get("groups")) {
        claims.groups = v;
    }
    if let Some(v) = str_vec(payload.get("permissions")) {
        claims.permissions = v;
    }
    if let Some(v) = scopes_from_payload(payload) {
        claims.scopes = v;
    }
    if let Some(v) = payload.get("status").and_then(Value::as_str) {
        claims.status = Some(v.to_string());
    }
    if let Some(v) = payload.get("auth_method").and_then(Value::as_str) {
        claims.auth_method = Some(v.to_string());
    }
    if let Some(v) = payload.get("iat").and_then(Value::as_i64) {
        claims.auth_time = Some(v);
    }
    if let Some(v) = payload.get("sid").and_then(Value::as_str) {
        claims.session_id = Some(v.to_string());
    }
    if let Some(v) = payload.get("database_id").and_then(Value::as_u64) {
        claims.database_id = Some(v);
    }
    if let Some(v) = payload.get("risk_score").and_then(Value::as_f64) {
        claims.risk_score = Some(v);
    }
    if let Some(v) = payload.get("impersonated_by").and_then(Value::as_str) {
        claims.impersonated_by = Some(v.to_string());
    }
    if let Some(v) = act_from_payload(payload) {
        claims.act = Some(v);
    }
    if let Some(v) = metadata_from_payload(payload) {
        claims.metadata = v;
    }
    claims
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_claims() -> RlsPreviewClaims {
        RlsPreviewClaims {
            id: None,
            username: None,
            email: None,
            tenant_id: None,
            tenant_key: None,
            org_id: None,
            org_ids: Vec::new(),
            roles: Vec::new(),
            groups: Vec::new(),
            permissions: Vec::new(),
            scopes: Vec::new(),
            status: None,
            auth_method: None,
            auth_time: None,
            session_id: None,
            database_id: None,
            risk_score: None,
            impersonated_by: None,
            act: None,
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn base64url_decodes_unpadded_and_padded() {
        assert_eq!(
            decode_base64url("eyJhIjoxfQ").ok(),
            Some(br#"{"a":1}"#.to_vec())
        );
        assert_eq!(
            decode_base64url("eyJhIjoxfQ==").ok(),
            Some(br#"{"a":1}"#.to_vec())
        );
        assert!(decode_base64url("bad!char").is_err());
    }

    #[test]
    fn decode_jwt_payload_rejects_malformed_tokens() {
        assert!(decode_jwt_payload("only-one-part").is_err());
        assert!(decode_jwt_payload("a.b").is_err());
        assert!(decode_jwt_payload("a.bm90LWpzb24.c").is_err());
    }

    #[test]
    fn claims_from_jwt_payload_maps_nodedb_auth_claims() {
        // {"sub":"usr_1","email":"a@b.c","org_id":"org_1","org_ids":["org_1"],"roles":["admin"],"groups":["eng"],"permissions":["r:w"],"scope":"openid profile","status":"active","sid":"sid_1","iat":1700000000,"impersonated_by":"operator","act":{"sub":"operator"},"metadata":{"tier":"gold","seats":5}}
        let payload_json = r#"{"sub":"usr_1","email":"a@b.c","org_id":"org_1","org_ids":["org_1"],"roles":["admin"],"groups":["eng"],"permissions":["r:w"],"scope":"openid profile","status":"active","sid":"sid_1","iat":1700000000,"impersonated_by":"operator","act":{"sub":"operator"},"metadata":{"tier":"gold","seats":5}}"#;
        let payload: Value = sonic_rs::from_str(payload_json).expect("valid test json");
        let got = claims_from_jwt_payload(&payload, empty_claims());
        assert_eq!(got.id.as_deref(), Some("usr_1"));
        assert_eq!(got.email.as_deref(), Some("a@b.c"));
        assert_eq!(got.username.as_deref(), Some("a@b.c"));
        assert_eq!(got.org_id.as_deref(), Some("org_1"));
        assert_eq!(got.org_ids, vec!["org_1"]);
        assert_eq!(got.roles, vec!["admin"]);
        assert_eq!(got.groups, vec!["eng"]);
        assert_eq!(got.permissions, vec!["r:w"]);
        assert_eq!(got.scopes, vec!["openid", "profile"]);
        assert_eq!(got.status.as_deref(), Some("active"));
        assert_eq!(got.session_id.as_deref(), Some("sid_1"));
        assert_eq!(got.auth_time, Some(1_700_000_000));
        assert_eq!(got.impersonated_by.as_deref(), Some("operator"));
        assert_eq!(got.act.as_deref(), Some("operator"));
        assert_eq!(got.metadata.get("tier").map(String::as_str), Some("gold"));
        assert_eq!(got.metadata.get("seats").map(String::as_str), Some("5"));
    }
}
