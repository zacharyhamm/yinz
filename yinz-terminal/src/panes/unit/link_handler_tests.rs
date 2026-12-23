use super::*;

#[test]
fn dispatch_osc8_link_start() {
    let mut link_handler = LinkHandler::default();
    let link_params = "id=test";
    let uri = "http://test.com";
    let params = vec!["8".as_bytes(), link_params.as_bytes(), uri.as_bytes()];

    let anchor = link_handler.dispatch_osc8(&params);

    match anchor {
        Some(LinkAnchor::Start(link_id)) => {
            let link = link_handler
                .links
                .get(link_id as usize)
                .expect("link was not some");
            assert_eq!(link.id, Some("test".to_string()));
            assert_eq!(link.uri, uri);
        },
        _ => panic!("pending link handler was not start"),
    }

    let expected = format!("\u{1b}]8;id=test;http://test.com{}", TERMINATOR);
    assert_eq!(link_handler.output_osc8(anchor).unwrap(), expected);
}

#[test]
fn dispatch_osc8_link_end() {
    let mut link_handler = LinkHandler::default();
    let params: Vec<&[_]> = vec![b"8", b"", b""];

    let anchor = link_handler.dispatch_osc8(&params);

    assert_eq!(anchor, Some(LinkAnchor::End));

    let expected = format!("\u{1b}]8;;{}", TERMINATOR);
    assert_eq!(link_handler.output_osc8(anchor).unwrap(), expected);
}

#[test]
fn return_none_on_missing_link_id() {
    let link_handler = LinkHandler::default();
    let anchor = LinkAnchor::Start(100);
    assert_eq!(link_handler.output_osc8(Some(anchor)), None);
}

#[test]
fn link_count_is_bounded_without_replacing_existing_targets() {
    let mut handler = LinkHandler::new();
    let first = handler.link_to_detected_url("https://first.example".into());
    let expected = handler.output_osc8(Some(first));

    for index in 1..=MAX_LINKS + 1 {
        let anchor = if index % 2 == 0 {
            handler
                .dispatch_osc8(&[
                    b"8",
                    b"",
                    format!("https://explicit.example/{index}").as_bytes(),
                ])
                .unwrap()
        } else {
            handler.link_to_detected_url(format!("https://detected.example/{index}"))
        };
        let expected_anchor = if index < MAX_LINKS {
            LinkAnchor::Start(index as u32)
        } else {
            LinkAnchor::End
        };
        assert_eq!(anchor, expected_anchor);
    }

    assert_eq!(handler.output_osc8(Some(first)), expected);
    assert_eq!(handler.links.len(), MAX_LINKS);
}

#[test]
fn link_bytes_are_bounded_without_replacing_existing_targets() {
    // Both the OSC id and URI consume the same budget.
    let long = "x".repeat(1024);
    for (id_padding, uri_padding) in [("", long.as_str()), (long.as_str(), "")] {
        let mut handler = LinkHandler::new();
        let first = handler.link_to_detected_url("https://first.example".into());
        let expected = handler.output_osc8(Some(first));
        for index in 0..20_000 {
            let params = format!("id={index}{id_padding}");
            let uri = format!("x{uri_padding}");
            handler.dispatch_osc8(&[b"8", params.as_bytes(), uri.as_bytes()]);
        }
        let stored = handler.links.len();
        assert!(
            stored < MAX_LINKS,
            "the byte budget must apply before the count cap"
        );
        assert!(handler.link_bytes <= MAX_LINK_BYTES);
        assert_eq!(
            handler.link_to_detected_url("x".repeat(1024)),
            LinkAnchor::End
        );
        assert_eq!(handler.links.len(), stored);
        assert_eq!(handler.output_osc8(Some(first)), expected);
    }
}

mod props {
    use super::*;
    use hegel::generators::{self, Generator};

