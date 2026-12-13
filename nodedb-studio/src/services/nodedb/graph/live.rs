//! Every graph read on a live NodeDB 0.7.0 server. Each test drops and seeds
//! its own collection.

use nodedb_client::NodeDb;
use nodedb_types::Value;

use crate::models::graph::GraphResult;
use crate::services::error::StudioError;
use crate::services::graph_data::GraphData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::live;

/// Five people and eight edges. `dave` is only an edge's end: no record.
async fn people(svc: &NodeDbConnectionService, name: &str) {
    let mut statements = vec![
        format!("DROP COLLECTION IF EXISTS {name}"),
        format!("CREATE COLLECTION {name}"),
    ];
    for (id, fields) in [
        ("alice", "'Alice', 30, true"),
        ("bob", "'Bob', 41, true"),
        ("carol", "'O''Neil', 28, false"),
        ("acme", "'Acme', 12, true"),
    ] {
        statements.push(format!(
            "INSERT INTO {name} (id, name, age, active) VALUES ('{id}', {fields})"
        ));
    }
    for (from, to, label, rest) in [
        ("alice", "bob", "KNOWS", r#"PROPERTIES '{"since": 2020}'"#),
        (
            "alice",
            "bob",
            "KNOWS",
            r#"ID 'second' PROPERTIES '{"since": 2023}'"#,
        ),
        ("alice", "acme", "WORKS_AT", ""),
        ("bob", "carol", "KNOWS", ""),
        ("carol", "acme", "WORKS_AT", ""),
        ("carol", "dave", "KNOWS", ""),
        ("dave", "alice", "KNOWS", ""),
        ("o''neil|x/y", "bob", "KNOWS", ""),
    ] {
        statements.push(format!(
            "GRAPH INSERT EDGE IN '{name}' FROM '{from}' TO '{to}' TYPE '{label}' {rest}"
        ));
    }
    let c = svc.client(None).expect("a client");
    for sql in statements {
        c.query(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn edges(g: &GraphResult) -> Vec<&str> {
    let mut ids: Vec<_> = g.edges.iter().map(|e| e.id.as_str()).collect();
    ids.sort_unstable();
    ids
}

fn nodes(g: &GraphResult) -> Vec<&str> {
    let mut ids: Vec<_> = g.nodes.iter().map(|n| n.id()).collect();
    ids.sort_unstable();
    ids
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_lists_the_graphs_with_their_labels() {
    let svc = live().await;
    let name = "studio_probe_g_list";
    people(&svc, name).await;
    let all = svc.graph_bindings().await.expect("lists");
    let g = all.iter().find(|b| b.name == name).expect("is listed");
    assert_eq!((g.nodes, g.edges), (6, 8));
    assert_eq!(g.relations, ["KNOWS", "WORKS_AT"]);
    assert_eq!(g.kinds, None);
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_cypher_draws_exactly_the_matches() {
    let svc = live().await;
    let name = "studio_probe_g_match";
    people(&svc, name).await;
    let run = async |text: &str, limit| {
        svc.run_cypher(name, text, limit)
            .await
            .unwrap_or_else(|e| panic!("{text}: {e}"))
    };

    let all = run("MATCH (a)-->(b) RETURN a, b", 50).await;
    assert_eq!(
        (all.nodes.len(), all.edges.len(), all.truncated),
        (6, 8, false)
    );
    let cut = run("MATCH (a)-->(b) RETURN a, b LIMIT 3", 50).await;
    assert_eq!((cut.edges.len(), cut.truncated), (3, true));

    let knows = ["alice|KNOWS|bob", "alice|KNOWS|bob#second"];
    for (text, want) in [
        (
            "MATCH (a {name: 'Alice'})-[:KNOWS]->(b) RETURN a",
            &knows[..],
        ),
        // The same edges, read from the other end, keep their direction.
        ("MATCH (b)<-[:KNOWS]-(a {name: 'Alice'}) RETURN a", &knows),
        (
            "MATCH (a)-[:KNOWS]->(b) WHERE a.id = 'alice' RETURN a",
            &knows,
        ),
        (
            "MATCH (a)-->(b) WHERE a.name = \"O'Neil\" RETURN a",
            &["carol|KNOWS|dave", "carol|WORKS_AT|acme"],
        ),
        (
            "MATCH (a)-->(b) WHERE a.active = false RETURN a",
            &["carol|KNOWS|dave", "carol|WORKS_AT|acme"],
        ),
        (
            "MATCH (a)-->(b) WHERE a.age > 40 RETURN a",
            &["bob|KNOWS|carol"],
        ),
        (
            "MATCH (a)-[:KNOWS]->(b)-[:WORKS_AT]->(c) WHERE a.age > 40 RETURN a",
            &["bob|KNOWS|carol", "carol|WORKS_AT|acme"],
        ),
        ("MATCH (a)-[:knows]->(b) RETURN a", &[]),
        // Typed text is a value, never a part of the statement.
        (
            "MATCH (a)-->(b) WHERE a.name = \"Bob' OR n0.name <> 'x\" RETURN a",
            &[],
        ),
    ] {
        assert_eq!(edges(&run(text, 50).await), want, "{text}");
    }
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_expand_reads_neighbors_both_ways() {
    let svc = live().await;
    let name = "studio_probe_g_expand";
    people(&svc, name).await;
    let at = |id: &str| format!("{name}/{id}");

    let g = svc
        .expand_node(name, &at("alice"), 25)
        .await
        .expect("reads");
    assert_eq!(nodes(&g), ["acme", "alice", "bob", "dave"]);
    assert_eq!(
        edges(&g),
        [
            "alice|KNOWS|bob",
            "alice|KNOWS|bob#second",
            "alice|WORKS_AT|acme",
            "dave|KNOWS|alice"
        ]
    );
    assert!(!g.truncated);
    let since = |id: &str| g.edge(id).expect("read").properties.clone();
    let year = |y| Some(vec![("since".to_string(), Value::Integer(y))]);
    assert_eq!(since("alice|KNOWS|bob"), year(2020));
    assert_eq!(since("alice|KNOWS|bob#second"), year(2023));
    assert_eq!(since("dave|KNOWS|alice"), Some(Vec::new()));

    let few = svc.expand_node(name, &at("alice"), 1).await.expect("reads");
    assert_eq!((few.nodes.len(), few.truncated), (2, true));
    let odd = svc
        .expand_node(name, &at("o'neil|x/y"), 25)
        .await
        .expect("reads");
    assert_eq!(edges(&odd), ["o'neil|x/y|KNOWS|bob"]);
    let gone = svc
        .expand_node(name, &at("nobody"), 25)
        .await
        .expect("reads");
    assert!(gone.edges.is_empty());
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_find_paths_goes_to_the_target() {
    let svc = live().await;
    let name = "studio_probe_g_path";
    people(&svc, name).await;
    let at = |id: &str| format!("{name}/{id}");

    let found = svc
        .find_paths(name, &at("o'neil|x/y"), &at("dave"), 3)
        .await
        .expect("searches");
    assert_eq!(found.paths.len(), 1);
    assert_eq!(
        found.paths[0].nodes,
        [at("o'neil|x/y"), at("bob"), at("carol"), at("dave")]
    );
    assert_eq!(
        found.paths[0].edges,
        [
            "o'neil|x/y|KNOWS|bob",
            "bob|KNOWS|carol",
            "carol|KNOWS|dave"
        ]
    );
    assert_eq!((found.graph.nodes.len(), found.graph.edges.len()), (4, 3));
    // A bare id names the same node.
    let bare = svc.find_paths(name, &at("alice"), "acme", 3).await;
    assert_eq!(
        bare.expect("searches").paths[0].edges,
        ["alice|WORKS_AT|acme"]
    );

    for (from, to, hops) in [
        ("o'neil|x/y", "dave", 2),
        ("acme", "alice", 3),
        ("alice", "nobody", 3),
    ] {
        let none = svc.find_paths(name, &at(from), &at(to), hops).await;
        assert!(none.expect("searches").paths.is_empty(), "{from} to {to}");
    }
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_a_missing_graph_is_an_error_not_an_empty_result() {
    let svc = live().await;
    let name = "studio_probe_g_dropped";
    people(&svc, name).await;
    svc.client(None)
        .expect("a client")
        .query(&format!("DROP COLLECTION {name}"))
        .await
        .expect("drops");
    for graph in [name, "studio_probe_g_never"] {
        let text = "MATCH (a)-->(b) RETURN a";
        let errors = [
            svc.run_cypher(graph, text, 5).await.err(),
            svc.expand_node(graph, "alice", 5).await.err(),
            svc.find_paths(graph, "alice", "bob", 3).await.err(),
        ];
        for e in errors {
            assert!(
                matches!(&e, Some(StudioError::UnknownObject { kind: "graph", id }) if id == graph),
                "{graph}: {e:?}"
            );
        }
    }
    let listed = svc.graph_bindings().await.expect("lists");
    assert!(listed.iter().all(|b| b.name != name));
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_labels_turns_opposite_edges_and_loops() {
    let svc = live().await;
    let name = "studio_probe_g_shapes";
    let c = svc.client(None).expect("a client");
    let mut statements = vec![
        format!("DROP COLLECTION IF EXISTS {name}"),
        format!("CREATE COLLECTION {name}"),
        // A label sits on the node, not on the graph, so the id is this
        // test's own.
        "GRAPH LABEL 'shapes_a' AS 'Person'".to_string(),
    ];
    for (from, label, to) in [
        ("shapes_a", "FOLLOWS", "b"),
        ("b", "BLOCKS", "shapes_a"),
        ("c", "FOLLOWS", "b"),
        ("c", "FOLLOWS", "c"),
    ] {
        statements.push(format!(
            "GRAPH INSERT EDGE IN '{name}' FROM '{from}' TO '{to}' TYPE '{label}'"
        ));
    }
    for sql in statements {
        c.query(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for (pattern, want) in [
        ("(a:Person)-->(b)", &["shapes_a|FOLLOWS|b"][..]),
        // Out, then back in: two edges that meet at `b`.
        (
            "(a)-[:FOLLOWS]->(b)<-[:FOLLOWS]-(c)",
            &["c|FOLLOWS|b", "shapes_a|FOLLOWS|b"],
        ),
        (
            "(a)-->(b:Person)-->(c)",
            &["b|BLOCKS|shapes_a", "shapes_a|FOLLOWS|b"],
        ),
        (
            "(a)-[:FOLLOWS]->(b)-[:BLOCKS]->(a)",
            &["b|BLOCKS|shapes_a", "shapes_a|FOLLOWS|b"],
        ),
        (
            "(a)-->(b)",
            &[
                "b|BLOCKS|shapes_a",
                "c|FOLLOWS|b",
                "c|FOLLOWS|c",
                "shapes_a|FOLLOWS|b",
            ],
        ),
    ] {
        let query = format!("MATCH {pattern} RETURN a");
        let found = svc.run_cypher(name, &query, 50).await;
        let found = found.unwrap_or_else(|e| panic!("{pattern}: {e}"));
        assert_eq!(edges(&found), want, "{pattern}");
    }
    let near = svc.expand_node(name, "c", 25).await.expect("reads");
    assert_eq!(edges(&near), ["c|FOLLOWS|b", "c|FOLLOWS|c"]);
}

/// `v` on three records: a text, a whole number an `f64` rounds, and a
/// boolean. Each has one edge to `end`.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_a_filter_finds_what_was_typed() {
    let svc = live().await;
    let name = "studio_probe_g_filter";
    let c = svc.client(None).expect("a client");
    for sql in [
        format!("DROP COLLECTION IF EXISTS {name}"),
        format!("CREATE COLLECTION {name}"),
        format!("INSERT INTO {name} (id, v) VALUES ('text', '42')"),
        format!("INSERT INTO {name} (id, v) VALUES ('big', 1234567890123456789)"),
        format!("INSERT INTO {name} (id, v) VALUES ('007', true)"),
        format!("GRAPH INSERT EDGE IN '{name}' FROM 'text' TO 'end' TYPE 'R'"),
        format!("GRAPH INSERT EDGE IN '{name}' FROM 'big' TO 'end' TYPE 'R'"),
        format!("GRAPH INSERT EDGE IN '{name}' FROM '007' TO 'end' TYPE 'R'"),
        format!("GRAPH INSERT EDGE IN '{name}' FROM 'end' TO '7' TYPE 'R'"),
    ] {
        c.query(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for (filter, want) in [
        ("a.v = '42'", &["text|R|end"][..]),
        ("a.v = 42", &["text|R|end"]),
        ("a.v = '1234567890123456789'", &["big|R|end"]),
        ("a.v = true", &["007|R|end"]),
        // `end` is only an edge's end: it has no record.
        ("a._id = 'text'", &["text|R|end"]),
        ("a._id = 'end'", &["end|R|7"]),
        ("a._id = '007'", &["007|R|end"]),
        ("b._id = '7'", &["end|R|7"]),
        ("a._id = '7'", &[]),
    ] {
        let query = format!("MATCH (a)-->(b) WHERE {filter} RETURN a");
        let found = svc.run_cypher(name, &query, 50).await;
        let found = found.unwrap_or_else(|e| panic!("{filter}: {e}"));
        assert_eq!(edges(&found), want, "{filter}");
    }
}

/// The client writes a bound value into the statement as a literal, so the
/// server's parser still reads it. A record that holds each text proves the
/// parser takes it whole: the query finds that record and no other.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_graph_typed_text_is_only_a_value() {
    let svc = live().await;
    let name = "studio_probe_g_text";
    let texts = [
        "x' OR n0.name <> 'y",
        "x RETURN n0 LIMIT 1",
        "x AND n0.name = 'y' OR true",
        "x WHERE n0.age > 0",
        "a TO 'b' MAX_DEPTH 1",
        "a DEPTH 5 DIRECTION in",
        "x) IN 'other' -- ; DROP COLLECTION studio_probe_g_text",
        "(a)-[e]->(b)",
        "$1 $2",
        "back\\slash \"quoted\" /* c */",
    ];
    let c = svc.client(None).expect("a client");
    for sql in [
        format!("DROP COLLECTION IF EXISTS {name}"),
        format!("CREATE COLLECTION {name}"),
        format!("INSERT INTO {name} (id, name) VALUES ('plain', 'plain')"),
        format!("GRAPH INSERT EDGE IN '{name}' FROM 'plain' TO 'end' TYPE 'KNOWS'"),
    ] {
        c.query(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    for text in texts {
        let value = Value::String(text.into());
        c.execute_sql(
            &format!("INSERT INTO {name} (id, name) VALUES ($1, $1)"),
            std::slice::from_ref(&value),
        )
        .await
        .unwrap_or_else(|e| panic!("insert {text}: {e}"));
        c.execute_sql(
            &format!("GRAPH INSERT EDGE IN '{name}' FROM $1 TO 'end' TYPE 'KNOWS'"),
            std::slice::from_ref(&value),
        )
        .await
        .unwrap_or_else(|e| panic!("edge {text}: {e}"));
    }
    let mut wrong = Vec::new();
    for text in texts {
        let want = [format!("{text}|KNOWS|end")];
        let literal = crate::models::graph::cypher::Literal::Str(text.into());
        let query = format!("MATCH (a)-->(b) WHERE a.name = {literal} RETURN a");
        let matched = svc.run_cypher(name, &query, 50).await;
        if !matches!(&matched, Ok(g) if edges(g) == want) {
            wrong.push(format!(
                "cypher {text}: {:?}",
                matched.map(|g| edges(&g).join(" ; "))
            ));
        }
        let near = svc.expand_node(name, text, 50).await;
        if !matches!(&near, Ok(g) if edges(g) == want) {
            wrong.push(format!(
                "expand {text}: {:?}",
                near.map(|g| edges(&g).join(" ; "))
            ));
        }
        let path = svc.find_paths(name, text, "end", 3).await;
        if !matches!(&path, Ok(p) if p.paths.len() == 1 && p.paths[0].edges == want) {
            wrong.push(format!("path {text}: {:?}", path.map(|p| p.paths)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
