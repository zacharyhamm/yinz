use super::*;

#[test]
fn remote_fixture_guard_requires_exclusive_lease_and_exact_identity() {
    let path = std::env::temp_dir().join(format!("lease-{}", uuid::Uuid::new_v4()));
    let lease = Lease::at(&path).unwrap();
    assert!(Lease::at(&path).is_err());
    drop(lease);
    drop(Lease::at(&path).unwrap());
    fs::remove_file(path).unwrap();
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
