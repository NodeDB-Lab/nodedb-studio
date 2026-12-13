//! Secrets in statement text. A statement bears a secret when, after an
//! optional leading `EXPLAIN` or `EXPLAIN ANALYZE`, it opens with `CREATE
//! USER`, `ALTER USER` or `CREATE CREDENTIAL`. These are the statements
//! NodeDB 0.7.0 redacts in its own audit text
//! (`nodedb-sql/src/ddl_ast/parse/audit_text.rs`). No other statement is
//! redacted or refused, whatever words it holds. A text with several
//! statements is read one statement at a time.

use nodedb_types::error::{ErrorCode, NodeDbError};

use crate::services::error::StudioError;
use crate::services::nodedb::workbench::sql::{comment_len, statements};

/// What a redacted statement keeps in place of its secret part.
const REDACTED: &str = " <redacted>";

/// The first `n` words and quoted names of `stmt`, upper-cased, each with
/// the byte offset where it ends. Whitespace and comments between them are
/// skipped, and the list stops at anything else. Every delimiter is ASCII,
/// so the byte scan never splits a character.
fn leading(stmt: &str, n: usize) -> Vec<(usize, String)> {
    let bytes = stmt.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || !b.is_ascii();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() && out.len() < n {
        let rest = &bytes[at..];
        let len = match rest[0] {
            c if c.is_ascii_whitespace() => 1,
            b'"' => rest[1..]
                .iter()
                .position(|&b| b == b'"')
                .map_or(rest.len(), |i| i + 2),
            c if word(c) => rest.iter().position(|&b| !word(b)).unwrap_or(rest.len()),
            _ => match comment_len(rest) {
                0 => break,
                n => {
                    at += n;
                    continue;
                }
            },
        };
        if !rest[0].is_ascii_whitespace() {
            out.push((at + len, stmt[at..at + len].to_ascii_uppercase()));
        }
        at += len;
    }
    out
}

/// For a statement that bears a secret: the byte offset where its secret
/// part starts, after its keywords and object name, and whether `EXPLAIN`
/// leads it. `None` for any other statement.
fn secret_part(stmt: &str) -> Option<(usize, bool)> {
    let words = leading(stmt, 5);
    let upper = |i: usize| words.get(i).map(|(_, w)| w.as_str());
    let explain = upper(0) == Some("EXPLAIN");
    let at = match (explain, upper(1)) {
        (false, _) => 0,
        (true, Some("ANALYZE")) => 2,
        (true, _) => 1,
    };
    let head = [upper(at)?, upper(at + 1)?];
    if !matches!(
        head,
        ["CREATE", "USER"] | ["ALTER", "USER"] | ["CREATE", "CREDENTIAL"]
    ) {
        return None;
    }
    let end = words.get(at + 2).or(words.get(at + 1))?.0;
    Some((end, explain))
}

/// Each statement of `sql` that bears a secret, with its secret part.
fn secret_statements(sql: &str) -> impl Iterator<Item = (&str, usize, bool)> {
    statements(sql)
        .into_iter()
        .filter_map(|s| secret_part(s).map(|(end, explain)| (s, end, explain)))
}

/// Whether any statement of `sql` bears a secret.
pub(in crate::services::nodedb) fn bears_secret(sql: &str) -> bool {
    secret_statements(sql).next().is_some()
}

/// `sql` as history keeps it: a statement that bears a secret keeps its
/// keywords and object name, and the rest becomes `<redacted>`. The server
/// keeps a statement it cannot parse the same way.
pub(in crate::services::nodedb) fn redacted(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    for (stmt, end, _) in secret_statements(sql) {
        // `statements` returns slices of `sql`.
        let from = stmt.as_ptr() as usize - sql.as_ptr() as usize;
        out.push_str(&sql[at..from + end]);
        if end < stmt.len() {
            out.push_str(REDACTED);
        }
        at = from + stmt.len();
    }
    out.push_str(&sql[at..]);
    out
}

/// The refusal of EXPLAIN of a statement that bears a secret: 0.7.0
/// answers EXPLAIN of DDL with the statement text.
pub(in crate::services::nodedb) fn no_plan() -> StudioError {
    StudioError::Refused {
        reason: "Studio does not run EXPLAIN of CREATE USER, ALTER USER or CREATE CREDENTIAL: \
                 the server's answer repeats the statement, secret included."
            .to_string(),
    }
}

/// Refuses `sql` when it holds `EXPLAIN` of a statement that bears a
/// secret, or such a statement as history keeps it: the server would get
/// `<redacted>` in place of the secret.
pub(in crate::services::nodedb) fn check_secrets(sql: &str) -> Result<(), StudioError> {
    for (stmt, _, explain) in secret_statements(sql) {
        if explain {
            return Err(no_plan());
        }
        if stmt.contains(REDACTED.trim_start()) {
            return Err(StudioError::Refused {
                reason: "This is the history copy of the statement, with its secret \
                         removed. Type the statement again with its secret, then run it."
                    .to_string(),
            });
        }
    }
    Ok(())
}

