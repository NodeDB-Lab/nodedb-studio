//! Statement text, read the way NodeDB 0.7.0 reads it before it runs it.
//!
//! `statements` mirrors the server's splitter
//! (`control/server/shared/sql_split.rs` at v0.7.0): the server runs each
//! statement of a text in turn. `control_of` mirrors the server's
//! transaction-control classifier (`nodedb-sql/src/txn_control` at v0.7.0):
//! the same tokens and the same grammar. Comments, whitespace and a closing `;` are skipped, keywords
//! match in any case, and an unquoted savepoint name folds to lower case. A
//! statement the server runs as transaction control is one Studio tracks as
//! transaction control. The one exception is BEGIN: any BEGIN counts, so no
//! spelling the server accepts can open a transaction on a pooled connection.
//!
//! `first_word` and `is_plain_read` are Studio's own coarse checks.

use std::iter::Peekable;
use std::str::Chars;

/// One token of the transaction-control grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// An unquoted word. `upper` matches keywords. `folded` is the name the
    /// server gives an unquoted identifier.
    Word {
        upper: String,
        folded: String,
    },
    /// A double-quoted identifier, its case kept.
    Quoted(String),
    Comma,
}

impl Token {
    fn is(&self, keyword: &str) -> bool {
        matches!(self, Token::Word { upper, .. } if upper == keyword)
    }

    fn name(&self) -> Option<&str> {
        match self {
            Token::Word { folded, .. } => Some(folded),
            Token::Quoted(name) => Some(name),
            Token::Comma => None,
        }
    }
}

/// Skip the comment `c` opens. `Some(true)` when `c` opened one,
/// `Some(false)` when it did not, `None` for an unclosed block comment.
fn comment(c: char, chars: &mut Peekable<Chars<'_>>) -> Option<bool> {
    if c == '-' && chars.peek() == Some(&'-') {
        chars.by_ref().find(|&n| n == '\n');
        return Some(true);
    }
    if c == '/' && chars.peek() == Some(&'*') {
        chars.next();
        let mut depth = 1usize;
        while depth > 0 {
            match chars.next()? {
                '*' if chars.peek() == Some(&'/') => {
                    chars.next();
                    depth -= 1;
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    depth += 1;
                }
                _ => {}
            }
        }
        return Some(true);
    }
    Some(false)
}

/// The word that starts with `first`.
fn word(first: char, chars: &mut Peekable<Chars<'_>>) -> String {
    let mut word = String::from(first);
    while let Some(&n) = chars
        .peek()
        .filter(|n| n.is_alphanumeric() || **n == '_' || **n == '$')
    {
        word.push(n);
        chars.next();
    }
    word
}

/// The tokens of `sql`. `None` when anything follows a `;`, a character is
/// outside the grammar, or a quote or comment is left open.
fn tokenize(sql: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut chars = sql.chars().peekable();
    let mut ended = false;
    while let Some(c) = chars.next() {
        if c.is_whitespace() || comment(c, &mut chars)? {
            continue;
        }
        if c == ';' {
            ended = true;
            continue;
        }
        if ended {
            return None;
        }
        if c == ',' {
            out.push(Token::Comma);
        } else if c == '"' {
            let mut name = String::new();
            loop {
                match chars.next()? {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        name.push('"');
                    }
                    '"' => break,
                    other => name.push(other),
                }
            }
            if name.is_empty() {
                return None;
            }
            out.push(Token::Quoted(name));
        } else if c.is_alphabetic() || c == '_' {
            let w = word(c, &mut chars);
            out.push(Token::Word {
                upper: w.to_ascii_uppercase(),
                folded: w.to_ascii_lowercase(),
            });
        } else {
            return None;
        }
    }
    Some(out)
}

/// Transaction control written as a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::nodedb) enum Control {
    Begin,
    Commit,
    Rollback,
    /// `COMMIT AND CHAIN` or `ROLLBACK AND CHAIN`: it ends the transaction
    /// and opens the next one.
    Chain,
    Savepoint(String),
    Release(String),
    RollbackTo(String),
}

