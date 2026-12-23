//! The `MATCH` statement Studio writes for a parsed Cypher pattern.
//!
//! The editor's text never reaches the server. Studio parses it and writes
//! the statement again from the parts: its own variable names, labels and
//! fields that are one bare word, and bound values. NodeDB 0.7.0 drops a
//! node's `{field: value}` map without an error (checked live), so each pair
//! is written as a `WHERE` condition.

use nodedb_types::Value;

use crate::models::graph::cypher::{Cmp, Literal, Pattern, Way};
use crate::services::error::StudioError;
use crate::services::nodedb::sql::{ident, word};

/// Matches one run reads at most, whatever the query and the form ask for.
pub(super) const MAX_MATCHES: usize = 1000;

/// The parser reads a number as an `f64`. From here up it can be rounded.
const EXACT: f64 = 9_007_199_254_740_992.0;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MatchStatement {
    pub sql: String,
    pub params: Vec<Value>,
    /// Hop `i` is in columns `e{i}` and `i{i}`, between these node columns.
    pub hops: Vec<HopColumns>,
    /// The matches to keep. The statement asks for one more, so a cut shows.
    pub cap: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct HopColumns {
    pub left: String,
    pub right: String,
    pub way: Way,
}

/// `pattern` on `graph`, reading at most `limit` matches. It returns every
/// node and relationship of the pattern, not only what `RETURN` names: the
/// canvas draws the subgraph the matches walk.
pub(super) fn match_statement(
    graph: &str,
    pattern: &Pattern,
    limit: usize,
) -> Result<MatchStatement, StudioError> {
    if pattern.hops.is_empty() {
        return Err(StudioError::Unsupported {
            what: "a pattern with no relationship: NodeDB 0.7.2 matches edges. Write (a)-->(b)."
                .to_string(),
        });
    }
    if pattern.hops.iter().any(|h| (h.min, h.max) != (1, 1)) {
        return Err(StudioError::Unsupported {
            what: "drawing a variable-length hop: NodeDB 0.7.2 returns the nodes it walks, not \
                   its edges. Write one or two single hops, or run the query in Query."
                .to_string(),
        });
    }
    // A variable used twice is one node, so it keeps its first name.
    let index = |var: &str| pattern.nodes.iter().position(|n| n.var == var);
    let name = |i: usize| {
        let var = &pattern.nodes[i].var;
        let first = if var.is_empty() { None } else { index(var) };
        format!("n{}", first.unwrap_or(i))
    };
    if (0..pattern.hops.len()).any(|h| name(h) == name(h + 1)) {
        return Err(StudioError::Unsupported {
            what: "one node at both ends of a relationship: NodeDB 0.7.2 ignores the repeated \
                   name. Write (a)-->(b): its matches include the self-loops."
                .to_string(),
        });
    }
    // NodeDB 0.7.0 drops matches without an error unless they all sit around
    // one node. On the edges a->b->c->d, `MATCH (a)-[:R]->(b)-[:R]->(c)-[:R]->
    // (d)` answers no row, and so does `(a:L)-[:R]->(b)-[:R]->(c)` for most
    // labelled nodes. Checked live against a reference matcher: one or two
    // relationships are right, and so is a label on a node that each touches.
    let mut labelled: Vec<String> = (0..pattern.nodes.len())
        .filter(|&i| pattern.nodes[i].label.is_some())
        .map(name)
        .collect();
    labelled.dedup();
    let hops = pattern.hops.len();
    let lost = if hops > 2 {
        Some(
            "a pattern of more than two relationships: NodeDB 0.7.2 leaves out matches without an error. Write at most two, then expand a node",
        )
    } else if labelled.len() > 1
        || labelled
            .iter()
            .any(|n| (0..hops).any(|h| name(h) != *n && name(h + 1) != *n))
    {
        Some(
            "these node labels: NodeDB 0.7.2 leaves out matches without an error unless one node has a label and every relationship touches it. Keep at most that label",
        )
    } else {
        None
    };
    if let Some(what) = lost {
        return Err(StudioError::Unsupported {
            what: what.to_string(),
        });
    }

    let mut params = vec![Value::String(ident(graph, "graph")?.to_string())];
    let mut text = String::from("MATCH ");
    let mut conditions = Vec::new();
    for (i, node) in pattern.nodes.iter().enumerate() {
        if let Some(hop) = i.checked_sub(1).map(|h| &pattern.hops[h]) {
            let label = match &hop.relation {
                Some(r) => format!(":{}", word(r, "relationship type")?),
                None => String::new(),
            };
            let h = i - 1;
            text.push_str(&match hop.way {
                Way::Out => format!("-[e{h}{label}]->"),
                Way::In => format!("<-[e{h}{label}]-"),
            });
        }
        let label = match &node.label {
            Some(l) => format!(":{}", word(l, "label")?),
            None => String::new(),
        };
        text.push_str(&format!("({}{label})", name(i)));
        for (field, value) in &node.props {
            conditions.push(condition(&name(i), field, Cmp::Eq, value, &mut params)?);
        }
    }
    for c in &pattern.conditions {
        let i = index(&c.var).ok_or_else(|| StudioError::Syntax {
            reason: format!("`{}` is not a node in the pattern", c.var),
        })?;
        conditions.push(condition(&name(i), &c.field, c.op, &c.value, &mut params)?);
    }

    let mut columns: Vec<String> = (0..pattern.nodes.len()).map(name).collect();
    columns.sort();
    columns.dedup();
    columns.extend((0..pattern.hops.len()).map(|h| format!("e{h}, id(e{h}) AS i{h}")));
    let cap = pattern
        .limit
        .unwrap_or(limit)
        .min(limit)
        .clamp(1, MAX_MATCHES);
    text.push_str(" IN $1");
    if !conditions.is_empty() {
        text.push_str(&format!(" WHERE {}", conditions.join(" AND ")));
    }
    text.push_str(&format!(" RETURN {} LIMIT {}", columns.join(", "), cap + 1));
    let hops = pattern
        .hops
        .iter()
        .enumerate()
        .map(|(h, hop)| HopColumns {
            left: name(h),
            right: name(h + 1),
            way: hop.way,
        })
        .collect();
    Ok(MatchStatement {
        sql: text,
        params,
        hops,
        cap,
    })
}

/// `node.field op value`. `_id` is the node's identity, as the inspector
/// shows it. An edge's end may have no record to read a field from, so it is
/// written `id(node)`, which the server compares as text.
fn condition(
    node: &str,
    field: &str,
    op: Cmp,
    value: &Literal,
    params: &mut Vec<Value>,
) -> Result<String, StudioError> {
    let left = if field == "_id" {
        format!("id({node})")
    } else {
        if let Literal::Str(text) = value {
            keeps_its_type(op, text)?;
        }
        format!("{node}.{}", word(field, "field")?)
    };
    Ok(format!(
        "{left} {} {}",
        op.symbol(),
        operand(value, params)?
    ))
}

/// `value` as the right side of a comparison. Text and numbers are bound.
/// Studio writes `true` and `false` itself: 0.7.0 splices a bound boolean in
/// as `TRUE`, which `MATCH` reads as text and never matches (checked live).
fn operand(value: &Literal, params: &mut Vec<Value>) -> Result<String, StudioError> {
    let bound = match value {
        Literal::Bool(b) => return Ok(b.to_string()),
        Literal::Str(s) => Value::String(s.clone()),
        Literal::Num(n) if n.abs() >= EXACT => {
            return Err(StudioError::Refused {
                reason:
                    "Studio rounds a whole number past 9007199254740991, so it would not match. \
                         Put the number in quotes and compare it with `=`: NodeDB reads its digits \
                         exactly."
                        .to_string(),
            });
        }
        Literal::Num(n) if n.fract() == 0.0 => Value::Integer(*n as i64),
        Literal::Num(n) => Value::Float(*n),
    };
    params.push(bound);
    Ok(format!("${}", params.len()))
}

/// Refuse quoted text the server compares as another type. 0.7.0 drops the
/// quotes of a compared value and reads it as an `i64`, an `f64`, a `bool`,
/// else text, with Rust's `parse` (`coerce_literal`, checked live). Text that
/// becomes a number still equals the same stored text, so `=` stays, except
/// on digits past `i64`: the server rounds those and finds nothing.
fn keeps_its_type(op: Cmp, text: &str) -> Result<(), StudioError> {
    let reason = if text.parse::<bool>().is_ok() {
        format!(
            "NodeDB reads '{text}' as a boolean, even in quotes, so it never matches text. To match a boolean, remove the quotes."
        )
    } else if op != Cmp::Eq && text.parse::<f64>().is_ok() {
        format!(
            "NodeDB reads '{text}' as a number, even in quotes, so `{}` skips fields that hold other text. To compare numbers, remove the quotes.",
            op.symbol()
        )
    } else if text.parse::<i64>().is_err() && text.parse::<i128>().is_ok() {
        format!(
            "NodeDB rounds '{text}', even in quotes, so `=` finds nothing. Filter on another field."
        )
    } else {
        return Ok(());
    };
    Err(StudioError::Refused { reason })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::graph::cypher::parse;

    fn written(text: &str, limit: usize) -> Result<MatchStatement, StudioError> {
        match_statement("people", &parse(text).expect("parses"), limit)
    }

    #[test]
    fn a_pattern_is_written_again_from_its_parts() {
        let m = written(
            "MATCH (u)-[:POSTED]->(p:Post)<-[]-(t {name: \"db\"}) \
             WHERE u.country = 'MY' AND p.score >= 2.5 AND u.age > 30 RETURN u LIMIT 10",
            50,
        )
        .expect("writes");
        assert_eq!(
            m.sql,
            "MATCH (n0)-[e0:POSTED]->(n1:Post)<-[e1]-(n2) IN $1 \
             WHERE n2.name = $2 AND n0.country = $3 AND n1.score >= $4 AND n0.age > $5 \
             RETURN n0, n1, n2, e0, id(e0) AS i0, e1, id(e1) AS i1 LIMIT 11"
        );
        assert_eq!(
            m.params,
            [
                Value::String("people".into()),
                Value::String("db".into()),
                Value::String("MY".into()),
                Value::Float(2.5),
                Value::Integer(30),
            ]
        );
        assert_eq!((m.hops[0].way, m.hops[1].way), (Way::Out, Way::In));
        assert_eq!(
            (m.hops[1].left.as_str(), m.hops[1].right.as_str()),
            ("n1", "n2")
        );
    }

    #[test]
    fn typed_text_cannot_change_the_statement() {
        let plain = written("MATCH (a)-->(b) WHERE a.name = 'x' RETURN a", 5).expect("writes");
        for evil in [
            "x' OR a.name <> 'y",
            "x'' RETURN n0 --",
            "$1",
            "x\\",
            "*/ ; DROP COLLECTION people",
        ] {
            let text = format!(
                "MATCH (a)-->(b) WHERE a.name = {} RETURN a",
                Literal::Str(evil.into())
            );
            let m = written(&text, 5).expect("writes");
            assert_eq!(m.sql, plain.sql);
            assert_eq!(m.params[1], Value::String(evil.into()));
        }
        // A part that is not one bare word never gets in, parser or not.
        let mut p = parse("MATCH (a:L)-[:R]->(b) WHERE a.f = 1 RETURN a").expect("parses");
        p.nodes[0].label = Some("L) IN 'other' RETURN n0 //".into());
        assert!(matches!(
            match_statement("people", &p, 5),
            Err(StudioError::Refused { .. })
        ));
        assert!(
            match_statement("pe'ople", &parse("MATCH (a)-->(b) RETURN a").expect("p"), 5).is_err()
        );
    }

    #[test]
    fn studio_writes_a_boolean_itself() {
        let m = written("MATCH (a)-->(b) WHERE a.active = true RETURN a", 5).expect("writes");
        assert!(m.sql.contains("WHERE n0.active = true RETURN"), "{}", m.sql);
        assert_eq!(m.params.len(), 1);
    }

    /// `condition` on a node `a`, as Studio sends it.
    fn filtered(condition: &str) -> Result<MatchStatement, StudioError> {
        written(&format!("MATCH (a)-->(b) WHERE {condition} RETURN a"), 5)
    }

    #[test]
    fn a_whole_number_studio_would_round_is_refused() {
        for n in [
            "9007199254740992",
            "1234567890123456789",
            "-1234567890123456789",
        ] {
            let sent = filtered(&format!("a.uid = {n}"));
            assert!(
                matches!(sent, Err(StudioError::Refused { .. })),
                "{n}: {sent:?}"
            );
        }
        let exact = filtered("a.uid = 9007199254740991").expect("writes");
        assert_eq!(exact.params[1], Value::Integer(9_007_199_254_740_991));
        assert!(filtered("a.uid = '1234567890123456789'").is_ok());
    }

    #[test]
    fn quoted_text_the_server_would_retype_is_refused() {
        for c in [
            "a.v <> '5'",
            "a.v > '100'",
            "a.v < '+5'",
            "a.v >= '1e3'",
            "a.v <> 'Nan'",
            "a.v <= 'inf'",
            "a.v = '99999999999999999999'",
            "a.v = 'true'",
            "a.v <> 'false'",
        ] {
            let sent = filtered(c);
            assert!(
                matches!(sent, Err(StudioError::Refused { .. })),
                "{c}: {sent:?}"
            );
        }
        assert!(written("MATCH (a {v: 'true'})-->(b) RETURN a", 5).is_err());
        for c in [
            "a.v = '42'",
            "a.v = '1.1'",
            "a.v = 'Nan'",
            "a.v = 'True'",
            "a.v <> ' 5'",
            "a.v <> '5a'",
            "a.v > '2026-01-01'",
        ] {
            assert!(filtered(c).is_ok(), "{c}");
        }
    }

    #[test]
    fn the_id_field_is_the_nodes_identity() {
        let m = written(
            "MATCH (a {_id: '007'})-->(b) WHERE b._id <> 'true' RETURN a",
            5,
        )
        .expect("an identity is text: nothing is read as another type");
        assert!(
            m.sql.contains("WHERE id(n0) = $2 AND id(n1) <> $3 RETURN"),
            "{}",
            m.sql
        );
    }

    #[test]
    fn a_variable_used_twice_is_one_node() {
        let m = written("MATCH (a)-->()-->(a) RETURN a", 5).expect("writes");
        assert!(
            m.sql
                .starts_with("MATCH (n0)-[e0]->(n1)-[e1]->(n0) IN $1 RETURN n0, n1, e0")
        );
        assert_eq!(m.hops[1].right, "n0");
    }

    #[test]
    fn no_limit_reads_more_than_the_ceiling() {
        let cap = |text: &str, limit| written(text, limit).expect("writes").cap;
        assert_eq!(cap("MATCH (a)-->(b) RETURN a", 50), 50);
        assert_eq!(cap("MATCH (a)-->(b) RETURN a LIMIT 9", 50), 9);
        assert_eq!(cap("MATCH (a)-->(b) RETURN a LIMIT 900000", 50), 50);
        assert_eq!(
            cap("MATCH (a)-->(b) RETURN a LIMIT 900000", usize::MAX),
            MAX_MATCHES
        );
    }

    #[test]
    fn a_pattern_the_server_loses_matches_of_is_unsupported() {
        for p in [
            "(a)-->(b)-->(c)-->(d)",
            "(a:L)-->(b)-->(c)",
            "(a)-->(b)<--(c:L)",
            "(a:L)-->(b:L)",
            "(a)-->(b:L)-->(c:L)",
        ] {
            let sent = written(&format!("MATCH {p} RETURN a"), 5);
            assert!(
                matches!(sent, Err(StudioError::Unsupported { .. })),
                "{p}: {sent:?}"
            );
        }
        for p in [
            "(a:L)-->(b)",
            "(a)<--(b:L)",
            "(a)-->(b:L)<--(c)",
            "(a:L)-->(b)-->(a)",
        ] {
            assert!(written(&format!("MATCH {p} RETURN a"), 5).is_ok(), "{p}");
        }
    }

    #[test]
    fn what_the_server_cannot_draw_is_unsupported() {
        for text in [
            "MATCH (a) RETURN a",
            "MATCH (a)-[:R*1..3]->(b) RETURN a",
            "MATCH (a)-[*2]->(b) RETURN a",
            "MATCH (a)-->(a) RETURN a",
            "MATCH (a)-->(b)<--(b) RETURN a",
        ] {
            assert!(
                matches!(written(text, 5), Err(StudioError::Unsupported { .. })),
                "{text}"
            );
        }
        assert!(written("MATCH (a)-[:R*1]->(b) RETURN a", 5).is_ok());
    }
}