    /// Generalizes `dispatch_osc8_link_start`, which round-tripped one
    /// hardcoded id and uri. Anything a program emits must come back out
    /// byte-identical, or hyperlinks break for that program.
    #[hegel::test]
    fn a_dispatched_link_is_re_emitted_verbatim(tc: hegel::TestCase) {
        // OSC payloads are delimited by `;` and `:`, and the terminator
        // ends the sequence - a uri containing them is a different test.
        let uri = tc
            .draw(generators::text().min_size(1))
            .replace(['\u{1b}', ';', ':'], "");
        let id = tc
            .draw(generators::text())
            .replace(['\u{1b}', ';', ':'], "");
        tc.assume(!uri.is_empty());

        let mut link_handler = LinkHandler::default();
        let params = vec![
            "8".as_bytes(),
            format!("id={}", id).into_bytes().leak() as &[u8],
            uri.as_bytes(),
        ];
        let anchor = link_handler.dispatch_osc8(&params);

        let Some(LinkAnchor::Start(index)) = anchor else {
            panic!(
                "dispatching uri {:?} did not start a link: {:?}",
                uri, anchor
            );
        };
        let stored = link_handler
            .links
            .get(index as usize)
            .expect("link was not stored");
        assert_eq!(
            stored.uri, uri,
            "stored uri differs from the dispatched one"
        );
        assert_eq!(stored.id.as_deref(), Some(id.as_str()), "stored id differs");

        let expected = format!("\u{1b}]8;id={};{}{}", id, uri, TERMINATOR);
        assert_eq!(
            link_handler.output_osc8(anchor),
            Some(expected),
            "re-emitting the link for uri {:?} id {:?} changed it",
            uri,
            id
        );
    }

    /// Two different links must never collide on one index, or the second overwrites
    /// the first and every cell anchored to it re-points. The same link sent again
    /// must reuse its index, or repaints fill the table.
    #[hegel::test]
    fn every_different_link_gets_its_own_index(tc: hegel::TestCase) {
        let uris = tc.draw(
            generators::vecs(
                generators::text()
                    .min_size(1)
                    .max_size(20)
                    .map(|s| s.replace(['\u{1b}', ';', ':'], "")),
            )
            .min_size(1)
            .max_size(30),
        );
        let mut link_handler = LinkHandler::default();
        let mut indices = std::collections::HashMap::new();
        for uri in &uris {
            if uri.is_empty() {
                continue;
            }
            if let Some(LinkAnchor::Start(index)) =
                link_handler.dispatch_osc8(&["8".as_bytes(), b"", uri.as_bytes()])
            {
                assert_eq!(*indices.entry(uri).or_insert(index), index);
                assert_eq!(&link_handler.links()[index as usize].uri, uri);
            }
        }
        assert_eq!(link_handler.links().len(), indices.len());
    }

    /// OSC payloads come straight off the pty. `dispatch_osc8` indexes
    /// `params[1]` and `params[2]` without checking the length, so a short
    /// or malformed OSC 8 is a robustness question, not a formatting one.
    #[hegel::test]
    fn dispatching_arbitrary_osc_params_never_panics(tc: hegel::TestCase) {
        let params: Vec<Vec<u8>> = tc.draw(generators::vecs(generators::binary()).max_size(5));
        let borrowed: Vec<&[u8]> = params.iter().map(|p| p.as_slice()).collect();
        let mut link_handler = LinkHandler::default();
        let anchor = link_handler.dispatch_osc8(&borrowed);
        // Whatever it decides, re-emitting must not panic either.
        let _ = link_handler.output_osc8(anchor);
    }
}

#[test]
fn identity_includes_only_program_supplied_ids() {
    let mut link_handler = LinkHandler::default();
    let first = link_handler.dispatch_osc8(&[b"8", b"id=a", b"https://same.example"]);
    let second = link_handler.dispatch_osc8(&[b"8", b"id=b", b"https://same.example"]);
    let plain = link_handler.dispatch_osc8(&[b"8", b"", b"https://same.example"]);
    let detected = Some(link_handler.link_to_detected_url("https://same.example".into()));
    let identity = |anchor| link_handler.identity(anchor).unwrap();
    assert_eq!(
        identity(first),
        LinkIdentity {
            id: Some("a"),
            uri: "https://same.example"
        }
    );
    assert_ne!(identity(first), identity(second));
    assert_eq!(
        identity(plain),
        identity(detected),
        "synthetic ids are ignored"
    );
    assert_eq!(identity(plain).id, None);
    assert_eq!(link_handler.identity(Some(LinkAnchor::End)), None);
}

