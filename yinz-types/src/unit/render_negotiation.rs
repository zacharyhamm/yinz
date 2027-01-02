use super::*;

#[test]
fn render_negotiation_intersects_versions_features_and_media() {
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & (SHIFTS | SCROLL), SHIFTS | SCROLL);
    offer.features |= 0x8000;
    offer.versions = vec![3, 2, 3, 4, 5];
    let selected = offer.select(None).unwrap();
    assert_eq!(
        selected,
        Agreement {
            features: LEGACY
                | SHIFTS
                | SCROLL
                | DISPLAY_CUTOUT
                | DISPLAY_CUTOUT_ROWS
                | POINTER_LEAVE
                | WINDOW_VISIBILITY
                | WHEEL_LINES,
            media: INLINE | CHUNKED,
            ..Agreement::default()
        }
    );
    assert!(offer.accepts(&selected, None));
    // A server from before display cutouts leaves the feature out, and the reader accepts
    // that, so a native window never sends it a cutout.
    let older = offer
        .intersect(&[4], PRODUCED & !DISPLAY_CUTOUT, None, true)
        .unwrap();
    assert_eq!(older.features & DISPLAY_CUTOUT, 0);
    assert!(offer.accepts(&older, None));
    // One that knows only one-row cutouts still gets them.
    let one_row = offer
        .intersect(&[4], PRODUCED & !DISPLAY_CUTOUT_ROWS, None, true)
        .unwrap();
    assert_eq!(
        one_row.features & (DISPLAY_CUTOUT | DISPLAY_CUTOUT_ROWS),
        DISPLAY_CUTOUT
    );
    assert!(offer.accepts(&one_row, None));
    // One that does not know that the pointer left is never told.
    let no_leave = offer
        .intersect(&[4], READABLE & !POINTER_LEAVE, None, true)
        .unwrap();
    assert_eq!(no_leave.features & POINTER_LEAVE, 0);
    assert!(offer.accepts(&no_leave, None));
    // One that cannot decode the state of the window is never sent it.
    let no_visibility = offer
        .intersect(&[4], READABLE & !WINDOW_VISIBILITY, None, true)
        .unwrap();
    assert_eq!(no_visibility.features & WINDOW_VISIBILITY, 0);
    assert!(offer.accepts(&no_visibility, None));
    // Tall tabs need pane grids, which say where the groups are.
    let tall = |features| {
        let mut offer = offer.clone();
        offer.features |= features;
        let selected = offer.select(None).unwrap();
        assert!(offer.accepts(&selected, None));
        selected.features & TALL_TABS
    };
    assert_eq!(tall(TALL_TABS), 0);
    assert_eq!(tall(TALL_TABS | PANE_GRIDS), TALL_TABS);
    assert_eq!(tall(PANE_GRIDS), 0);
    let synthetic = offer
        .intersect(&[2, 3], SHIFTS | SCROLL | GEOMETRY, None, true)
        .unwrap();
    assert_eq!(
        (synthetic.version, synthetic.features),
        (3, SHIFTS | SCROLL | GEOMETRY)
    );
    assert_eq!(
        offer
            .intersect(&[2], GEOMETRY | SCROLL, None, true)
            .unwrap()
            .features,
        GEOMETRY
    );
    for (producer, reader, media) in [
        (PRODUCED & !GEOMETRY, READABLE, INLINE),
        (PRODUCED, READABLE & !GEOMETRY, INLINE),
        (PRODUCED, READABLE, SHARED),
        (PRODUCED, READABLE, CHUNKED),
        (PRODUCED, READABLE, 0),
    ] {
        offer.features = reader;
        offer.media = media | CHUNKED;
        let a = offer.intersect(&[4], producer, None, true).unwrap();
        assert_eq!(a.features & (KITTY | SIXEL), 0);
        assert_eq!(a.media, 0);
        assert!(offer.accepts(&a, None));
        assert!(!offer.accepts(
            &Agreement {
                features: a.features | KITTY,
                ..a
            },
            None
        ));
    }
    for versions in [vec![], vec![2, 3, 9]] {
        offer.versions = versions;
        let err = offer.select(None).unwrap_err();
        assert!(err.contains(&format!("offered {:?}, writable [4]", offer.versions)));
    }
}

