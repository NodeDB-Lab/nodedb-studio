//! Passwords in statement text: masked in the console history, and never
//! sent in a form the server repeats in its error. No function here touches
//! the network.

use crate::services::error::StudioError;
use crate::services::nodedb::workbench::sql::{comment_len, literal_len};

/// What the history keeps in place of a password.
pub(in crate::services::nodedb) const MASK: &str = "'********'";

/// `sql` with each password replaced by `MASK`. 0.7.0 takes a password in
/// statement text only in `CREATE USER .. [WITH] PASSWORD '..'` and `ALTER
/// USER .. SET PASSWORD '..'`. `CREATE API KEY` takes none: the server makes
/// the key. A string after `PASSWORD` is masked in any statement. In a user
/// statement, anything else after `PASSWORD` (but `NEVER` and `EXPIRES`) is
/// a password the server refuses, and it is masked to the end of the text.
/// Every delimiter is ASCII, so the byte scan never splits a character.
pub(in crate::services::nodedb) fn masked(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    for (from, to) in password_literals(sql) {
        out.push_str(&sql[at..from]);
        out.push_str(MASK);
        at = to;
    }
    out.push_str(&sql[at..]);
    out
}

/// Refuses `sql` when a password in it must not reach the server: the mask
/// history shows in its place, which would become the password, or a
/// password that is not a quoted string. 0.7.0 refuses that form and repeats
/// it in its error (`found 'hunter2'`, checked live), `EXPLAIN` included.
pub(in crate::services::nodedb) fn check_passwords(sql: &str) -> Result<(), StudioError> {
    let found = password_literals(sql);
    let reason = if found.iter().any(|&(from, to)| &sql[from..to] == MASK) {
        "The password in this statement is the mask history shows in its place. \
         Type the password again, then run the statement."
    } else if found
        .iter()
        .any(|&(from, _)| !["'", "E'", "e'"].iter().any(|q| sql[from..].starts_with(q)))
    {
        "A password goes in single quotes: PASSWORD 'secret'. Studio did not send this \
         statement, because the server's error would repeat the password."
    } else {
        return Ok(());
    };
    Err(StudioError::Refused {
        reason: reason.to_string(),
    })
}

