use super::*;

fn env(display: Option<&str>, wayland: Option<&str>, runtime: Option<&str>) -> DisplayEnv {
    DisplayEnv {
        display: display.map(Into::into),
        wayland_display: wayland.map(Into::into),
        runtime_dir: runtime.map(Into::into),
        wayland_socket: None,
    }
}

fn global(interface: &str, name: u32, version: u32) -> Global {
    Global {
        interface: interface.into(),
        name,
        version,
    }
}

fn sway(extra: &[Global]) -> WaylandGlobals {
    let mut globals = vec![global("wl_compositor", 1, 6), global("wl_seat", 7, 9)];
    globals.extend_from_slice(extra);
    WaylandGlobals {
        globals,
        seat_name: Some("seat0".into()),
    }
}

fn wayland_peer(path: &str) -> Result<Peer> {
    Ok(Peer::Path(path.into()))
}

#[test]
fn clipboard_context_follows_the_window_backend_when_both_displays_are_set() {
    let both = env(Some(":1"), Some("wayland-1"), Some("/run/user/1000"));
    let ext = [global(EXT_DATA_CONTROL, 30, 1)];
    assert_eq!(
        derive(
            WindowBackend::Wayland,
            wayland_peer("/run/user/1000/wayland-1"),
            &both,
            Some(Ok(sway(&ext))),
        ),
        Binding::Bound(DesktopContext::Wayland {
            socket: "/run/user/1000/wayland-1".into(),
            seat: WaylandSeat {
                global: 7,
                name: "seat0".into()
            },
            primary: true,
        })
    );
    for peer in [
        Peer::Path("/tmp/.X11-unix/X1".into()),
        Peer::Abstract(b"/tmp/.X11-unix/X1".to_vec()),
    ] {
        assert_eq!(
            derive(WindowBackend::X11, Ok(peer), &both, None),
            Binding::Bound(DesktopContext::X11 {
                display: ":1".into()
            })
        );
    }
    // The bound context is what the isolated reader uses, not the ambient pair.
    let Binding::Bound(context) = derive(
        WindowBackend::X11,
        Ok(Peer::Path("/tmp/.X11-unix/X1".into())),
        &both,
        None,
    ) else {
        panic!("expected a bound X11 context");
    };
    assert_eq!(context.source(), Source::X11(":1".into()));
    assert_eq!(context.seat(), None);
}

#[test]
fn clipboard_context_resolves_relative_and_absolute_wayland_displays() {
    let ext = [global(EXT_DATA_CONTROL, 30, 1)];
    for (environment, socket) in [
        (
            env(None, Some("wayland-3"), Some("/run/user/7")),
            "/run/user/7/wayland-3",
        ),
        (
            env(None, None, Some("/run/user/7")),
            "/run/user/7/wayland-0",
        ),
        (env(None, Some("/srv/socket"), None), "/srv/socket"),
    ] {
        let binding = derive(
            WindowBackend::Wayland,
            wayland_peer(socket),
            &environment,
            Some(Ok(sway(&ext))),
        );
        assert!(
            matches!(&binding, Binding::Bound(DesktopContext::Wayland { socket: bound, .. }) if bound == Path::new(socket)),
            "{binding:?}"
        );
    }
    // A relative name without a runtime directory, and a peer elsewhere, are refused.
    for (environment, socket) in [
        (env(None, Some("wayland-3"), None), "/run/user/7/wayland-3"),
        (
            env(None, Some("wayland-3"), Some("/run/user/7")),
            "/run/user/7/wayland-4",
        ),
    ] {
        assert!(matches!(
            derive(
                WindowBackend::Wayland,
                wayland_peer(socket),
                &environment,
                Some(Ok(sway(&ext)))
            ),
            Binding::Refused(_)
        ));
    }
}

