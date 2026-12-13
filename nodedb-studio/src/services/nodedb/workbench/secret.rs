//! Secrets in statement text. A statement bears a secret when, after an
//! optional leading `EXPLAIN` or `EXPLAIN ANALYZE`, it opens with `CREATE
//! USER`, `ALTER USER` or `CREATE CREDENTIAL`. These are the statements
//! NodeDB 0.7.0 redacts in its own audit text
//! (`nodedb-sql/src/ddl_ast/parse/audit_text.rs`). No other statement is
//! redacted or refused, whatever words it holds. A text is read one piece
//! at a time, between every `;`, so a statement after a body counts too.

use nodedb_types::error::{ErrorCode, NodeDbError};

use crate::services::error::StudioError;
use crate::services::nodedb::workbench::sql::{comment_len, pieces};

/// What a redacted statement keeps in place of its secret part.
const REDACTED: &str = " <redacted>";

/// How a statement must open to reach 0.7.0's user or credential parser,
/// and the form the parser takes. The server trims the text, upper-cases
/// it and matches these (`nodedb/src/control/server/native/dispatch/sql.rs:95`,
/// `nodedb-sql/src/ddl_ast/parse/dispatch.rs:22-26`, `user_auth.rs:16-20`,
/// `credential.rs:33`). Any other form reaches the SQL planner, whose
/// error repeats the statement's words.
const ROUTED: [(&str, &str); 3] = [
    (
        "CREATE USER ",
        "CREATE USER <name> WITH PASSWORD '<password>' [ROLE <role>] [TENANT <id>]",
    ),
    (
        "ALTER USER ",
        "ALTER USER <name> SET PASSWORD '<password>' (or SET ROLE <role>, or SET DEFAULT DATABASE <db>)",
    ),
    (
        "CREATE CREDENTIAL ",
        "CREATE CREDENTIAL <name> (TYPE '<type>', <KEY> '<value>', ...)",
    ),
];

/// The form of the first statement of `sql` that bears a secret.
fn routed(sql: &str) -> Option<&'static str> {
    secret_statements(sql).find_map(|(stmt, _, _)| {
        let upper = stmt.trim_start().to_uppercase();
        ROUTED
            .iter()
            .find(|(prefix, _)| upper.starts_with(prefix))
            .map(|(_, form)| *form)
    })
}