/// The byte range of each password `masked` masks.
fn password_literals(sql: &str) -> Vec<(usize, usize)> {
    let bytes = sql.as_bytes();
    let mut found = Vec::new();
    let (mut at, mut after_password) = (0, false);
    // The first two words of the statement at hand, upper-cased.
    let mut head: Vec<String> = Vec::new();
    while at < bytes.len() {
        let rest = &bytes[at..];
        let c = rest[0];
        let escape = matches!(c, b'E' | b'e') && rest.get(1) == Some(&b'\'');
        let word = if c.is_ascii_alphabetic() || c == b'_' || !c.is_ascii() {
            rest.iter()
                .position(|&b| {
                    !(b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || !b.is_ascii())
                })
                .unwrap_or(rest.len())
        } else {
            0
        };
        let user = matches!(head.as_slice(), [verb, noun] if (verb == "CREATE" || verb == "ALTER") && noun == "USER");
        let keyword = ["NEVER", "EXPIRES"]
            .iter()
            .any(|k| rest[..word].eq_ignore_ascii_case(k.as_bytes()));
        let (len, password) = if c == b'\'' || escape {
            let len = usize::from(escape) + literal_len(&rest[usize::from(escape)..], escape);
            if after_password {
                found.push((at, at + len));
            }
            (len, false)
        } else if c.is_ascii_whitespace() || c == b'=' {
            (1, after_password)
        } else if let n @ 1.. = comment_len(rest) {
            (n, after_password)
        } else if c == b';' {
            head.clear();
            (1, false)
        } else if after_password && user && !keyword {
            found.push((at, bytes.len()));
            break;
        } else if word > 0 {
            if head.len() < 2 {
                head.push(String::from_utf8_lossy(&rest[..word]).to_ascii_uppercase());
            }
            (word, rest[..word].eq_ignore_ascii_case(b"PASSWORD"))
        } else if c == b'"' {
            // A quoted name: `""` is a quote inside it.
            let mut i = 1;
            while i < rest.len() && !(rest[i] == b'"' && rest.get(i + 1) != Some(&b'"')) {
                i += if rest[i] == b'"' { 2 } else { 1 };
            }
            ((i + 1).min(rest.len()), false)
        } else {
            (1, false)
        };
        at += len;
        after_password = password;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_recalled_from_history_carries_the_mask() {
        for sql in [
            "ALTER USER bob SET PASSWORD 'real'",
            "CREATE USER ann WITH PASSWORD = 'it''s'",
            "create user ann with password /* c */ E'a\\'b' ROLE readonly",
            "ALTER USER bob SET PASSWORD hunter2",
        ] {
            let refused = check_passwords(&masked(sql));
            assert!(
                matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("mask")),
                "{sql}"
            );
        }
        // The mask text elsewhere is an ordinary value.
        assert!(check_passwords("SELECT '********'").is_ok());
        assert!(check_passwords("SELECT 1").is_ok());
    }

    /// 0.7.0 refuses a password that is not a quoted string, and its error
    /// repeats it: `found 'hunter2'`, `found identifier "hunter3"`,
    /// `found '$$hun5'`, `PASSWORD clause 'HUNTER6'` (checked live). Studio
    /// masks it in history and never sends it.
    #[test]
    fn a_password_that_is_not_a_quoted_string_is_masked_and_never_sent() {
        for (sql, want) in [
            (
                "ALTER USER a SET PASSWORD hunter2 ",
                "ALTER USER a SET PASSWORD '********'",
            ),
            (
                "create user a with password \"hun ter3\" role readonly",
                "create user a with password '********'",
            ),
            (
                "ALTER USER a SET PASSWORD p@ss4; SELECT 1",
                "ALTER USER a SET PASSWORD '********'",
            ),
            (
                "ALTER USER a SET PASSWORD /* pw */ $$hun5 ter$$",
                "ALTER USER a SET PASSWORD /* pw */ '********'",
            ),
            (
                "ALTER USER a PASSWORD hunter6",
                "ALTER USER a PASSWORD '********'",
            ),
            (
                "CREATE USER a PASSWORD Eagle7",
                "CREATE USER a PASSWORD '********'",
            ),
            (
                "CREATE USER a PASSWORD = 8x",
                "CREATE USER a PASSWORD = '********'",
            ),
            (
                "SELECT 1; CREATE USER b PASSWORD x9",
                "SELECT 1; CREATE USER b PASSWORD '********'",
            ),
        ] {
            assert_eq!(masked(sql), want, "{sql}");
            let refused = check_passwords(sql);
            assert!(
                matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("single quotes")),
                "{sql}: {refused:?}"
            );
        }
        for sql in [
            "CREATE USER a WITH PASSWORD 'x' ROLE readonly",
            "ALTER USER a SET PASSWORD E'x'",
            "ALTER USER a PASSWORD NEVER EXPIRES",
            "ALTER USER a PASSWORD EXPIRES IN 30 DAYS",
            "ALTER USER a MUST CHANGE PASSWORD;",
            "SELECT id, password FROM users WHERE password IS NULL",
        ] {
            assert!(check_passwords(sql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn the_literal_after_password_is_masked() {
        for (sql, want) in [
            (
                "CREATE USER alice WITH PASSWORD 'it''s secret' ROLE readonly",
                "CREATE USER alice WITH PASSWORD '********' ROLE readonly",
            ),
            (
                r"alter user bob set password E'a\'b''c\\' ;",
                "alter user bob set password '********' ;",
            ),
            (
                "Create User c Password /* the pw */ e'x' -- note\n",
                "Create User c Password /* the pw */ '********' -- note\n",
            ),
            (
                "CREATE USER d PASSWORD -- next line\n  'p\u{e4}ss' TENANT 'acme'",
                "CREATE USER d PASSWORD -- next line\n  '********' TENANT 'acme'",
            ),
            (
                "CREATE USER \u{e9} WITH PASSWORD = 'never closed",
                "CREATE USER \u{e9} WITH PASSWORD = '********'",
            ),
        ] {
            assert_eq!(masked(sql), want, "{sql}");
        }
    }

    #[test]
    fn text_without_a_password_literal_is_kept() {
        for sql in [
            "SELECT 1",
            "SELECT 'PASSWORD', \"PASSWORD\" 'x', passwords 'y' FROM t",
            "SELECT '--', 'it''s' /* PASSWORD 'z' */ FROM t",
            "ALTER USER a PASSWORD EXPIRES '2026-12-31T00:00:00Z'",
            "ALTER USER a MUST CHANGE PASSWORD",
            "ALTER USER a PASSWORD NEVER EXPIRES",
            "ALTER USER a PASSWORD EXPIRES IN 30 DAYS",
            "SELECT id, password FROM users WHERE password IS NULL",
            "CREATE API KEY FOR alice EXPIRES 3600",
            "",
        ] {
            assert_eq!(masked(sql), sql, "{sql}");
        }
    }
}