#[test]
fn render_negotiation_bounds_the_offered_versions_in_a_rejection() {
    let mut offer = Offer::reader(None);
    offer.versions = vec![u32::MAX; 100_000];
    let reason = offer.select(None).unwrap_err();
    assert_eq!(reason.matches("4294967295").count(), 8);
    assert!(reason.contains("(+99992 more), writable [4]"));
    offer.versions.push(4);
    assert_eq!(offer.select(None).unwrap().version, 4);
}

#[test]
fn render_negotiation_shared_requires_the_exact_offered_challenge_response() {
    let offer = Offer::reader(Some(MediaProof {
        root: "/tmp".into(),
        basename: "probe".into(),
        challenge: vec![1; 16],
    }));
    let response = vec![2; 16];
    let shared = offer.select(Some(response.clone())).unwrap();
    assert_eq!(shared.media, INLINE | SHARED | CHUNKED);
    assert!(offer.accepts(&shared, Some(&response)));
    assert!(!offer.accepts(&shared, Some(&[3; 16])));
    assert!(!offer.accepts(&shared, None));
    assert!(!Offer::reader(None).accepts(&shared, Some(&response)));
    let portable = offer.select(None).unwrap();
    assert_eq!(portable.media, INLINE | CHUNKED);
    assert!(offer.accepts(&portable, Some(&response)));
    assert!(!offer.accepts(
        &Agreement {
            proof_response: response.clone(),
            ..portable
        },
        Some(&response)
    ));
}

#[test]
fn render_negotiation_chunked_follows_kitty_and_the_offer() {
    let forwarded = Offer::reader(None);
    assert_eq!(forwarded.media, INLINE | CHUNKED);
    let selected = forwarded.select(None).unwrap();
    assert_eq!(selected.media, INLINE | CHUNKED);
    assert!(forwarded.accepts(&selected, None));
    // Text-only masking drops Kitty, and with it every media bit.
    let mut text = Offer::reader(None);
    text.features = 0;
    assert_eq!(text.select(None).unwrap().media, 0);
    // Sixel alone carries inline media but never chunks.
    let mut sixel = Offer::reader(None);
    sixel.features &= !KITTY;
    let a = sixel.select(None).unwrap();
    assert_eq!(a.media, INLINE);
    assert!(sixel.accepts(&a, None));
    assert!(!sixel.accepts(
        &Agreement {
            media: INLINE | CHUNKED,
            ..a
        },
        None
    ));
    // A reader from before chunking never offers bit 4, so it is never selected.
    let mut old = Offer::reader(None);
    old.media = INLINE;
    let a = old.select(None).unwrap();
    assert_eq!(a.media, INLINE);
    assert!(!old.accepts(
        &Agreement {
            media: INLINE | CHUNKED,
            ..a
        },
        None
    ));
}

#[test]
fn render_negotiation_new_reader_accepts_an_older_server_agreement() {
    // Exactly what a server from before chunking selects for each offer.
    let older = Agreement {
        version: 4,
        features: LEGACY,
        media: INLINE,
        proof_response: Vec::new(),
    };
    let forwarded = Offer::reader(None);
    assert!(forwarded.accepts(&older, None));
    let local = Offer::reader(Some(MediaProof {
        root: "/tmp".into(),
        basename: "probe".into(),
        challenge: vec![1; 16],
    }));
    let response = vec![2; 16];
    let older_shared = Agreement {
        media: INLINE | SHARED,
        proof_response: response.clone(),
        ..older.clone()
    };
    assert!(local.accepts(&older_shared, Some(&response)));
    assert!(!local.accepts(&older_shared, Some(&[3; 16])));
    // This build's own selections are accepted too.
    let own = forwarded.select(None).unwrap();
    assert_eq!(own.media, INLINE | CHUNKED);
    assert!(forwarded.accepts(&own, None));
    // Chunks without Kitty are refused, and so is an unoffered chunked bit.
    let mut no_kitty = Offer::reader(None);
    no_kitty.features &= !KITTY;
    assert!(!no_kitty.accepts(
        &Agreement {
            features: LEGACY & !KITTY,
            media: INLINE | CHUNKED,
            ..older.clone()
        },
        None
    ));
    let mut unoffered = Offer::reader(None);
    unoffered.media &= !CHUNKED;
    assert!(!unoffered.accepts(&own, None));
}

