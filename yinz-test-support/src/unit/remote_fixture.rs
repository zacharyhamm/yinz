use super::*;

#[test]
fn remote_fixture_guard_requires_exclusive_lease_and_exact_identity() {
    let lease = Lease::at(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let std::net::SocketAddr::V4(address) = lease._socket.local_addr().unwrap() else {
        panic!("expected loopback IPv4 binding")
    };
    let busy = Lease::at(address).err().unwrap();
    assert_eq!(
        busy.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::AddrInUse
    );
    drop(lease);
    drop(Lease::at(address).unwrap());
    let identity = Identity {
        worktree: "/checkout".into(),
        commit: "head".into(),
        nonce: uuid::Uuid::new_v4(),
        executable: "digest".into(),
    };
    let guest = format!("{}\ndigest", identity.nonce);
    assert!(identity
        .matches(Path::new("/checkout"), Some("head"), &guest)
        .is_ok());
    for (root, head, response) in [
        ("/other", Some("head"), guest.as_str()),
        ("/checkout", None, &guest),
        ("/checkout", Some("changed"), &guest),
        ("/checkout", Some("head"), "old"),
    ] {
        assert!(identity.matches(Path::new(root), head, response).is_err());
    }
}

#[test]
fn remote_fixture_lease_is_inherited_only_while_another_process_holds_it() {
    let ephemeral = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    for inherited in [false, true] {
        assert!(Lease::at_unless_inherited(ephemeral, inherited)
            .unwrap()
            .is_some());
    }

    let held = Lease::at(ephemeral).unwrap();
    let std::net::SocketAddr::V4(busy) = held._socket.local_addr().unwrap() else {
        panic!("expected loopback IPv4 binding")
    };
    assert!(Lease::at_unless_inherited(busy, true).unwrap().is_none());
    let error = Lease::at_unless_inherited(busy, false).err().unwrap();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::AddrInUse
    );
}
