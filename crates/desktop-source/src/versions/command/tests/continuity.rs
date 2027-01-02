use super::*;

#[test]
fn refresh_cannot_replace_published_history_with_a_valid_fork_or_shorter_prefix() {
    let dir = Temp::new();
    let fresh = || inputs([1., 2.], dir.0.to_str().unwrap(), "stable");
    let mut desk = branches();
    call(&mut desk, Request::Save {}, &fresh()).unwrap();
    let path = dir.0.join("openape.versions");
    let known = desk.history().unwrap().clone();
    let mut fork = known.clone();
    fork.revisions[0].reason = "other root".into();
    let short = History::new(
        known.get(0).unwrap().snapshot.clone(),
        &known.get(0).unwrap().author,
        &known.get(0).unwrap().reason,
    )
    .unwrap();
    for other in [&fork, &short] {
        let bytes = other.encode().unwrap();
        assert!(History::decode(&bytes).is_ok());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            call(&mut desk, Request::Open {}, &fresh()),
            Err(Failure::Model(Error::Stale))
        );
        assert_eq!(desk.history(), Some(&known));
        assert_eq!(
            call(&mut desk, Request::Save {}, &fresh()),
            Err(Failure::Model(Error::Stale))
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        call(&mut desk, Request::Save {}, &fresh()),
        Err(Failure::Model(Error::Stale))
    );
    assert!(!path.exists());
    let mut extension = known;
    extension.restore(2, 0, "engineer", "restore").unwrap();
    extension.save(&path).unwrap();
    call(&mut desk, Request::Open {}, &fresh()).unwrap();
    assert_eq!(desk.history(), Some(&extension));
}