#[test]
fn render_negotiation_selects_shifts_and_scroll_for_a_full_offer() {
    let offer = Offer::reader(None);
    let selected = offer.select(None).unwrap();
    assert_eq!(selected.features & (SHIFTS | SCROLL), SHIFTS | SCROLL);
    assert!(offer.accepts(&selected, None));
    // Scroll metadata needs geometry indices and wire version 3.
    let mut v2 = Offer::reader(None);
    v2.versions = vec![2];
    let a = v2.intersect(&[2], PRODUCED, None, true).unwrap();
    assert_eq!(a.features & (SHIFTS | SCROLL), SHIFTS);
    assert!(v2.accepts(&a, None));
    let mut no_geometry = Offer::reader(None);
    no_geometry.features &= !GEOMETRY;
    let a = no_geometry.select(None).unwrap();
    assert_eq!(a.features & (SHIFTS | SCROLL), SHIFTS);
    assert!(no_geometry.accepts(&a, None));
    // An older reader that never offered either gets neither.
    let mut older = Offer::reader(None);
    older.features = LEGACY;
    let a = older.select(None).unwrap();
    assert_eq!(a.features & (SHIFTS | SCROLL), 0);
    assert!(older.accepts(&a, None));
    // A reader that offered shifts but not scroll keeps shifts only, and refuses scroll.
    let mut shifts_only = Offer::reader(None);
    shifts_only.features = LEGACY | SHIFTS;
    let a = shifts_only.select(None).unwrap();
    assert_eq!(a.features & (SHIFTS | SCROLL), SHIFTS);
    assert!(shifts_only.accepts(&a, None));
}

#[test]
fn render_negotiation_legacy_profile_excludes_shifts_and_scroll() {
    let legacy = Agreement::default();
    assert_eq!(legacy.features, LEGACY);
    assert_eq!(legacy.features & (SHIFTS | SCROLL), 0);
    assert!(Offer::reader(None).accepts(&legacy, None));
}

#[test]
fn pane_grid_requires_explicit_v4_geometry() {
    let mut offer = Offer::reader(None);
    let legacy = offer.clone();
    offer.features |= PANE_GRIDS;
    let mut agreement = offer.select(None).unwrap();
    assert_ne!(agreement.features & PANE_GRIDS, 0);
    assert!(!legacy.accepts(&agreement, None));
    assert!(offer.accepts(&legacy.select(None).unwrap(), None));
    agreement.version = 3;
    assert!(!offer.accepts(&agreement, None));
    offer.features = PANE_GRIDS;
    assert_eq!(offer.select(None).unwrap().features, 0);
}

#[test]
fn wheel_lines_are_optional_and_independent_of_pane_grids() {
    for grids in [0, PANE_GRIDS] {
        let mut window = Offer::reader(None);
        window.features |= grids;
        let selected = window.select(None).unwrap();
        assert_ne!(selected.features & WHEEL_LINES, 0);
        assert!(window.accepts(&selected, None));

        // An older server leaves it out, and never gets a count.
        let older = window
            .intersect(&[4], READABLE & !WHEEL_LINES, None, true)
            .unwrap();
        assert_eq!(older.features, selected.features & !WHEEL_LINES);
        assert!(window.accepts(&older, None));

        // An older window does not offer it, and may refuse a server that selects it.
        window.features &= !WHEEL_LINES;
        assert_eq!(window.select(None).unwrap(), older);
        assert!(!window.accepts(&selected, None));
    }
}

#[test]
fn ctrl_wheel_text_size_is_optional_and_independent_of_pane_grids() {
    for grids in [0, PANE_GRIDS] {
        let mut reader = Offer::reader(None);
        reader.features |= grids;
        let without = reader.select(None).unwrap();
        assert_eq!(without.features & CTRL_WHEEL_TEXT_SIZE, 0);

        let mut window = reader.clone();
        window.features |= CTRL_WHEEL_TEXT_SIZE;
        let selected = window.select(None).unwrap();
        assert_eq!(selected.features, without.features | CTRL_WHEEL_TEXT_SIZE);
        assert!(window.accepts(&selected, None));
        assert!(!reader.accepts(&selected, None));
        assert!(window.accepts(&without, None));
    }
}

