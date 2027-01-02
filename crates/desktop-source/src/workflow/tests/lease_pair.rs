use super::*;
use openape_proto as p;
use openape_workbench::Access;

#[tokio::test]
async fn free_interaction_and_valid_f4_write_cannot_prepare_or_start() {
    let demo = Demo::start().await;
    let mut editor = Editor::new(demo.port);
    editor.run(Action::Acquire).await.unwrap();
    editor.run(Action::Read("cal_kp".into())).await.unwrap();
    let prior = binding(&editor);
    assert_eq!(crate::settings::access(demo.port).await, Access::Free);
    assert!(editor.acquire_workflow().await.is_err());
    assert_eq!(binding(&editor).write_owner, prior.write_owner);
    assert!(
        Prepared::capture(demo.port, demo.dir.clone(), template())
            .await
            .is_err()
    );
    let gate = safety();
    let store = Store::open(&demo.dir).unwrap();
    let inputs = inputs_for(&editor);
    assert!(matches!(
        Run::start(
            template(),
            &mut editor,
            &store,
            &gate,
            Actor::human("desktop"),
            inputs
        ),
        Err(Error::Baseline)
    ));
    assert_eq!(demo.audits().await, 0);
    drop(store);
    editor.run(Action::Release).await.unwrap();
    demo.stop().await;
}

#[tokio::test]
async fn linked_workflow_blocks_foreign_acquire_and_invalidates_old_preparation() {
    let demo = Demo::start().await;
    let mut editor = demo.editor().await;
    let owner = editor.workflow_owner().unwrap().to_owned();
    assert!(
        matches!(crate::settings::access(demo.port).await, Access::Held(ref actual, left) if actual == &owner && left>0)
    );
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), Template::rpm(digest("demo")))
        .await
        .unwrap();
    assert!(prepared.matches(&editor));
    let mut other = Editor::new(demo.port);
    assert!(other.acquire_workflow().await.is_err());
    assert!(other.run(Action::Acquire).await.is_err());
    assert!(
        Editor::for_mcp(demo.port)
            .run(Action::Acquire)
            .await
            .is_err()
    );
    editor.run(Action::Release).await.unwrap();
    assert_eq!(crate::settings::access(demo.port).await, Access::Free);
    let mut next = demo.editor().await;
    assert_ne!(next.workflow_owner(), Some(owner.as_str()));
    assert!(!prepared.matches(&next));
    drop(prepared);
    assert_eq!(demo.audits().await, 0);
    next.run(Action::Release).await.unwrap();
    demo.stop().await;
}

#[tokio::test]
async fn takeover_invalidates_old_pair_and_stale_release_cannot_close_new_session() {
    let demo = Demo::start().await;
    let mut editor = demo.editor().await;
    let previous = editor.workflow_owner().unwrap().to_owned();
    let (mut client, replacement) = takeover(&demo).await;
    let owner = replacement.holder.as_ref().unwrap().actor.clone();
    assert_ne!(owner, previous);
    assert!(
        editor
            .run(Action::Commit("cal_kp = 2.5".into()))
            .await
            .is_err()
    );
    assert!(editor.run(Action::Release).await.is_err());
    assert_eq!(
        client
            .get_holder(p::Empty {})
            .await
            .unwrap()
            .into_inner()
            .actor,
        owner
    );
    assert_eq!(demo.audits().await, 0);
    release_replacement(client, replacement).await;
    demo.stop().await;
}

type Interaction = p::interaction_client::InteractionClient<tonic::transport::Channel>;

pub(super) async fn takeover(demo: &Demo) -> (Interaction, p::LeaseGrant) {
    let mut client = p::interaction_client::InteractionClient::connect(format!(
        "http://127.0.0.1:{}",
        demo.port
    ))
    .await
    .unwrap();
    let replacement = client
        .take_over(p::ActorRequest {
            kind: "human".into(),
            name: "desktop".into(),
        })
        .await
        .unwrap()
        .into_inner();
    (client, replacement)
}

pub(super) async fn release_replacement(mut client: Interaction, replacement: p::LeaseGrant) {
    let mut release = tonic::Request::new(p::Empty {});
    let mut value = tonic::metadata::MetadataValue::try_from(replacement.token.as_str()).unwrap();
    value.set_sensitive(true);
    release
        .metadata_mut()
        .insert("x-openape-interaction", value);
    client.release(release).await.unwrap();
    drop(client);
}

#[tokio::test]
async fn rejected_baseline_returns_both_leases_and_same_editor_can_prepare_again() {
    let demo = Demo::start().await;
    let mut editor = demo.editor().await;
    let mut wrong = Template::rpm(digest("demo"));
    wrong.expected = 1.25;
    let stale = Prepared::capture(demo.port, demo.dir.clone(), wrong)
        .await
        .unwrap();
    assert!(!stale.matches(&editor));
    drop(stale);
    editor.release_workflow().await.unwrap();
    assert!(editor.workflow_available());
    assert_eq!(crate::settings::access(demo.port).await, Access::Free);
    editor.acquire_workflow().await.unwrap();
    editor.run(Action::Read("cal_kp".into())).await.unwrap();
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), Template::rpm(digest("demo")))
        .await
        .unwrap();
    assert!(prepared.matches(&editor));
    drop(prepared);
    editor.release_workflow().await.unwrap();
    editor.run(Action::Acquire).await.unwrap();
    editor.run(Action::Read("cal_kp".into())).await.unwrap();
    assert_eq!(editor.draft("cal_kp").unwrap().1, [1.5]);
    editor.run(Action::Release).await.unwrap();
    assert_eq!(demo.audits().await, 0);
    demo.stop().await;
}

#[tokio::test]
async fn abandoned_preparation_releases_pair_before_f4_reacquires() {
    let demo = Demo::start().await;
    let editor = demo.editor().await;
    let mut writes = openape_proto::write_lease_client::WriteLeaseClient::connect(format!(
        "http://127.0.0.1:{}",
        demo.port
    ))
    .await
    .unwrap();
    assert_eq!(
        writes
            .get_holder(openape_proto::Empty {})
            .await
            .unwrap()
            .into_inner()
            .actor,
        editor.workflow_owner().unwrap()
    );
    drop(editor);
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            if crate::settings::access(demo.port).await == Access::Free {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        writes
            .get_holder(openape_proto::Empty {})
            .await
            .unwrap()
            .into_inner()
            .actor
            .is_empty()
    );
    drop(writes);
    let mut ordinary = Editor::new(demo.port);
    ordinary.run(Action::Acquire).await.unwrap();
    assert!(ordinary.workflow_owner().is_none());
    ordinary.run(Action::Release).await.unwrap();
    assert_eq!(demo.audits().await, 0);
    demo.stop().await;
}
