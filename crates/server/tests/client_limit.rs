//! Only being reached, against a real server on loopback: an account an administrator
//! limits gets no tickets, nor does a request from a computer whose managers limited its
//! app (it proves where it comes from with a presence proof); the stricter of the two wins,
//! and nobody lifts their own limit.

use rdesk_proto::api::{
    AdminUser, HEADER_HERE, Here, HereProof, Machine, NO_CONNECT_ACCOUNT, NO_CONNECT_COMPUTER, ShareRole, ShareSpec,
    TicketRequest, UpdateMachine, UpdateUser, UserInfo, Visibility,
};
use rdesk_server::config::{ServerConfig, Tls};
use rdesk_server::db::Db;
use reqwest::StatusCode;

fn proof(key: &iroh_base::SecretKey, scope: Here, user_id: i64) -> String {
    let endpoint = *key.public().as_bytes();
    let timestamp = rdesk_server::db::now();
    let sig = key.sign(&HereProof::message(scope, user_id, &endpoint, timestamp));
    HereProof { scope, user_id, timestamp, endpoint, signature: sig.to_bytes() }.to_header()
}

#[tokio::test]
async fn accounts_and_computers_may_be_limited_to_being_reached() {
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
    // Ana owns both computers; Bia may reach the office one and works at the kiosk; Root
    // administers the server.
    let ana = db.add_user("ana@example.com", false).unwrap();
    let bia = db.add_user("bia@example.com", false).unwrap();
    let root = db.add_user("root@example.com", true).unwrap();
    let token = |id| db.create_session(id, "test").unwrap().0;
    let (ana_t, bia_t, root_t) = (token(ana.id), token(bia.id), token(root.id));
    let kiosk_key = iroh_base::SecretKey::generate();
    let kiosk_hex = hex::encode(kiosk_key.public().as_bytes());
    let (kiosk, _) = db.register_machine(ana.id, &kiosk_hex, "Quiosque", "windows", Visibility::Shared).unwrap();
    let (office, _) = db.register_machine(ana.id, &"ab".repeat(32), "Escritório", "linux", Visibility::Shared).unwrap();
    let line = ShareSpec { id: bia.id, group: false, profile: ShareRole::Control.profile(), until: None };
    db.set_shares(office.id, &[line]).unwrap();
    db.set_shares(kiosk.id, &[line]).unwrap();

    let _server = rdesk_server::start_with(cfg, db, iroh_base::SecretKey::generate(), dir.path()).await.unwrap();
    let http = reqwest::Client::new();
    // A ticket for the office computer, from the kiosk (with its proof) or from anywhere.
    let ticket = async |t: &str, from_kiosk: bool| {
        let rb = http
            .post(format!("{base}/api/machines/{}/ticket", office.id))
            .bearer_auth(t)
            .json(&TicketRequest { client: "11".repeat(32) });
        let rb = if from_kiosk { rb.header(HEADER_HERE, proof(&kiosk_key, Here::View, bia.id)) } else { rb };
        let r = rb.send().await.unwrap();
        (r.status(), r.text().await.unwrap())
    };
    let set_user = async |t: &str, id: i64, on: bool| {
        let body = UpdateUser { can_connect: Some(on), ..Default::default() };
        http.patch(format!("{base}/api/admin/users/{id}")).bearer_auth(t).json(&body).send().await.unwrap()
    };
    let set_kiosk = async |t: &str, on: bool, here: Option<Here>| {
        let body = UpdateMachine { opens_sessions: Some(on), ..Default::default() };
        let rb = http.patch(format!("{base}/api/machines/{}", kiosk.id)).bearer_auth(t).json(&body);
        let rb = match here {
            Some(scope) => rb.header(HEADER_HERE, proof(&kiosk_key, scope, bia.id)),
            None => rb,
        };
        rb.send().await.unwrap().status()
    };
    let me = async |t: &str| -> UserInfo {
        http.get(format!("{base}/api/me")).bearer_auth(t).send().await.unwrap().json().await.unwrap()
    };

    // Both allowed (as before): from anywhere and from the kiosk.
    assert!(me(&bia_t).await.can_connect);
    assert_eq!(ticket(&bia_t, false).await.0, StatusCode::OK);
    assert_eq!(ticket(&bia_t, true).await.0, StatusCode::OK);

    // Bia cannot limit or lift her own account; Root can.
    assert_eq!(set_user(&bia_t, bia.id, true).await.status(), StatusCode::FORBIDDEN);
    let r = set_user(&root_t, bia.id, false).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(!r.json::<AdminUser>().await.unwrap().can_connect);
    assert!(!me(&bia_t).await.can_connect, "the app learns it from /api/me");
    let listed: Vec<AdminUser> =
        http.get(format!("{base}/api/admin/users")).bearer_auth(&root_t).send().await.unwrap().json().await.unwrap();
    assert!(!listed.iter().find(|u| u.id == bia.id).unwrap().can_connect);

    // The account off: no ticket from anywhere, and she still cannot lift it.
    let (status, body) = ticket(&bia_t, false).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains(NO_CONNECT_ACCOUNT), "{body}");
    assert_eq!(ticket(&bia_t, true).await.0, StatusCode::FORBIDDEN);
    assert_eq!(set_user(&bia_t, bia.id, true).await.status(), StatusCode::FORBIDDEN);
    // She still signs in and sees her list.
    assert_eq!(
        http.get(format!("{base}/api/machines")).bearer_auth(&bia_t).send().await.unwrap().status(),
        StatusCode::OK
    );

    // The account back on, the kiosk off (by its owner): from the kiosk, refused.
    assert_eq!(set_user(&root_t, bia.id, true).await.status(), StatusCode::OK);
    assert_eq!(set_kiosk(&ana_t, false, None).await, StatusCode::OK);
    let (status, body) = ticket(&bia_t, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains(NO_CONNECT_COMPUTER), "{body}");
    // Elsewhere (her own phone, no proof of the kiosk) the account still may.
    assert_eq!(ticket(&bia_t, false).await.0, StatusCode::OK);
    // The list says so, for the app at the kiosk.
    let list: Vec<Machine> = http
        .get(format!("{base}/api/machines"))
        .bearer_auth(&bia_t)
        .header(HEADER_HERE, proof(&kiosk_key, Here::View, bia.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let k = list.iter().find(|m| m.id == kiosk.id).unwrap();
    assert!(!k.opens_sessions && k.here == Some(Here::View));
    // Whoever only uses the kiosk cannot lift it, not even signed in at it.
    assert_eq!(set_kiosk(&bia_t, true, None).await, StatusCode::FORBIDDEN);
    assert_eq!(set_kiosk(&bia_t, true, Some(Here::View)).await, StatusCode::FORBIDDEN);

    // Both off: still refused (the account's reason first).
    assert_eq!(set_user(&root_t, bia.id, false).await.status(), StatusCode::OK);
    let (status, body) = ticket(&bia_t, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains(NO_CONNECT_ACCOUNT), "{body}");

    // Both on again: allowed from the kiosk too.
    assert_eq!(set_user(&root_t, bia.id, true).await.status(), StatusCode::OK);
    assert_eq!(set_kiosk(&ana_t, true, None).await, StatusCode::OK);
    assert_eq!(ticket(&bia_t, true).await.0, StatusCode::OK);
}

#[test]
fn old_databases_keep_everything_allowed() {
    let db = Db::memory().unwrap();
    let u = db.add_user("ana@example.com", false).unwrap();
    assert!(u.can_connect);
    let (m, _) = db.register_machine(u.id, &"ab".repeat(32), "PC", "linux", Visibility::Private).unwrap();
    assert!(m.opens_sessions);
}
