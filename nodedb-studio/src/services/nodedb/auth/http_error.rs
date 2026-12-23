//! What an error of an auth server call tells the user.

use crate::services::error::StudioError;
use crate::services::nodedb::auth::dto::ErrorBody;

pub(super) fn transport_err(e: reqwest::Error) -> StudioError {
    StudioError::AuthService {
        status: e.status().map(|s| s.as_u16()).unwrap_or(0),
        code: "transport_error".to_string(),
        message: e.to_string(),
    }
}

/// `transport_err` for a call that changes something. Only a connection that
/// never opened proves that nothing ran.
pub(super) fn write_err(e: reqwest::Error) -> StudioError {
    if e.is_connect() || e.is_builder() {
        return transport_err(e);
    }
    StudioError::AuthService {
        status: 0,
        code: "answer_lost".to_string(),
        message: format!(
            "the answer was lost ({e}). The change can have run: refresh and check before you send it again"
        ),
    }
}

/// An error reading the answer to a change the server accepted. The change
/// ran: only its answer is missing.
pub(super) fn after_write(e: StudioError) -> StudioError {
    match e {
        StudioError::AuthService {
            status: status @ 200..=299,
            code,
            message,
        } => StudioError::AuthService {
            status,
            code,
            message: format!(
                "{message}. The server accepted the change: refresh and check before you send it again"
            ),
        },
        other => other,
    }
}

pub(super) fn map_http_error(status: u16, bytes: &[u8]) -> StudioError {
    let parsed = sonic_rs::from_slice::<ErrorBody>(bytes).ok();
    let code = parsed
        .as_ref()
        .and_then(|p| p.code.clone().or_else(|| p.error.clone()))
        .unwrap_or_else(|| format!("http_{status}"));
    let message = parsed
        .and_then(|p| p.detail.or(p.message))
        .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned());
    StudioError::AuthService {
        status,
        code,
        message,
    }
}