/// Drop one leading `WORK` or `TRANSACTION`.
fn skip_noise(tokens: &[Token]) -> &[Token] {
    match tokens.split_first() {
        Some((first, rest)) if first.is("WORK") || first.is("TRANSACTION") => rest,
        _ => tokens,
    }
}

/// `ending` for nothing or `AND NO CHAIN`, `Chain` for `AND CHAIN`, `None`
/// for anything else.
fn ends(tokens: &[Token], ending: Control) -> Option<Control> {
    match tokens {
        [] => Some(ending),
        [and, chain] if and.is("AND") && chain.is("CHAIN") => Some(Control::Chain),
        [and, no, chain] if and.is("AND") && no.is("NO") && chain.is("CHAIN") => Some(ending),
        _ => None,
    }
}

/// The one savepoint name `tokens` holds, after an optional `SAVEPOINT`
/// keyword when `keyword_optional` is set.
fn savepoint_name(tokens: &[Token], keyword_optional: bool) -> Option<String> {
    let tokens = match tokens {
        [first, rest @ ..] if keyword_optional && first.is("SAVEPOINT") && !rest.is_empty() => rest,
        _ => tokens,
    };
    match tokens {
        [name] => name.name().map(str::to_owned),
        _ => None,
    }
}

/// The transaction control `sql` spells, or `None` for any other statement.
pub(in crate::services::nodedb) fn control_of(sql: &str) -> Option<Control> {
    let tokens = tokenize(sql)?;
    let (head, rest) = tokens.split_first()?;
    let Token::Word { upper, .. } = head else {
        return None;
    };
    match upper.as_str() {
        "BEGIN" => Some(Control::Begin),
        "START" => rest
            .first()
            .filter(|t| t.is("TRANSACTION"))
            .map(|_| Control::Begin),
        "COMMIT" | "END" => ends(skip_noise(rest), Control::Commit),
        "ABORT" => ends(skip_noise(rest), Control::Rollback),
        "ROLLBACK" => {
            let rest = skip_noise(rest);
            match rest.split_first() {
                Some((to, target)) if to.is("TO") => {
                    savepoint_name(target, true).map(Control::RollbackTo)
                }
                _ => ends(rest, Control::Rollback),
            }
        }
        "SAVEPOINT" => savepoint_name(rest, false).map(Control::Savepoint),
        "RELEASE" => savepoint_name(rest, true).map(Control::Release),
        _ => None,
    }
}

/// The statement texts that open a body whose `;` do not end the statement
/// until `END;`.
const PROCEDURAL: [&str; 11] = [
    "CREATE TRIGGER ",
    "CREATE OR REPLACE TRIGGER ",
    "CREATE SYNC TRIGGER ",
    "CREATE OR REPLACE SYNC TRIGGER ",
    "CREATE DEFERRED TRIGGER ",
    "CREATE OR REPLACE DEFERRED TRIGGER ",
    "CREATE FUNCTION ",
    "CREATE OR REPLACE FUNCTION ",
    "CREATE PROCEDURE ",
    "CREATE OR REPLACE PROCEDURE ",
    "CREATE SCHEDULE ",
];

/// The statements the server runs for `sql`, trimmed, without empty ones.
/// A `;` ends a statement outside a quote, a dollar quote and a comment.
/// After BEGIN in a statement that opens with `PROCEDURAL`, only a `;` right
/// after the word END does. As on the server, the words inside a dollar
/// quote count too. Every delimiter is ASCII, so the byte scan never splits
/// a character.
pub(in crate::services::nodedb) fn statements(sql: &str) -> Vec<&str> {
    twice(sql, true)
}

/// The pieces of `sql` between every `;` outside a quote, a dollar quote
/// and a comment, as `statements` finds them with no body rule. Each
/// statement `statements` finds outside a body is one of these pieces.
pub(in crate::services::nodedb) fn pieces(sql: &str) -> Vec<&str> {
    twice(sql, false)
}

/// The server's splitter opens a block comment at `/*` inside a `--`
/// comment. Its SQL planner then reads each piece with plain comments and
/// runs every statement it finds there. So split as the splitter does, then
/// split each piece again.
fn twice(sql: &str, bodies: bool) -> Vec<&str> {
    split(sql, bodies, true)
        .into_iter()
        .flat_map(|piece| split(piece, bodies, false))
        .collect()
}