#[test]
fn compact_tab_bar_requires_pane_grids_and_is_optional() {
    let mut offer = Offer::reader(None);
    offer.features |= COMPACT_TAB_BAR;
    assert_eq!(offer.select(None).unwrap().features & COMPACT_TAB_BAR, 0);
    let older_window = {
        let mut offer = Offer::reader(None);
        offer.features |= PANE_GRIDS;
        offer
    };
    offer.features |= PANE_GRIDS;
    let selected = offer.select(None).unwrap();
    let both = PANE_GRIDS | COMPACT_TAB_BAR;
    assert_eq!(selected.features & both, both);
    assert!(offer.accepts(&selected, None));
    assert!(!older_window.accepts(&selected, None));
    // An older server leaves it out.
    let older = offer
        .intersect(&[4], READABLE & !COMPACT_TAB_BAR, None, true)
        .unwrap();
    assert_eq!(older.features & both, PANE_GRIDS);
    assert!(offer.accepts(&older, None));
}

#[test]
fn pane_text_scales_need_pane_grids_on_both_sides() {
    let both = PANE_GRIDS | PANE_TEXT_SCALES;
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & both, 0);
    offer.features |= both;
    let agreement = offer.select(None).unwrap();
    assert_eq!(agreement.features & both, both);
    assert!(offer.accepts(&agreement, None));
    // A server from before the scales answers with pane grids alone.
    let old = Agreement {
        features: agreement.features & !PANE_TEXT_SCALES,
        ..agreement
    };
    assert!(offer.accepts(&old, None));
    // A window from before them never sees the bit, and the scales mean nothing alone.
    offer.features &= !PANE_TEXT_SCALES;
    assert_eq!(offer.select(None).unwrap().features & both, PANE_GRIDS);
    offer.features ^= both;
    assert_eq!(offer.select(None).unwrap().features & both, 0);
}

#[test]
fn pane_titles_need_pane_grids_on_both_sides() {
    let both = PANE_GRIDS | PANE_TITLES;
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & both, 0);
    offer.features |= PANE_TITLES;
    assert_eq!(offer.select(None).unwrap().features & both, 0);
    offer.features |= PANE_GRIDS;
    let agreement = offer.select(None).unwrap();
    assert_eq!(agreement.features & both, both);
    // An older server leaves it out.
    let older = offer
        .intersect(&[4], READABLE & !PANE_TITLES, None, true)
        .unwrap();
    assert_eq!(older.features & both, PANE_GRIDS);
    assert!(offer.accepts(&older, None));
}

#[test]
fn input_acks_and_locked_mode_are_selected_only_for_a_reader_that_offers_them() {
    for feature in [INPUT_ACKS, LOCKED_MODE] {
        let mut offer = Offer::reader(None);
        assert_eq!(offer.features & feature, 0);
        let without = offer.select(None).unwrap();
        assert_eq!(without.features & feature, 0);

        offer.features |= feature;
        let agreement = offer.select(None).unwrap();
        assert_eq!(agreement.features, without.features | feature);
        assert!(offer.accepts(&agreement, None));
        // An older server leaves it out.
        let older = offer
            .intersect(&[4], READABLE & !feature, None, true)
            .unwrap();
        assert_eq!(older, without);
        assert!(offer.accepts(&older, None));
        // Older frames cannot carry it.
        let old_frames = offer.intersect(&[3], READABLE, None, true).unwrap();
        assert_eq!(old_frames.features & feature, 0);
        // It needs nothing else.
        offer.features = feature;
        assert_eq!(offer.select(None).unwrap().features, feature);
    }
}

#[test]
fn echo_reports_need_input_acks_on_both_sides() {
    let both = INPUT_ACKS | ECHO_REPORTS;
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & both, 0);
    offer.features |= ECHO_REPORTS;
    assert_eq!(offer.select(None).unwrap().features & both, 0);
    offer.features |= INPUT_ACKS;
    let agreement = offer.select(None).unwrap();
    assert_eq!(agreement.features & both, both);
    // An older server still reports the input that it handled.
    let older = offer
        .intersect(&[4], READABLE & !ECHO_REPORTS, None, true)
        .unwrap();
    assert_eq!(older.features & both, INPUT_ACKS);
    assert!(offer.accepts(&older, None));
    let old_frames = offer.intersect(&[3], READABLE, None, true).unwrap();
    assert_eq!(old_frames.features & both, 0);
}

