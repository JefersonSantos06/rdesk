//! Setting AI agents up from one place, end to end: a real rdesk-server and a registered host
//! whose own switch for agents is off. `rdesk mcp` starts with the key saved on this computer
//! (no key in its environment) and offers only `list_computers`. The host is turned on for
//! agents from the app's side, through a short session (no restart), the server hears it at
//! once, `rdesk mcp` tells its client the tools changed, and the agent's command runs.
#![cfg(all(feature = "host", feature = "client"))]

use std::process::Stdio;
use std::time::Duration;

use rdesk_common::account::{Api, Session};
use rdesk_common::config::{self, HostConfig};
use rdesk_proto::api::{NewAgentKey, PROFILE_CONTROL, UpdateMachine, UserInfo, Visibility};
use rdesk_server::config::{ServerConfig, Tls};
use rdesk_server::db::Db;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn wait_for<F: std::future::Future<Output = bool>>(what: &str, mut f: impl FnMut() -> F) {
    for _ in 0..300 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The MCP client side: JSON-RPC messages, one per line; notifications are kept.
struct Client {
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next: u64,
    notifications: Vec<String>,
}

impl Client {
    async fn send(&mut self, msg: Value) {
        let mut line = serde_json::to_vec(&msg).unwrap();
        line.push(b'\n');
        self.stdin.write_all(&line).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn read(&mut self, during: &str) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(120), self.stdout.read_line(&mut line))
            .await
            .unwrap_or_else(|_| panic!("no answer during {during}"))
            .unwrap();
        assert!(n > 0, "rdesk mcp closed its output (during {during})");
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
        if v.get("id").is_none()
            && let Some(m) = v["method"].as_str()
        {
            self.notifications.push(m.to_string());
        }
        v
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
        loop {
            let v = self.read(method).await;
            if v["id"] == json!(id) {
                assert!(v.get("error").is_none(), "{method}: {v}");
                return v["result"].clone();
            }
        }
    }

    async fn tools(&mut self) -> Vec<String> {
        let tools = self.request("tools/list", json!({})).await;
        tools["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str().map(String::from)).collect()
    }

    async fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let r = self.request("tools/call", json!({ "name": tool, "arguments": args })).await;
        let text = r["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect();
        (r["isError"].as_bool().unwrap_or(false), text)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_are_set_up_from_one_place() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary; set before any thread reads the environment.
    unsafe {
        std::env::set_var("RDESK_CONFIG_DIR", dir.path().join("host"));
        std::env::remove_var("RDESK_HOST_DIR");
    }

    // The server, with Ana.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let server_url = format!("http://127.0.0.1:{port}");
    let db = Db::open(&dir.path().join("rdesk.db")).unwrap();
    let ana = db.add_user("ana@example.com", true).unwrap();
    let (ana_token, ana_exp) = db.create_session(ana.id, "ana-laptop").unwrap();
    let cfg = ServerConfig {
        name: "Lab".into(),
        public_url: server_url.clone(),
        listen: format!("127.0.0.1:{port}"),
        tls: Tls::None,
        ..Default::default()
    };
    let _server =
        rdesk_server::start_with(cfg, db.clone(), iroh_base::SecretKey::generate(), dir.path()).await.unwrap();
    let relay = format!("{server_url}/");

    // The Mac: registered by Ana; its own switch for agents is off (the default).
    rdesk_host::admin::ensure_initialized().unwrap();
    config::ensure_host_dir().unwrap();
    let ana_session = Session {
        server: server_url.clone(),
        token: ana_token.clone(),
        expires_at: ana_exp,
        user: UserInfo { id: ana.id, email: ana.email.clone(), name: String::new(), is_admin: true, can_connect: true },
        relay_url: relay.clone(),
        server_name: "Lab".into(),
    };
    let mac = rdesk_host::admin::register(&ana_session, "Mac", Visibility::Private).await.unwrap();
    let _host = tokio::spawn(rdesk_host::run(rdesk_host::RunOpts {
        port: Some(0),
        fake_capture: true,
        fake_input: true,
        ..Default::default()
    }));
    let api = Api::new(&server_url, Some(ana_token)).unwrap();
    wait_for("the Mac online, refusing agents", || async {
        api.machines().await.unwrap().iter().any(|m| m.id == mac.machine_id && m.online && m.agents_known)
    })
    .await;
    // Saving the key in the app turns agents on, on the server, for the computers she manages.
    api.update_machine(mac.machine_id, &UpdateMachine { agent_profile: Some(PROFILE_CONTROL), ..Default::default() })
        .await
        .unwrap();
    let created = api
        .create_agent_key(&NewAgentKey {
            name: "Claude".into(),
            machines: vec![mac.machine_id],
            expires_in_days: 1,
            groups: vec![],
        })
        .await
        .unwrap();

    // "Use on this computer": the key saved where `rdesk mcp` looks, and no key in its
    // environment (the settings of any MCP client).
    let agent_dir = dir.path().join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(agent_dir.join(config::AGENT_KEY_FILE), &created.key).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_rdesk"))
        .arg("mcp")
        .env_remove("RDESK_AGENT_KEY")
        .env_remove("RDESK_AGENT_KEY_FILE")
        .env("RDESK_CONFIG_DIR", &agent_dir)
        .env_remove("RDESK_HOST_DIR")
        .env("RUST_LOG", "warn,rdesk=info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut c = Client {
        stdin: child.stdin.take().unwrap(),
        stdout: BufReader::new(child.stdout.take().unwrap()),
        next: 0,
        notifications: Vec::new(),
    };
    let init = c
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            }),
        )
        .await;
    assert_eq!(init["capabilities"]["tools"]["listChanged"], true, "{init}");
    c.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
    // The Mac refuses agents still: nothing but the listing.
    assert_eq!(c.tools().await, vec!["list_computers".to_string()]);

    // "Turn on there": a short session of Ana's to the Mac turns its own switch on.
    let m = api.machines().await.unwrap().into_iter().find(|m| m.id == mac.machine_id).unwrap();
    assert!(m.agent_cap.is_none());
    assert!(rdesk_client::agents::may_switch(&m), "full control is enough");
    let cap = rdesk_client::agents::allow_agents(&ana_session, &m, true).await.unwrap();
    assert!(cap.is_some_and(|p| p.has(rdesk_proto::Perm::Terminal)), "{cap:?}");
    // Kept for the next start, and the server hears it without the host restarting.
    let saved: HostConfig = config::load_toml(config::HOST_CONFIG).unwrap();
    assert!(saved.agents.allow);
    wait_for("the server to see the Mac accept agents", || async {
        api.machines().await.unwrap().iter().any(|m| m.id == mac.machine_id && m.agent_cap.is_some())
    })
    .await;

    // The client is told to list the tools again (on its next call here; on its own within
    // half a minute), and the agent gets in.
    let (err, list) = c.call("list_computers", json!({})).await;
    assert!(!err && list.contains("\"Mac\""), "{list}");
    let mut told = c.notifications.iter().any(|n| n == "notifications/tools/list_changed");
    for _ in 0..50 {
        if told {
            break;
        }
        // Whatever comes next, a ping's answer included.
        c.request("ping", json!({})).await;
        told = c.notifications.iter().any(|n| n == "notifications/tools/list_changed");
    }
    assert!(told, "no tools/list_changed: {:?}", c.notifications);
    assert!(c.tools().await.contains(&"run_command".to_string()));
    let (err, out) = c.call("run_command", json!({ "computer": "Mac", "command": "echo hello-agent" })).await;
    assert!(!err, "{out}");
    assert!(out.contains("hello-agent"), "{out}");
    drop(c);
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
}
