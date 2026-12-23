//! End-to-end Product Spec flow through the exact UniFFI surface the iOS app calls.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_mobile_core::{
    AnvilMobileClient, MobileClientError, MobileConnectionPhase, MobileProductSpecDecision,
    MobileProductSpecEdit, MobileProductSpecSaveOutcome,
};
use anvil_projects::Project;
use anvil_protocol::{AuthScope, ClientRequest, ClientSurface, FailoverPolicy};
use uuid::Uuid;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-mobile-spec-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Run a blocking UniFFI entrypoint off the async test runtime.
async fn call<T: Send + 'static>(
    client: &Arc<AnvilMobileClient>,
    f: impl FnOnce(&AnvilMobileClient) -> T + Send + 'static,
) -> T {
    let client = Arc::clone(client);
    tokio::task::spawn_blocking(move || f(&client)).await.unwrap()
}

#[tokio::test]
async fn phone_creates_stages_and_resolves_spec_cards_individually() {
    let data_dir = temp_dir("daemon");
    let repo = temp_dir("repo");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let daemon = DaemonServer::start(DaemonConfig {
        data_dir: Some(data_dir.clone()),
        socket_path: Some(data_dir.join("daemon.sock")),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        bind_mesh_ip: false,
        allow_unauthenticated_loopback: false,
        failover_policy: FailoverPolicy::Availability,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(450),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    })
    .await
    .expect("start daemon");
    let uds = DaemonClient::unix(daemon.socket_path.as_ref().unwrap());
    daemon
        .runtime
        .registry()
        .register_project(Project::new("atlas", "Atlas").with_repo_path(&repo))
        .await
        .expect("register project");

    let pairing = uds
        .create_pairing_code("iPhone", ClientSurface::Mobile, 300)
        .await
        .expect("pairing code");
    let client = AnvilMobileClient::new(None);
    let base = format!("http://127.0.0.1:{port}");
    let creds = call(&client, move |c| {
        c.pair_with_code(base, pairing.code, "iPhone".into())
    })
    .await
    .expect("pair");
    client
        .connect(creds.base_url.clone(), creds.bearer_token.clone(), None)
        .expect("connect");
    for _ in 0..80 {
        if client.current_snapshot().connection_phase == MobileConnectionPhase::Connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Default [view, execute] phones can read and stage, but never write the spec.
    let spec = call(&client, |c| c.get_product_spec("atlas".into()))
        .await
        .expect("read missing spec");
    assert!(!spec.exists);
    let template = spec.starter_template.expect("starter template");
    let create = MobileProductSpecEdit::Document {
        baseline: String::new(),
        text: template.clone(),
    };
    let edit = create.clone();
    let denied = call(&client, move |c| {
        c.save_product_spec_edit("atlas".into(), edit, false)
    })
    .await;
    assert!(matches!(denied, Err(MobileClientError::Unauthorized { .. })), "{denied:?}");
    assert!(!repo.join("docs/PRODUCT_SPEC.md").exists());

    uds.call(
        ClientRequest::UpdateDeviceScopes {
            device_id: creds.device_id.clone(),
            scopes: vec![AuthScope::View, AuthScope::Execute, AuthScope::Admin],
        },
        None,
    )
    .await
    .expect("grant admin");

    // Create, then stage two independent section cards.
    let saved = call(&client, move |c| {
        c.save_product_spec_edit("atlas".into(), create, false)
    })
    .await
    .expect("create spec");
    let MobileProductSpecSaveOutcome::Saved { spec } = saved else {
        panic!("expected Saved, got {saved:?}");
    };
    assert!(spec.exists);
    assert_eq!(spec.source_kind, "repo_file", "{}", spec.path);
    let section = |name: &str| {
        spec.sections
            .iter()
            .find(|s| s.title.contains(name))
            .unwrap()
            .clone()
    };
    for (name, text) in [
        ("Invariants", "- Sign-out revokes every session."),
        ("Non-Goals", "- No hosted accounts."),
    ] {
        let edit = MobileProductSpecEdit::ReplaceSection {
            section: section(name),
            text: text.into(),
        };
        let staged = call(&client, move |c| {
            c.stage_product_spec_edit("atlas".into(), edit, Some("operator".into()))
        })
        .await
        .expect("stage");
        assert!(!staged.merged_into_existing);
    }
    let spec = call(&client, |c| c.get_product_spec("atlas".into())).await.unwrap();
    assert_eq!(spec.pending_changes.len(), 2);
    let (first, second) = (
        spec.pending_changes[0].clone(),
        spec.pending_changes[1].clone(),
    );

    // Inbox entries expose the typed proposal the native card renders.
    let inbox = client.current_snapshot().execution_inbox.expect("inbox");
    let entry_for = |id: &str| {
        inbox.entries.iter().any(|e| {
            e.question_prompt
                .as_ref()
                .and_then(|q| q.product_spec_change.as_ref())
                .is_some_and(|c| c.prompt_id == id)
        })
    };
    assert!(entry_for(&first.prompt_id) && entry_for(&second.prompt_id));

    // Edit & apply one card; the sibling stays pending.
    let id = first.prompt_id.clone();
    let resolved = call(&client, move |c| {
        c.resolve_product_spec_change(
            "atlas".into(),
            id,
            MobileProductSpecDecision::EditAndApprove {
                markdown: "- Edited on the phone.".into(),
            },
        )
    })
    .await
    .expect("edit and approve");
    assert!(resolved.applied);
    assert_eq!(resolved.spec.pending_changes, vec![second.clone()]);
    let inbox = client.current_snapshot().execution_inbox.unwrap();
    assert!(!inbox.entries.iter().any(|e| e.id == format!("question:{}", first.prompt_id)));
    assert!(inbox.entries.iter().any(|e| e.id == format!("question:{}", second.prompt_id)));

    let id = second.prompt_id.clone();
    let rejected = call(&client, move |c| {
        c.resolve_product_spec_change(
            "atlas".into(),
            id,
            MobileProductSpecDecision::Reject {
                note: Some("Keep it".into()),
            },
        )
    })
    .await
    .expect("reject");
    assert!(!rejected.applied && rejected.spec.pending_changes.is_empty());

    let disk = std::fs::read_to_string(repo.join("docs/PRODUCT_SPEC.md")).unwrap();
    assert!(disk.contains("- Edited on the phone."));
    assert!(!disk.contains("- No hosted accounts."));

    // A stale full-document edit is reported, not written.
    let stale = MobileProductSpecEdit::Document {
        baseline: template,
        text: "# Overwritten".into(),
    };
    let outcome = call(&client, move |c| {
        c.save_product_spec_edit("atlas".into(), stale, false)
    })
    .await
    .expect("drift");
    assert!(matches!(outcome, MobileProductSpecSaveOutcome::Drifted { can_overwrite: true, .. }));
    assert_eq!(std::fs::read_to_string(repo.join("docs/PRODUCT_SPEC.md")).unwrap(), disk);

    client.disconnect();
    tokio::task::spawn_blocking(move || drop(client)).await.unwrap();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&data_dir);
    let _ = std::fs::remove_dir_all(&repo);
}