#[test]
fn clipboard_context_refuses_ambiguous_wayland_contexts() {
    let environment = env(None, Some("wayland-1"), Some("/run"));
    let ext = [global(EXT_DATA_CONTROL, 30, 1)];
    let refused =
        |peer: Result<Peer>, environment: &DisplayEnv, globals: WaylandGlobals| match derive(
            WindowBackend::Wayland,
            peer,
            environment,
            Some(Ok(globals)),
        ) {
            Binding::Refused(reason) => reason,
            bound => panic!("expected a refusal, got {bound:?}"),
        };
    let mut inherited = environment.clone();
    inherited.wayland_socket = Some("5".into());
    assert!(
        refused(wayland_peer("/run/wayland-1"), &inherited, sway(&ext)).contains("WAYLAND_SOCKET")
    );
    assert!(refused(Ok(Peer::Unnamed), &environment, sway(&ext)).contains("unnamed"));
    assert!(
        refused(Ok(Peer::Abstract(b"x".to_vec())), &environment, sway(&ext)).contains("unnamed")
    );
    let mut two = sway(&ext);
    two.globals.push(global("wl_seat", 8, 9));
    assert!(refused(wayland_peer("/run/wayland-1"), &environment, two).contains("several seats"));
    let mut none = sway(&ext);
    none.globals.retain(|global| global.interface != "wl_seat");
    assert!(refused(wayland_peer("/run/wayland-1"), &environment, none).contains("no seat"));
    let mut unnamed = sway(&ext);
    unnamed.seat_name = None;
    assert!(refused(wayland_peer("/run/wayland-1"), &environment, unnamed).contains("no name"));
    let mut old = sway(&ext);
    old.globals[1].version = 1;
    assert!(refused(wayland_peer("/run/wayland-1"), &environment, old).contains("name"));
    assert!(matches!(
        derive(
            WindowBackend::Wayland,
            wayland_peer("/run/wayland-1"),
            &environment,
            Some(Err(anyhow!("broken")))
        ),
        Binding::Refused(_)
    ));
    assert!(matches!(
        derive(
            WindowBackend::Wayland,
            Err(anyhow!("no peer")),
            &environment,
            Some(Ok(sway(&ext)))
        ),
        Binding::Refused(_)
    ));
}

#[test]
fn clipboard_context_requires_a_data_control_protocol_and_records_primary() {
    let environment = env(None, Some("wayland-1"), Some("/run"));
    let bind = |extra: &[Global]| {
        derive(
            WindowBackend::Wayland,
            wayland_peer("/run/wayland-1"),
            &environment,
            Some(Ok(sway(extra))),
        )
    };
    assert_eq!(
        bind(&[]),
        Binding::Refused("compositor offers no data-control protocol".into())
    );
    let primary = |binding: Binding| match binding {
        Binding::Bound(context) => context.primary_supported(),
        refused => panic!("{refused:?}"),
    };
    assert!(!primary(bind(&[global(ZWLR_DATA_CONTROL, 31, 1)])));
    assert!(primary(bind(&[global(ZWLR_DATA_CONTROL, 31, 2)])));
    assert!(primary(bind(&[global(EXT_DATA_CONTROL, 30, 1)])));
    assert!(primary(bind(&[
        global(ZWLR_DATA_CONTROL, 31, 1),
        global(EXT_DATA_CONTROL, 30, 1)
    ])));
}

#[test]
fn clipboard_context_refuses_x11_peers_that_do_not_match_the_snapshot() {
    let refused = |peer: Peer, display: Option<&str>| {
        matches!(
            derive(
                WindowBackend::X11,
                Ok(peer),
                &env(display, None, None),
                None
            ),
            Binding::Refused(_)
        )
    };
    let local = || Peer::Path("/tmp/.X11-unix/X2".into());
    assert!(refused(local(), Some(":1")));
    assert!(refused(local(), None));
    assert!(refused(local(), Some("remote:2")));
    assert!(refused(Peer::Unnamed, Some(":2")));
    assert!(refused(Peer::Path("/tmp/other".into()), Some(":2")));
    assert!(refused(Peer::Path("/tmp/.X11-unix/X".into()), Some(":2")));
    assert!(!refused(local(), Some(":2.0")));
    assert!(!refused(local(), Some("unix:2")));
    // A TCP display keeps the value winit connected with.
    assert_eq!(
        derive(
            WindowBackend::X11,
            Ok(Peer::Network),
            &env(Some("remote:2.0"), None, None),
            None
        ),
        Binding::Bound(DesktopContext::X11 {
            display: "remote:2.0".into()
        })
    );
    assert!(refused(Peer::Network, Some(":2")));
}

#[test]
fn clipboard_context_reads_the_peer_of_a_connected_unix_socket() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("display");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let client = std::os::unix::net::UnixStream::connect(&path).unwrap();
    let _accepted = listener.accept().unwrap();
    use std::os::fd::AsFd;
    assert_eq!(peer_of(client.as_fd()).unwrap(), Peer::Path(path));
    let (left, _right) = std::os::unix::net::UnixStream::pair().unwrap();
    assert_eq!(peer_of(left.as_fd()).unwrap(), Peer::Unnamed);
}