#[test]
fn render_negotiation_compression_is_optional_in_both_directions() {
    let older = Offer::reader(None);
    let raw = older.select(None).unwrap();
    assert_eq!(raw.features & QUIC_ZSTD, 0);
    let mut quic = older.clone();
    quic.features |= QUIC_ZSTD;
    assert!(quic.accepts(&raw, None));
    let selected = quic.select(None).unwrap();
    assert!(quic.accepts(&selected, None));
    assert!(!older.accepts(&selected, None));
}

#[test]
fn navigation_metadata_needs_an_explicit_grid_offer_and_a_willing_writer() {
    let mut offer = Offer::reader(None);
    offer.features |= PANE_GRIDS;
    assert_eq!(offer.select(None).unwrap().features & NAVIGATION, 0);
    offer.features |= NAVIGATION;
    assert_ne!(offer.select(None).unwrap().features & NAVIGATION, 0);
    let old = offer
        .intersect(&[4], READABLE & !NAVIGATION, None, true)
        .unwrap();
    assert!(offer.accepts(&old, None));
    assert_eq!(old.features & NAVIGATION, 0);
    assert_eq!(
        offer
            .intersect(&[3], READABLE, None, true)
            .unwrap()
            .features
            & NAVIGATION,
        0
    );
    offer.features &= !PANE_GRIDS;
    assert_eq!(offer.select(None).unwrap().features & NAVIGATION, 0);
}

#[test]
fn pane_headers_need_an_explicit_offer_and_a_willing_writer() {
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & PANE_HEADERS, 0);
    assert_eq!(offer.select(None).unwrap().features & PANE_HEADERS, 0);
    offer.features |= PANE_HEADERS;
    let agreement = offer.select(None).unwrap();
    assert_ne!(agreement.features & PANE_HEADERS, 0);
    assert!(offer.accepts(&agreement, None));
    // An older server does not know the mark, and the window accepts that.
    let older = offer
        .intersect(&[4], READABLE & !PANE_HEADERS, None, true)
        .unwrap();
    assert_eq!(older.features & PANE_HEADERS, 0);
    assert!(offer.accepts(&older, None));
    let old_frames = offer.intersect(&[3], READABLE, None, true).unwrap();
    assert_eq!(old_frames.features & PANE_HEADERS, 0);
    // The marks are indices in the geometry.
    offer.features &= !GEOMETRY;
    assert_eq!(offer.select(None).unwrap().features & PANE_HEADERS, 0);
}

#[test]
fn app_pane_answers_need_an_explicit_offer_and_a_willing_writer() {
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & APP_PANES, 0);
    assert_eq!(offer.select(None).unwrap().features & APP_PANES, 0);
    offer.features |= APP_PANES;
    let agreement = offer.select(None).unwrap();
    assert_ne!(agreement.features & APP_PANES, 0);
    assert!(offer.accepts(&agreement, None));
    let older = offer
        .intersect(&[4], READABLE & !APP_PANES, None, true)
        .unwrap();
    assert_eq!(older.features & APP_PANES, 0);
    assert!(offer.accepts(&older, None));
    let old_frames = offer.intersect(&[3], READABLE, None, true).unwrap();
    assert_eq!(old_frames.features & APP_PANES, 0);
    // An answer has indices in the geometry.
    offer.features &= !GEOMETRY;
    assert_eq!(offer.select(None).unwrap().features & APP_PANES, 0);
}

#[test]
fn the_keys_for_an_app_need_its_pane() {
    let both = APP_PANES | APP_KEYS;
    let mut offer = Offer::reader(None);
    assert_eq!(offer.features & both, 0);
    offer.features |= both;
    let agreement = offer.select(None).unwrap();
    assert_eq!(agreement.features & both, both);
    assert!(offer.accepts(&agreement, None));
    // An older server leaves them out, and its apps get no keys.
    let older = offer
        .intersect(&[4], READABLE & !APP_KEYS, None, true)
        .unwrap();
    assert_eq!(older.features & both, APP_PANES);
    assert!(offer.accepts(&older, None));
    let old_frames = offer.intersect(&[3], READABLE, None, true).unwrap();
    assert_eq!(old_frames.features & both, 0);
    // They need neither the shortcuts nor the input ACKs of a remote window.
    offer.features = GEOMETRY | APP_KEYS;
    assert_eq!(offer.select(None).unwrap().features, GEOMETRY);
    offer.features = GEOMETRY | both;
    assert_eq!(offer.select(None).unwrap().features, GEOMETRY | both);
}