/// `statements`, or with `bodies` off, `pieces`, read once. `splitter`:
/// comments as the server's splitter reads them.
fn split(sql: &str, bodies: bool, splitter: bool) -> Vec<&str> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut at) = (0, 0);
    // Inside a procedural body, and whether its last word was END.
    let (mut body, mut after_end) = (false, false);
    // The open dollar quote's delimiter, and where the last one closed: the
    // server forgets the character before a `$` that follows a close.
    let (mut dollar, mut closed_at): (Option<&str>, usize) = (None, 0);
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    while at < bytes.len() {
        let rest = &bytes[at..];
        let c = rest[0];
        let word_len = rest.iter().position(|&b| !is_word(b)).unwrap_or(rest.len());
        let len = if let Some(d) = dollar {
            if rest.starts_with(d.as_bytes()) {
                dollar = None;
                closed_at = at + d.len();
                d.len()
            } else {
                see_word(
                    &rest[..word_len],
                    &sql[start..],
                    at - start,
                    &mut body,
                    &mut after_end,
                );
                word_len
            }
        } else if c == b';' {
            if !bodies || !body || after_end {
                out.push(&sql[start..at]);
                start = at + 1;
                (body, after_end) = (false, false);
            }
            1
        } else if c == b'\'' {
            literal_len(rest, false)
        } else if c == b'"' {
            rest[1..]
                .iter()
                .position(|&b| b == b'"')
                .map_or(rest.len(), |i| i + 2)
        } else if let n @ 1.. = if splitter {
            splitter_comment_len(rest)
        } else {
            comment_len(rest)
        } {
            n
        } else if let Some(d) = (c == b'$')
            .then(|| sql[..at].chars().next_back().filter(|_| at != closed_at))
            .filter(|p| !p.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == '$'))
            .and_then(|_| dollar_delimiter(&sql[at..]))
        {
            dollar = Some(d);
            d.len()
        } else if matches!(&rest[..word_len], b"E" | b"e") && rest.get(1) == Some(&b'\'') {
            1 + literal_len(&rest[1..], true)
        } else {
            see_word(
                &rest[..word_len],
                &sql[start..],
                at - start,
                &mut body,
                &mut after_end,
            );
            word_len
        };
        at += len.max(1);
    }
    out.push(&sql[start..]);
    out.into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Move the block state past `word`, found `at` bytes into `stmt`: BEGIN
/// in a statement that opens with `PROCEDURAL` opens a body, and in a body
/// the last word says whether a `;` splits. An empty word changes nothing.
fn see_word(word: &[u8], stmt: &str, at: usize, body: &mut bool, after_end: &mut bool) {
    if word.is_empty() {
        return;
    }
    if *body {
        *after_end = word.eq_ignore_ascii_case(b"END");
    } else if word.eq_ignore_ascii_case(b"BEGIN") {
        let head = stmt[..at].trim_start().to_ascii_uppercase();
        *body = PROCEDURAL.iter().any(|p| head.starts_with(p));
        *after_end = false;
    }
}

/// The delimiter `$tag$` that opens `rest`, or `None` for a `$` that opens
/// no dollar quote (`$1`).
fn dollar_delimiter(rest: &str) -> Option<&str> {
    rest[1..]
        .char_indices()
        .find(|&(i, c)| !(c.is_alphabetic() || c == '_' || (i > 0 && c.is_alphanumeric())))
        .filter(|&(_, c)| c == '$')
        .map(|(i, _)| &rest[..i + 2])
}

/// The first word of `sql`, upper-cased, after whitespace, comments and
/// `;`. `None` when the text starts with anything else.
pub(in crate::services::nodedb) fn first_word(sql: &str) -> Option<String> {
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() || c == ';' || comment(c, &mut chars)? {
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            return Some(word(c, &mut chars).to_ascii_uppercase());
        }
        return None;
    }
    None
}

/// The byte length of the string literal that opens `rest`: `'..'` with
/// `''` for a quote, or with `escape` (`E'..'`) also `\` before any
/// character. An unclosed literal runs to the end.
fn literal_len(rest: &[u8], escape: bool) -> usize {
    let mut i = 1;
    while i < rest.len() {
        match rest[i] {
            b'\\' if escape => i += 2,
            b'\'' if rest.get(i + 1) == Some(&b'\'') => i += 2,
            b'\'' => return i + 1,
            _ => i += 1,
        }
    }
    rest.len()
}

