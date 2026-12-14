//! Removing computers from the server (`DELETE /api/machines/{id}`) against a real server
//! on loopback: who registered it, its managers and the system admins may (an admin also
//! someone else's computer that is off); someone it is only shared with, and strangers,
//! may not. A removed computer's token stops working, and an enrollment key does not
//! bring it back by itself: it waits for its owner to approve it again.

use rdesk_proto::api::{
    AgentSync, ApproveMachine, EnrollReply, EnrollRequest, MachineRequest, SetShares, ShareRole, Visibility,
    enroll_message,
};
use rdesk_server::config::{ServerConfig, Tls};
use rdesk_server::db::Db;
use reqwest::StatusCode;

#[tokio::test]
async fn owners_managers_and_admins_remove_computers_and_they_stay_removed() {
    rdesk_server::install_crypto();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let cfg = ServerConfig {
        name: "Family".into(),
        public_url: base.clone(),
        listen: format!("127.0.0.1:{port}"),
        tls: Tls::None,
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("rdesk.db")).unwrap();
    // Ana owns the computers; Bia manages one of them; Caio may use them; Dani has nothing
    // to do with them; Root administers the server.
    let ana = db.add_user("ana@example.com", false).unwrap();
    let bia = db.add_user("bia@example.com", false).unwrap();
    let caio = db.add_user("caio@example.com", false).unwrap();
    let dani = db.add_user("dani@example.com", false).unwrap();
    let root = db.add_user("root@example.com", true).unwrap();
    let token = |id| db.create_session(id, "test").unwrap().0;
    let (ana_t, bia_t, caio_t, dani_t, root_t) =
        (token(ana.id), token(bia.id), token(caio.id), token(dani.id), token(root.id));

    let pi_key = iroh_base::SecretKey::generate();
    let pi_hex = hex::encode(pi_key.public().as_bytes());
    let (sala, _) = db.register_machine(ana.id, &"ab".repeat(32), "PC da sala", "windows", Visibility::Shared).unwrap();
    let (pi, pi_token) = db.register_machine(ana.id, &pi_hex, "Raspberry Pi", "linux", Visibility::Shared).unwrap();
    let (old, _) =
        db.register_machine(ana.id, &"ef".repeat(32), "Notebook velho", "macos", Visibility::Shared).unwrap();
    let control = SetShares { users: vec![(caio.id, ShareRole::Control)], groups: vec![], lines: None };
    for m in [&sala, &pi, &old] {
        db.set_shares(m.id, &control.specs()).unwrap();
    }
    db.set_managers(sala.id, &[bia.id]).unwrap();

    let _server =
        rdesk_server::start_with(cfg, db.clone(), iroh_base::SecretKey::generate(), dir.path()).await.unwrap();
    let http = reqwest::Client::new();
    let remove =
        async |id: i64, t: &str| http.delete(format!("{base}/api/machines/{id}")).bearer_auth(t).send().await.unwrap();
    let sync = async |t: &str| {
        http.post(format!("{base}/api/agent/sync")).bearer_auth(t).json(&AgentSync::default()).send().await.unwrap()
    };
    let exists = |id: i64| db.machine(id).unwrap().is_some();

    // The machine's own token works while it is registered.
    assert_eq!(sync(&pi_token).await.status(), StatusCode::OK);

    // Using a computer is not enough to remove it, and a stranger may not either.
    for t in [&caio_t, &dani_t] {
        let r = remove(sala.id, t).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert!(r.text().await.unwrap().contains("managers"));
    }
    assert!(exists(sala.id));
    assert_eq!(remove(999, &root_t).await.status(), StatusCode::NOT_FOUND);

    // A manager may, not only who registered it.
    assert_eq!(remove(sala.id, &bia_t).await.status(), StatusCode::NO_CONTENT);
    assert!(!exists(sala.id));
    // A system admin may remove anyone's computer, also one that never came online.
    assert_eq!(remove(old.id, &root_t).await.status(), StatusCode::NO_CONTENT);
    assert!(!exists(old.id));
    // And its owner, of course.
    assert_eq!(remove(pi.id, &ana_t).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(remove(pi.id, &ana_t).await.status(), StatusCode::NOT_FOUND);

    // Recorded: who, which computer, whose, and how.
    let audit: Vec<String> = {
        let c = rusqlite::Connection::open(dir.path().join("rdesk.db")).unwrap();
        let mut st = c.prepare("SELECT detail FROM audit WHERE event = 'machine-unregistered' ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(audit.len(), 3, "{audit:?}");
    assert!(audit[0].starts_with("PC da sala") && audit[0].contains("ana@example.com") && audit[0].contains("manager"));
    assert!(audit[1].starts_with("Notebook velho") && audit[1].contains("system admin"), "{audit:?}");
    assert!(audit[2].starts_with("Raspberry Pi") && !audit[2].contains('('), "{audit:?}");

    // The removed computer's token no longer works: its host forgets the registration.
    assert_eq!(sync(&pi_token).await.status(), StatusCode::UNAUTHORIZED);

    // Its host asks again with a reusable key: it does not come back by itself...
    let (_, key) = db.create_enroll_key(ana.id, "Lab", true, 1, Visibility::Private, &SetShares::default()).unwrap();
    let enroll = async || -> EnrollReply {
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let sig = pi_key.sign(&enroll_message(pi_key.public().as_bytes(), ts));
        let req = EnrollRequest {
            endpoint_id: pi_hex.clone(),
            name: "Raspberry Pi".into(),
            os: "linux".into(),
            timestamp: ts,
            signature: hex::encode(sig.to_bytes()),
            owner: None,
            key: Some(key.clone()),
            wait_secs: 0,
        };
        let r = http.post(format!("{base}/api/enroll")).json(&req).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        r.json().await.unwrap()
    };
    assert!(matches!(enroll().await, EnrollReply::Pending { .. }));
    assert!(db.machine_by_endpoint(&pi_hex).unwrap().is_none());
    // ...its owner sees it waiting and approves it again...
    let requests: Vec<MachineRequest> = http
        .get(format!("{base}/api/machine-requests"))
        .bearer_auth(&ana_t)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].endpoint_id, pi_hex);
    let approve = ApproveMachine { name: None, visibility: Visibility::Private };
    let r = http
        .post(format!("{base}/api/machine-requests/{}/approve", requests[0].id))
        .bearer_auth(&ana_t)
        .json(&approve)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // ...and only then does it get a new token (the old one stays dead).
    let EnrollReply::Registered(reg) = enroll().await else { panic!("approved, yet not registered") };
    assert_eq!(reg.machine.owner.id, ana.id);
    assert_eq!(sync(&reg.token).await.status(), StatusCode::OK);
    assert_eq!(sync(&pi_token).await.status(), StatusCode::UNAUTHORIZED);
}
