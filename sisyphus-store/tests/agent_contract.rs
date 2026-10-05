//! Public Agent persistence behavior shared with Server callers.

#[path = "../../tests/support/tempdir.rs"]
mod test_tempdir;

use sisyphus_storage::postgres::Connection;
use sisyphus_store::{
    PostgresStore, SqliteStore,
    agents::{AgentVersion, NewAgent, UpgradePackageMeta},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registration_code_is_redeemed_once_and_disabled_agent_cannot_reconnect() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = SqliteStore::open(dir.path()).await.expect("open");
    let agents = persistence.agents();
    let agent = agents
        .create(NewAgent {
            name: "contract-agent".into(),
            token_hash: "initial-hash".into(),
            system_labels: "[]".into(),
            custom_labels: "[]".into(),
            max_concurrency: 1,
            register_code_hash: "registration-hash".into(),
            register_code_expires_at: i64::MAX,
        })
        .await
        .expect("create");

    assert!(
        agents
            .redeem_register_code(agent.id, "redeemed-hash", 1)
            .await
            .expect("first redemption")
    );
    assert!(
        !agents
            .redeem_register_code(agent.id, "replayed-hash", 2)
            .await
            .expect("replay")
    );
    assert_eq!(
        agents
            .find_active_by_hash("redeemed-hash")
            .await
            .expect("token lookup")
            .expect("active agent")
            .id,
        agent.id
    );
    assert!(
        agents
            .mark_online(agent.id, "[]", None, 3)
            .await
            .expect("connect")
    );
    assert_eq!(
        agents.match_candidates(None, &[]).await.expect("eligible"),
        vec![agent.id]
    );
    let command = sisyphus_store::agents::PendingUpgrade {
        package_name: "package".into(),
        sha256: "digest".into(),
        download_url: "/download".into(),
    };
    agents
        .set_pending_upgrade(agent.id, &command)
        .await
        .expect("pending");
    assert!(
        agents
            .match_candidates(None, &[])
            .await
            .expect("draining")
            .is_empty()
    );
    agents.mark_offline(agent.id, 4).await.expect("disconnect");
    assert!(
        agents
            .pending_upgrade_resend()
            .await
            .expect("offline resend")
            .contains(&(agent.id, command.clone()))
    );
    agents
        .mark_online(agent.id, "[]", None, 5)
        .await
        .expect("reconnect");
    assert!(
        agents
            .pending_upgrade_resend()
            .await
            .expect("reconnect resend")
            .contains(&(agent.id, command))
    );
    agents
        .set_upgrade_status(agent.id, "draining", None)
        .await
        .expect("upgrade receipt");
    assert!(
        agents
            .pending_upgrade_resend()
            .await
            .expect("receipt stops resend")
            .is_empty()
    );
    agents.mark_offline(agent.id, 6).await.expect("disconnect");
    assert!(agents.set_disabled(agent.id, true).await.expect("disable"));
    assert!(
        !agents
            .mark_online(agent.id, "[]", None, 7)
            .await
            .expect("disabled reconnect")
    );
    assert!(
        agents
            .find_active_by_hash("redeemed-hash")
            .await
            .expect("disabled lookup")
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upgrade_package_metadata_replaces_same_name_and_can_be_deleted() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = SqliteStore::open(dir.path()).await.expect("open");
    let packages = persistence.upgrade_packages();
    let mut meta = UpgradePackageMeta {
        package_name: "sisyphus-agent-0.1.0-linux-x86_64.tar.gz".into(),
        version: AgentVersion {
            major: 0,
            minor: 1,
            patch: 0,
        },
        target_os: sisyphus_store::agents::TargetOs::Linux,
        target_arch: sisyphus_store::agents::TargetArch::X86_64,
        size: 5,
        sha256: "first".into(),
        created_at: 1,
    };
    packages.record(&meta).await.expect("record");
    meta.size = 8;
    meta.sha256 = "replacement".into();
    meta.created_at = 2;
    packages.record(&meta).await.expect("replace");
    assert_eq!(packages.list().await.expect("list"), vec![meta.clone()]);
    assert_eq!(
        packages.find(&meta.package_name).await.expect("find"),
        Some(meta.clone())
    );
    assert!(packages.delete(&meta.package_name).await.expect("delete"));
    assert!(
        !packages
            .delete(&meta.package_name)
            .await
            .expect("delete again")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_registration_and_pending_upgrade_follow_same_contract() {
    let field = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
            .unwrap_or_else(|_| panic!("missing PostgreSQL test field {name}"))
    };
    let connection = Connection {
        host: field("HOST"),
        port: field("PORT").parse().expect("port"),
        database: field("DATABASE"),
        username: field("USERNAME"),
        password: field("PASSWORD"),
        verify_tls: false,
        ca_path: None,
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let identity = dir.path().join("installation.id");
    let persistence = PostgresStore::open(&connection, &identity, false)
        .await
        .expect("open");
    let agents = persistence.agents();
    let name = format!("contract-agent-{}", std::process::id());
    let agent = agents
        .create_agent(NewAgent {
            name,
            token_hash: format!("initial-hash-{}", std::process::id()),
            system_labels: "[]".into(),
            custom_labels: "[]".into(),
            max_concurrency: 1,
            register_code_hash: format!("registration-hash-{}", std::process::id()),
            register_code_expires_at: i64::MAX,
        })
        .await
        .expect("create");
    assert!(
        agents
            .redeem_register_code(agent.id, "redeemed-hash", 1)
            .await
            .expect("redeem")
    );
    assert!(
        !agents
            .redeem_register_code(agent.id, "replay", 2)
            .await
            .expect("replay")
    );
    let command = sisyphus_store::agents::PendingUpgrade {
        package_name: "package".into(),
        sha256: "digest".into(),
        download_url: "/download".into(),
    };
    assert!(
        agents
            .mark_agent_online(agent.id, "[]", None, 3)
            .await
            .expect("connect")
    );
    assert_eq!(
        agents.match_agents(None, &[]).await.expect("eligible"),
        vec![agent.id]
    );
    agents
        .set_pending_upgrade(agent.id, &command)
        .await
        .expect("pending");
    assert!(
        agents
            .match_agents(None, &[])
            .await
            .expect("draining")
            .is_empty()
    );
    agents
        .mark_agent_offline(agent.id, 4)
        .await
        .expect("disconnect");
    assert!(
        agents
            .pending_upgrades()
            .await
            .expect("offline resend")
            .contains(&(agent.id, command.clone()))
    );
    agents
        .mark_agent_online(agent.id, "[]", None, 5)
        .await
        .expect("reconnect");
    assert!(
        agents
            .pending_upgrades()
            .await
            .expect("reconnect resend")
            .contains(&(agent.id, command))
    );
    agents
        .set_upgrade_status(agent.id, "draining", None)
        .await
        .expect("upgrade receipt");
    assert!(
        agents
            .pending_upgrades()
            .await
            .expect("receipt stops resend")
            .is_empty()
    );
    agents
        .mark_agent_offline(agent.id, 6)
        .await
        .expect("disconnect");
    assert!(
        agents
            .set_agent_disabled(agent.id, true)
            .await
            .expect("disable")
    );
    assert!(
        !agents
            .mark_agent_online(agent.id, "[]", None, 7)
            .await
            .expect("disabled reconnect")
    );
    assert!(
        agents
            .agent_by_token("redeemed-hash")
            .await
            .expect("lookup")
            .is_none()
    );
}