#[test]
fn older_migrated_links_read_as_uri_keyed() {
    let table: LinkHandler = serde_json::from_value(serde_json::json!({
        "links": [{"id": "7", "uri": "https://old.example"}],
        "link_bytes": 0,
    }))
    .unwrap();
    assert_eq!(
        table.identity(Some(LinkAnchor::Start(0))),
        Some(LinkIdentity {
            id: None,
            uri: "https://old.example"
        })
    );
}

#[test]
fn repainting_the_same_links_does_not_use_up_the_table() {
    let mut handler = LinkHandler::new();
    for _ in 0..MAX_LINKS * 2 {
        let plain = handler.dispatch_osc8(&[b"8", b"", b"https://a.example"]);
        let with_id = handler.dispatch_osc8(&[b"8", b"id=1", b"https://a.example"]);
        let detected = handler.link_to_detected_url("https://a.example".into());
        assert_eq!(plain, Some(LinkAnchor::Start(0)));
        assert_eq!(with_id, Some(LinkAnchor::Start(1)));
        assert_eq!(detected, LinkAnchor::Start(2));
    }
    assert_eq!(handler.links().len(), 3);
    assert!([false, false, true]
        .into_iter()
        .enumerate()
        .all(|(index, detected)| handler.is_detected(index as u32) == detected));
}

#[test]
fn a_full_table_still_links_urls_that_replace_others() {
    let mut handler = LinkHandler::new();
    let mut pane = DetectedLinks::default();
    let mut shown = HashSet::new();
    // Every URL replaces the last one on the screen, and together they exceed both limits.
    let padding = "x".repeat(1000);
    for number in 0..MAX_LINKS + 10 {
        let url = format!("https://a.example/{number}/{padding}");
        pane.start_render();
        let anchor = handler.link_to_url_in_pane(url.clone(), &mut pane, || shown.clone());
        let LinkAnchor::Start(index) = anchor else {
            panic!("{number} is not linked");
        };
        assert_eq!(handler.uri(Some(anchor)), Some(url.as_str()));
        shown = [index].into();
    }
    assert_eq!(handler.links().len(), 2);
    let bytes: usize = handler
        .links()
        .iter()
        .map(|link| link.uri.capacity() + link.id.as_ref().map_or(0, String::capacity))
        .sum();
    assert_eq!(handler.link_bytes, bytes);
}

#[test]
fn links_of_a_program_or_another_pane_are_never_reused() {
    let mut handler = LinkHandler::new();
    let (mut pane, mut other) = (DetectedLinks::default(), DetectedLinks::default());
    let detect = |handler: &mut LinkHandler, pane: &mut DetectedLinks, url: &str| {
        pane.start_render();
        handler.link_to_url_in_pane(url.into(), pane, HashSet::new)
    };
    let set = handler.dispatch_osc8(&[b"8", b"id=0", b"https://set.example"]);
    let both = detect(&mut handler, &mut pane, "https://both.example");
    assert_eq!(
        detect(&mut handler, &mut other, "https://both.example"),
        both
    );
    for number in 0..5 {
        for pane in [&mut pane, &mut other] {
            detect(&mut handler, pane, &format!("https://a.example/{number}"));
        }
    }
    assert_eq!(handler.uri(set), Some("https://set.example"));
    assert_eq!(handler.uri(Some(both)), Some("https://both.example"));
    // Nor are those a migrated session refers to.
    let mut merged = LinkHandler::new();
    let mut pane = DetectedLinks::default();
    let own = detect(&mut merged, &mut pane, "https://both.example");
    merged.merge_migration(&handler).unwrap();
    detect(&mut merged, &mut pane, "https://c.example");
    assert_eq!(merged.uri(Some(own)), Some("https://both.example"));
}

#[test]
fn an_osc8_target_keeps_its_semicolons() {
    let mut handler = LinkHandler::new();
    let anchor = handler.dispatch_osc8(&[b"8", b"", b"https://a.example/b", b"c=1", b"", b"d"]);
    assert_eq!(handler.uri(anchor), Some("https://a.example/b;c=1;;d"));
}
