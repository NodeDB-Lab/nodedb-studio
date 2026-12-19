//! Typed DTOs for the optional `nodedb-auth` service.

pub mod ops;
pub mod orgs;
pub mod rls;
pub mod users;

pub use ops::{
    AuthAuditEntry, AuthAuditQuery, AuthDlqEntry, AuthDlqReplayResult, AuthKeyRewrapResult,
    AuthMetricsSummary, DlqChannel,
};
pub use orgs::{
    AuthDomainRow, AuthMemberRow, AuthMintedScimToken, AuthOrgRow, AuthRoleRow, AuthScimToken,
    AuthSsoConnection, CreateOidcConnectionRequest, CreateRoleRequest, CreateSamlConnectionRequest,
    CreateScimTokenRequest,
};
pub use rls::{RlsPreviewClaims, RlsPreviewRequest, RlsPreviewResult, RlsPreviewRow};
pub use users::{AuthUserRow, BanUserRequest, ImpersonateRequest, ImpersonationGrant};