/// The first `n` words and quoted names of `stmt`, upper-cased, each with
/// the byte offset where it ends. Whitespace and comments between them are
/// skipped, and the list stops at anything else. Whitespace is what the
/// server trims: any Unicode space, a no-break space included.
fn leading(stmt: &str, n: usize) -> Vec<(usize, String)> {
    let bytes = stmt.as_bytes();
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$' || !c.is_ascii();
    let mut out = Vec::new();
    let mut at = 0;
    while out.len() < n {
        let rest = &stmt[at..];
        let Some(first) = rest.chars().next() else {
            break;
        };
        if first.is_whitespace() {
            at += first.len_utf8();
            continue;
        }
        let len = match first {
            '"' => rest[1..].find('"').map_or(rest.len(), |i| i + 2),
            c if word(c) => rest
                .find(|c: char| c.is_whitespace() || !word(c))
                .unwrap_or(rest.len()),
            _ => match comment_len(&bytes[at..]) {
                0 => break,
                n => {
                    at += n;
                    continue;
                }
            },
        };
        out.push((at + len, rest[..len].to_ascii_uppercase()));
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

/// Each statement of `sql` that bears a secret, with its secret part. The
/// pieces between every `;` hold each such statement the server reads, and
/// one that follows a body too: redact more, never less.
fn secret_statements(sql: &str) -> impl Iterator<Item = (&str, usize, bool)> {
    pieces(sql)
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
        // `pieces` returns slices of `sql`.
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
/// secret, such a statement in a form the server reads as plain SQL, or
/// such a statement as history keeps it: the server would get `<redacted>`
/// in place of the secret.
pub(in crate::services::nodedb) fn check_secrets(sql: &str) -> Result<(), StudioError> {
    for (stmt, _, explain) in secret_statements(sql) {
        if explain {
            return Err(no_plan());
        }
        if routed(stmt).is_none() {
            return Err(StudioError::Refused {
                reason: "Put CREATE USER, ALTER USER or CREATE CREDENTIAL first, with no \
                         comment before it, and one space after each of its first words, \
                         as in `ALTER USER bob SET PASSWORD '...'`. NodeDB reads any other \
                         form as plain SQL, and its error would repeat the secret."
                    .to_string(),
            });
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
/// `BAD_REQUEST` or `PLAN_ERROR` is replaced by a `Rejected` that names
/// only the redacted statement and its form. 0.7.0 repeats a token of a
/// statement it cannot parse (`found 'hunter2'`). The user parser's parse
/// errors arrive as `BAD_REQUEST` (SQLSTATE 42601), the planner's as
/// `PLAN_ERROR`. `BAD_REQUEST` also refuses some parsed statements. Its
/// other errors for these statements quote no secret: `already exists`, a
/// denied permission, an unknown role.
pub(in crate::services::nodedb) fn withheld(sql: &str, error: NodeDbError) -> StudioError {
    let echoes = [ErrorCode::BAD_REQUEST, ErrorCode::PLAN_ERROR];
    if !echoes.contains(&error.code()) || !bears_secret(sql) {
        return StudioError::from(error);
    }
    let form = routed(sql).map_or(String::new(), |f| {
        format!(" The statement takes this form: {f}")
    });
    StudioError::Rejected {
        reason: format!(
            "NodeDB refused `{}` as a bad request. Studio withholds its message, because \
             it can repeat the secret.{form}",
            redacted(sql)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body that runs to the next `;` makes the server read one statement,
    /// with the CREATE USER inside it. History and saved queries must still
    /// drop its secret.
    #[test]
    fn a_secret_after_a_body_is_found() {
        let hidden = "CREATE FUNCTION f() RETURNS INT AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql; CREATE USER app WITH PASSWORD 's3cret'";
        assert!(bears_secret(hidden));
        assert!(!redacted(hidden).contains("s3cret"), "{}", redacted(hidden));
    }

    /// The server trims a no-break space, so the statement reaches the user
    /// parser. Between the first words the server reads plain SQL.
    #[test]
    fn a_no_break_space_is_whitespace_as_it_is_for_the_server() {
        let led = "\u{a0}ALTER USER bob SET PASSWORD 'hunter2'";
        assert!(bears_secret(led));
        assert!(!redacted(led).contains("hunter2"));
        assert!(check_secrets(led).is_ok());
        let split = "ALTER\u{a0}USER bob SET PASSWORD 'hunter2'";
        assert!(!redacted(split).contains("hunter2"));
        assert!(check_secrets(split).is_err());
    }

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
                "alter user \"Bob\" set password E'a\\'b'",
                "alter user \"Bob\" <redacted>",
                false,
            ),
            // Forms the server reads as plain SQL: its error would repeat
            // the password.
            (
                "/* c */ alter user \"Bob\" set password E'a\\'b'",
                "/* c */ alter user \"Bob\" <redacted>",
                true,
            ),
            (
                "-- rotate bob\nALTER USER bob SET PASSWORD 'S3cret!'",
                "-- rotate bob\nALTER USER bob <redacted>",
                true,
            ),
            (
                "ALTER USER\nbob SET PASSWORD 'S3cret!'",
                "ALTER USER\nbob <redacted>",
                true,
            ),
            (
                "ALTER\tUSER bob SET PASSWORD 'S3cret!'",
                "ALTER\tUSER bob <redacted>",
                true,
            ),
            (
                "CREATE  USER bob WITH PASSWORD 'S3cret!'",
                "CREATE  USER bob <redacted>",
                true,
            ),
            (
                "CREATE CREDENTIAL\tc (TYPE 'bearer', TOKEN 'S3cret!')",
                "CREATE CREDENTIAL\tc <redacted>",
                true,
            ),
            (
                "SELECT 1; -- note\nCREATE USER bob WITH PASSWORD 'S3cret!'",
                "SELECT 1; -- note\nCREATE USER bob <redacted>",
                true,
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
        let first = check_secrets("-- rotate bob\nALTER USER bob SET PASSWORD 'S3cret!'");
        assert!(
            matches!(&first, Err(StudioError::Refused { reason }) if reason.contains("first")),
            "{first:?}"
        );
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
        // The planner's error, for a form the user parser never saw.
        let echoes = [(
            "ALTER USER bob SET PASSWORD 'hunter6secret'",
            "sql parse error: Expected: end of statement, found: 'hunter6secret'",
        )];
        for (sql, echo) in echoes {
            let shown = withheld(sql, error(ErrorCode::PLAN_ERROR, echo)).to_string();
            assert!(!shown.to_lowercase().contains("hunter6"), "{shown}");
            assert!(shown.contains("<redacted>"), "{shown}");
        }
        // A parsed statement can be refused as a bad request too: the words
        // say no more than that, and give the form the statement takes.
        let sql = "ALTER USER svc SET PASSWORD 'hunter6secret'";
        let refusal = "cannot assign a password to a service account";
        let shown = withheld(sql, error(ErrorCode::BAD_REQUEST, refusal)).to_string();
        assert!(shown.contains("as a bad request"), "{shown}");
        assert!(!shown.contains("parse"), "{shown}");
        assert!(shown.contains("SET PASSWORD '<password>'"), "{shown}");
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