/// The byte length of the comment that opens `rest`, `0` for none. Block
/// comments nest, as in `comment`. An unclosed one runs to the end.
pub(super) fn comment_len(rest: &[u8]) -> usize {
    if rest.starts_with(b"--") {
        return rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
    }
    if !rest.starts_with(b"/*") {
        return 0;
    }
    block_end(rest, 2)
}

/// `comment_len` as the server's splitter reads it: a `/*` inside a `--`
/// comment opens a block comment that runs past the newline. The rest of
/// that line neither nests nor closes it.
fn splitter_comment_len(rest: &[u8]) -> usize {
    let n = comment_len(rest);
    if !rest.starts_with(b"--") || n == rest.len() || !rest[..n].windows(2).any(|w| w == b"/*") {
        return n;
    }
    block_end(rest, n + 1)
}

/// Where the block comment open at depth 1 before `from` ends in `rest`.
fn block_end(rest: &[u8], from: usize) -> usize {
    let (mut i, mut depth) = (from, 1usize);
    while i < rest.len() && depth > 0 {
        if rest[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
        } else if rest[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

/// The first words of a statement that only reads.
const READS: &[&str] = &["SELECT", "SHOW", "DESCRIBE", "EXPLAIN", "WITH"];

/// Words that can write, run a statement, or change the session or the
/// transaction. One anywhere in the text, even in a string or a comment,
/// makes the statement not a read.
const WRITES: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "UPSERT",
    "MERGE",
    "INTO",
    "CREATE",
    "DROP",
    "ALTER",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "COPY",
    "CALL",
    "DO",
    "EXECUTE",
    "PREPARE",
    "NEXTVAL",
    "SETVAL",
    "ANALYZE",
    "VACUUM",
    "REFRESH",
    "BEGIN",
    "START",
    "COMMIT",
    "ROLLBACK",
    "ABORT",
    "SAVEPOINT",
    "RELEASE",
    "DISCARD",
    "RESET",
    "SET",
    "LISTEN",
    "NOTIFY",
    "KILL",
    "LOCK",
];

/// Whether `sql` is one statement that only reads, so running it again
/// changes nothing. Unsure is not a read: a second statement, a first word
/// outside `READS`, or any word of `WRITES` anywhere.
pub(in crate::services::nodedb) fn is_plain_read(sql: &str) -> bool {
    let one_statement = !sql.trim_end().trim_end_matches(';').contains(';');
    one_statement
        && first_word(sql).is_some_and(|w| READS.contains(&w.as_str()))
        && !sql
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|w| WRITES.iter().any(|k| k.eq_ignore_ascii_case(w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_in_any_spelling_is_control() {
        for sql in [
            "BEGIN",
            "begin;",
            "Begin Work",
            "START TRANSACTION",
            "start transaction isolation level serializable, read only ;",
            "-- open\nBEGIN /* a /* nested */ note */",
            "BEGIN FOO",
        ] {
            assert_eq!(control_of(sql), Some(Control::Begin), "{sql}");
        }
    }

    #[test]
    fn commit_and_rollback_follow_the_server_grammar() {
        for sql in [
            "COMMIT",
            "commit work",
            "END TRANSACTION;",
            "COMMIT AND NO CHAIN",
            "/* c */ COMMIT",
            "-- c\ncommit",
        ] {
            assert_eq!(control_of(sql), Some(Control::Commit), "{sql}");
        }
        for sql in ["ROLLBACK", "abort work", "ROLLBACK -- end the block\n"] {
            assert_eq!(control_of(sql), Some(Control::Rollback), "{sql}");
        }
    }

    #[test]
    fn savepoints_follow_the_server_grammar() {
        let sp = |n: &str| Some(Control::Savepoint(n.into()));
        assert_eq!(control_of("SAVEPOINT s1"), sp("s1"));
        assert_eq!(control_of("savepoint S1;"), sp("s1"));
        assert_eq!(control_of(r#"SAVEPOINT "Mixed""#), sp("Mixed"));
        for sql in ["RELEASE SAVEPOINT s1", "release s1", "RELEASE S1;"] {
            assert_eq!(
                control_of(sql),
                Some(Control::Release("s1".into())),
                "{sql}"
            );
        }
        for sql in [
            "ROLLBACK TO SAVEPOINT s1",
            "rollback to s1",
            "ROLLBACK WORK TO SAVEPOINT s1",
            "/* undo */ ROLLBACK TRANSACTION TO s1;",
        ] {
            assert_eq!(
                control_of(sql),
                Some(Control::RollbackTo("s1".into())),
                "{sql}"
            );
        }
        assert_eq!(
            control_of(r#"ROLLBACK TO "S""#),
            Some(Control::RollbackTo("S".into()))
        );
    }

    /// The server classifies none of these as transaction control: a near
    /// miss runs as a statement, and the server fails it.
    #[test]
    fn statements_that_only_look_like_control_are_statements() {
        for sql in [
            "SELECT 1",
            "BEGINNING",
            "COMMIT CHAIN",
            "COMMIT AND",
            "ROLLBACK TO SAVEPOINT s1 AND CHAIN",
            "COMMIT OFFSETS ON s CONSUMER GROUP g",
            "COMMIT PREPARED 'x'",
            ";COMMIT",
            "; ROLLBACK",
            "ABORT TO s1",
            "ROLLBACK TO",
            "SAVEPOINT",
            "SAVEPOINT a b",
            "BEGIN; SELECT 1",
            "ROLLBACK /* open",
            "",
        ] {
            assert_eq!(control_of(sql), None, "{sql}");
        }
    }

    #[test]
    fn and_chain_ends_one_transaction_and_opens_the_next() {
        for sql in [
            "COMMIT AND CHAIN",
            "commit work and chain;",
            "END TRANSACTION AND CHAIN",
            "COMMIT /* note */ AND CHAIN",
            "ROLLBACK AND CHAIN",
            "abort work and chain",
            "ROLLBACK -- keep\n AND CHAIN",
        ] {
            assert_eq!(control_of(sql), Some(Control::Chain), "{sql}");
        }
        assert_eq!(control_of("ROLLBACK AND NO CHAIN"), Some(Control::Rollback));
    }

    /// The server's own split table (`sql_split_tests.rs`, 0.7.0), and the
    /// quotes it names.
    #[test]
    fn statements_split_where_the_server_splits() {
        let trigger = "CREATE TRIGGER t AFTER INSERT ON a FOR EACH ROW BEGIN SELECT 1; END";
        let if_block = "CREATE TRIGGER n BEFORE INSERT ON u FOR EACH ROW BEGIN IF NEW.a = TRUE THEN INSERT INTO x (id) VALUES (NEW.id); END IF; END";
        for (sql, expected) in [
            ("", &[][..]),
            (" ; ", &[]),
            (";;  ;", &[]),
            ("SELECT 1", &["SELECT 1"]),
            ("SELECT 1;", &["SELECT 1"]),
            ("SELECT 1; SELECT 2", &["SELECT 1", "SELECT 2"]),
            ("SELECT 1;; SELECT 2;", &["SELECT 1", "SELECT 2"]),
            (
                "INSERT INTO t (v) VALUES ('a;b'); SELECT 2",
                &["INSERT INTO t (v) VALUES ('a;b')", "SELECT 2"],
            ),
            (
                "SELECT \"a;b\" FROM t; SELECT 2",
                &["SELECT \"a;b\" FROM t", "SELECT 2"],
            ),
            ("SELECT $$a;b$$; SELECT 2", &["SELECT $$a;b$$", "SELECT 2"]),
            (
                "SELECT $t$a;$$;b$t$; SELECT 2",
                &["SELECT $t$a;$$;b$t$", "SELECT 2"],
            ),
            ("SELECT $1; SELECT 2", &["SELECT $1", "SELECT 2"]),
            (
                "SELECT E'a\\';b'; SELECT 2",
                &["SELECT E'a\\';b'", "SELECT 2"],
            ),
            (
                "SELECT 'it''s;'; SELECT 2",
                &["SELECT 'it''s;'", "SELECT 2"],
            ),
            (
                "-- one; two\nSELECT 1; /* a; /* b; */ c */ SELECT 2",
                &["-- one; two\nSELECT 1", "/* a; /* b; */ c */ SELECT 2"],
            ),
            (
                "  BEGIN ;\n INSERT INTO t (id) VALUES ('a') ; COMMIT ",
                &["BEGIN", "INSERT INTO t (id) VALUES ('a')", "COMMIT"],
            ),
            (
                "CREATE TRIGGER t AFTER INSERT ON a FOR EACH ROW BEGIN SELECT 1; END; SELECT 2",
                &[trigger, "SELECT 2"],
            ),
            (
                "CREATE TRIGGER n BEFORE INSERT ON u FOR EACH ROW BEGIN IF NEW.a = TRUE THEN INSERT INTO x (id) VALUES (NEW.id); END IF; END; SELECT 1;",
                &[if_block, "SELECT 1"],
            ),
            // Only a procedural statement opens a body.
            ("SELECT 1 AS begin; END", &["SELECT 1 AS begin", "END"]),
            // The server reads the words inside a dollar quote: END there
            // arms the split.
            (
                "CREATE SCHEDULE s CRON '* * * * *' AS BEGIN UPSERT INTO t (id) VALUES (1); END x $$ end $$; DELETE FROM orders",
                &[
                    "CREATE SCHEDULE s CRON '* * * * *' AS BEGIN UPSERT INTO t (id) VALUES (1); END x $$ end $$",
                    "DELETE FROM orders",
                ],
            ),
            // A `$` after any letter opens no quote, a non-ASCII one too.
            ("SELECT é$$; SELECT 2", &["SELECT é$$", "SELECT 2"]),
            // The server's splitter opens a block comment at `/*` inside a
            // `--` comment, open past the newline. Both texts ran the
            // DELETE live.
            (
                "SELECT 1 -- a /*\n-- */; DELETE FROM t",
                &["SELECT 1 -- a /*\n-- */", "DELETE FROM t"],
            ),
            // Its planner reads each piece with plain comments.
            (
                "SELECT 1 -- a /* b */\n; DELETE FROM t",
                &["SELECT 1 -- a /* b */", "DELETE FROM t"],
            ),
            // After a dollar quote closes, the server forgets the `$`.
            (
                "SELECT $a$x$a$$$; SELECT 2",
                &["SELECT $a$x$a$$$; SELECT 2"],
            ),
        ] {
            assert_eq!(statements(sql), expected, "{sql:?}");
        }
    }

    #[test]
    fn the_first_word_skips_comments_space_and_semicolons() {
        assert_eq!(first_word("  select 1").as_deref(), Some("SELECT"));
        assert_eq!(
            first_word("/* a /* b */ */ -- c\n ;discard all").as_deref(),
            Some("DISCARD")
        );
        assert_eq!(first_word("(SELECT 1)"), None);
        assert_eq!(first_word("/* open"), None);
        assert_eq!(first_word(" ; "), None);
    }

    #[test]
    fn only_plain_reads_are_reads() {
        for sql in [
            "SELECT id FROM t",
            "select * from t where n > 1;",
            "-- note\nSHOW COLLECTIONS",
            "DESCRIBE t",
            "EXPLAIN SELECT 1",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "SELECT inserted_at FROM t",
        ] {
            assert!(is_plain_read(sql), "{sql}");
        }
        for sql in [
            "INSERT INTO t (id) VALUES ('a') RETURNING id",
            "WITH x AS (DELETE FROM t RETURNING id) SELECT * FROM x",
            "UPDATE t SET n = 1",
            "SELECT 1; DELETE FROM t",
            "SELECT '--'; DELETE FROM t",
            "SELECT nextval('s')",
            "SELECT * INTO u FROM t",
            "EXPLAIN ANALYZE SELECT 1",
            "/* /* */ DELETE FROM t */ SELECT 1",
            "SELECT * FROM t WHERE note = 'delete me'",
            "(SELECT 1)",
            "CALL p()",
            "",
        ] {
            assert!(!is_plain_read(sql), "{sql}");
        }
    }
}