/// The server's `error` for `sql`. For a statement that bears a secret, a
/// parse error is replaced by a `Rejected` that names only the redacted
/// statement. 0.7.0 repeats a token of a statement it cannot parse
/// (`found 'hunter2'`), and every parse error arrives as `BAD_REQUEST`
/// (SQLSTATE 42601). Its other errors for these statements quote no secret:
/// `already exists`, a denied permission, an unknown role.
pub(in crate::services::nodedb) fn withheld(sql: &str, error: NodeDbError) -> StudioError {
    if error.code() != ErrorCode::BAD_REQUEST || !bears_secret(sql) {
        return StudioError::from(error);
    }
    StudioError::Rejected {
        reason: format!(
            "NodeDB could not parse `{}`. Studio withholds its message, because a parse \
             error repeats part of the statement, and that part can hold a secret.",
            redacted(sql)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_user_or_credential_statement_is_redacted_or_refused() {
        // (typed, what history keeps, refused before sending)
        let cases = [
            // A history entry run again.
            (
                "ALTER USER bob <redacted>",
                "ALTER USER bob <redacted>",
                true,
            ),
            (
                "EXPLAIN ALTER USER bob SET PASSWORD hunter2",
                "EXPLAIN ALTER USER bob <redacted>",
                true,
            ),
            (
                "explain analyze create user bob with password 'hunter2'",
                "explain analyze create user bob <redacted>",
                true,
            ),
            (
                "CREATE CREDENTIAL s3 (TYPE 's3', ACCESS_KEY_ID 'ak1', SECRET_ACCESS_KEY 'sk1')",
                "CREATE CREDENTIAL s3 <redacted>",
                false,
            ),
            (
                "CREATE USER bob WITH 'hunter2'",
                "CREATE USER bob <redacted>",
                false,
            ),
            (
                "CREATE USER bob 'hunter2'",
                "CREATE USER bob <redacted>",
                false,
            ),
            (
                "CREATE USER bob WITH PASSWORD 'hunter2' ROLE readonly;",
                "CREATE USER bob <redacted>;",
                false,
            ),
            (
                "CREATE USER password PASSWORD 'x'",
                "CREATE USER password <redacted>",
                false,
            ),
            (
                "ALTER USER bob SET PASSWORD hunter2",
                "ALTER USER bob <redacted>",
                false,
            ),
            (
                "/* c */ alter user \"Bob\" set password E'a\\'b'",
                "/* c */ alter user \"Bob\" <redacted>",
                false,
            ),
            (
                "SELECT 1; ALTER USER bob SET PASSWORD 'x';\nSELECT 'password'",
                "SELECT 1; ALTER USER bob <redacted>;\nSELECT 'password'",
                false,
            ),
            (
                "SELECT id FROM users WHERE password = ''",
                "SELECT id FROM users WHERE password = ''",
                false,
            ),
            (
                "EXPLAIN SELECT password FROM users",
                "EXPLAIN SELECT password FROM users",
                false,
            ),
            ("DROP USER bob", "DROP USER bob", false),
            (
                "CREATE COLLECTION credential",
                "CREATE COLLECTION credential",
                false,
            ),
        ];
        for (typed, kept, refused) in cases {
            assert_eq!(redacted(typed), kept, "{typed}");
            assert_eq!(bears_secret(typed), kept.contains("<redacted>"), "{typed}");
            assert_eq!(check_secrets(typed).is_err(), refused, "{typed}");
        }
        // No secret part: kept whole, but still never saved.
        assert_eq!(redacted("CREATE USER bob"), "CREATE USER bob");
        assert!(bears_secret("CREATE USER bob"));
    }

    /// Errors built the way the server's arrive.
    #[test]
    fn a_parse_error_of_a_secret_statement_is_withheld() {
        let error = |code: ErrorCode, m: &str| NodeDbError::from_wire(code, m);
        let echoes = [
            (
                "ALTER USER bob SET PASSWORD hunter6secret",
                "parse error: ALTER USER: SET PASSWORD needs a quoted string \u{2014} found 'HUNTER6SECRET'",
            ),
            (
                "CREATE USER bob WITH 'hunter6secret'",
                "parse error: CREATE USER: expected PASSWORD \u{2014} found string 'hunter6secret'",
            ),
        ];
        for (sql, echo) in echoes {
            let shown = withheld(sql, error(ErrorCode::BAD_REQUEST, echo)).to_string();
            assert!(!shown.to_lowercase().contains("hunter6"), "{shown}");
            assert!(shown.contains("<redacted>"), "{shown}");
        }
        // Every other error keeps its text, and a statement that bears no
        // secret keeps any error.
        let kept = [
            (
                "CREATE USER bob WITH PASSWORD 'pw-1'",
                ErrorCode::ALREADY_EXISTS,
                "user 'bob' already exists",
            ),
            (
                "ALTER USER bob SET PASSWORD 'p'",
                ErrorCode::AUTHORIZATION_DENIED,
                "permission denied",
            ),
            (
                "CREATE USER bob PASSWORD 'p' ROLE nope",
                ErrorCode::UNDEFINED_OBJECT,
                "role 'nope' does not exist",
            ),
            (
                "SELECT 'hunter6secret' FROM",
                ErrorCode::BAD_REQUEST,
                "parse error: found 'hunter6secret'",
            ),
        ];
        for (sql, code, message) in kept {
            let shown = withheld(sql, error(code, message)).to_string();
            assert_eq!(
                shown,
                StudioError::from(error(code, message)).to_string(),
                "{sql}"
            );
        }
    }
}
