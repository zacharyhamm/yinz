use super::*;

#[test]
fn search_finds_a_row_by_its_text() {
    let (store, _dir) = defined();
    put(&store, "yinz", "fixing a rebase conflict", 1);
    put(&store, "yinz", "writing the changelog", 2);
    let rows = store
        .fetch(NS, &FetchRequest::entity("agent").search("rebase"))
        .unwrap();
    assert_eq!(texts(&rows, "summary"), vec!["fixing a rebase conflict"]);
}

#[test]
fn the_full_text_index_follows_updates_and_deletes() {
    let (store, _dir) = defined();
    store
        .apply(
            NS,
            &[Mutation::put("agent")
                .uid("a1")
                .set("summary", "a rebase conflict")
                .build()],
        )
        .unwrap();
    let search = |q: &str| {
        store
            .fetch(NS, &FetchRequest::entity("agent").search(q))
            .unwrap()
            .len()
    };
    assert_eq!(search("rebase"), 1);

    // an update has to remove the old terms as well as add the new ones
    store
        .apply(
            NS,
            &[Mutation::update("agent", Pred::eq("uid", "a1"))
                .set("summary", "a merge commit")
                .build()],
        )
        .unwrap();
    assert_eq!(search("rebase"), 0);
    assert_eq!(search("merge"), 1);

    store
        .apply(NS, &[Mutation::delete("agent", Pred::eq("uid", "a1"))])
        .unwrap();
    assert_eq!(search("merge"), 0);
}

#[test]
fn search_combines_with_a_filter() {
    let (store, _dir) = defined();
    put(&store, "yinz", "a rebase conflict", 1);
    put(&store, "other", "a rebase conflict", 2);
    let rows = store
        .fetch(
            NS,
            &FetchRequest::entity("agent")
                .search("rebase")
                .filter(Pred::eq("project", "yinz")),
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(texts(&rows, "project"), vec!["yinz"]);
}

#[test]
fn searching_an_entity_with_nothing_searchable_says_so() {
    let (store, _dir) = store();
    let def = EntityDef::new("plain", 1).attr(AttrDef::text("name"));
    store.define_entity(NS, OWNER, &def, false).unwrap();
    let err = store
        .fetch(NS, &FetchRequest::entity("plain").search("x"))
        .unwrap_err();
    assert_err!(err, DataError::InvalidQuery(_));
}

#[test]
fn search_handles_punctuation_quotes_and_nuls() {
    let (store, _dir) = defined();
    put(&store, "yinz", "fixing a rebase conflict", 1);
    for query in ["rebase:conflict", "rebase \"conflict", "reb\0ase conflict"] {
        let request = FetchRequest::entity("agent").search(query);
        let rows = store.fetch(NS, &request).unwrap();
        assert_eq!(
            texts(&rows, "summary"),
            vec!["fixing a rebase conflict"],
            "{query:?}"
        );
        assert_eq!(store.count(NS, &request).unwrap(), 1, "{query:?}");
    }
}

#[test]
fn id_sorted_search_streams_the_full_text_index_before_limiting() {
    use crate::plugin_data_store::query::build_fetch_sql;
    use crate::plugin_data_store::schema::EntitySchema;
    use crate::plugin_data_store::sqlite::dialect::SQLITE;
    let (store, dir) = defined();
    put(&store, "one", "shared", 1);
    put(&store, "two", "other", 2);
    put(&store, "three", "shared", 3);
    let conn = rusqlite::Connection::open(dir.path().join("plugin-data.db")).unwrap();
    let schema = EntitySchema {
        row_id: conn
            .query_row(
                "SELECT id FROM store_entities WHERE entity='agent'",
                [],
                |row| row.get(0),
            )
            .unwrap(),
        def: agent_def(),
        owner_plugin: OWNER.into(),
    };
    for (direction, project) in [(SortDir::Desc, "three"), (SortDir::Asc, "one")] {
        let query = FetchRequest::entity("agent")
            .search("shared")
            .sort_by("id", direction)
            .limit(1);
        let rows = store.fetch(NS, &query).unwrap();
        assert_eq!(texts(&rows, "project"), vec![project]);
        assert!(rows.truncated);
        let fetch = build_fetch_sql(&SQLITE, &schema, &query, Some("shared")).unwrap();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", fetch.sql))
            .unwrap()
            .query_map(("shared", 2, 0), |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            !plan.iter().any(|line| line.contains("TEMP B-TREE")),
            "{plan:?}"
        );
    }
}
