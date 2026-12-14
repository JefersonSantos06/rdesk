//! `rdesk mcp` end to end: a real rdesk-server, a registered host that allows AI agents, and
//! the MCP server driven over standard input and output as an agent's client would. It
//! starts, lists its tools, runs a command on the computer whose switch is on, is refused on
//! one whose switch is off, loses a computer taken off its key (and gets it back), and is
//! refused everywhere once its key is revoked.
#![cfg(all(feature = "host", feature = "client"))]

use std::process::Stdio;
use std::time::Duration;

use rdesk_common::account::{Api, Session};
use rdesk_common::config::{self, AgentsConfig, HostConfig};
use rdesk_proto::api::{EditAgentKey, NewAgentKey, PROFILE_CONTROL, UpdateMachine, UserInfo, Visibility};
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

/// The MCP client side: JSON-RPC messages, one per line.
struct Client {
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next: u64,
}

impl Client {
    async fn send(&mut self, msg: Value) {
        let mut line = serde_json::to_vec(&msg).unwrap();
        line.push(b'\n');
        self.stdin.write_all(&line).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
        loop {
            let mut line = String::new();
            let n = tokio::time::timeout(Duration::from_secs(120), self.stdout.read_line(&mut line))
                .await
                .unwrap_or_else(|_| panic!("no answer to {method}"))
                .unwrap();
            assert!(n > 0, "rdesk mcp closed its output (during {method})");
            let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
            if v["id"] == json!(id) {
                assert!(v.get("error").is_none(), "{method}: {v}");
                return v["result"].clone();
            }
        }
    }

    /// A tool's result: whether it failed, and its text.
    async fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let r = self.request("tools/call", json!({ "name": tool, "arguments": args })).await;
        let text = r["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect();
        (r["isError"].as_bool().unwrap_or(false), text)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_reaches_only_what_it_was_given() {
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

    // This computer is the VM: registered by Ana, and it allows agents itself.
    rdesk_host::admin::ensure_initialized().unwrap();
    config::ensure_host_dir().unwrap();
    let host_cfg = HostConfig {
        agents: AgentsConfig { allow: true, ..Default::default() },
        ..config::load_toml(config::HOST_CONFIG).unwrap()
    };
    config::save_toml(config::HOST_CONFIG, &host_cfg).unwrap();
    let ana_session = Session {
        server: server_url.clone(),
        token: ana_token.clone(),
        expires_at: ana_exp,
        user: UserInfo { id: ana.id, email: ana.email.clone(), name: String::new(), is_admin: true, can_connect: true },
        relay_url: relay.clone(),
        server_name: "Lab".into(),
    };
    let vm = rdesk_host::admin::register(&ana_session, "VM", Visibility::Private).await.unwrap();
    let _host = tokio::spawn(rdesk_host::run(rdesk_host::RunOpts {
        port: Some(0),
        fake_capture: true,
        fake_input: true,
        ..Default::default()
    }));
    // Another computer of hers, where agents stay off (the default).
    let (other, _) = db.register_machine(ana.id, &"ab".repeat(32), "Laptop", "windows", Visibility::Private).unwrap();

    let api = Api::new(&server_url, Some(ana_token)).unwrap();
    wait_for("the host online, saying it allows agents", || async {
        api.machines().await.unwrap().iter().any(|m| m.id == vm.machine_id && m.online && m.agent_cap.is_some())
    })
    .await;
    // Agents on for the VM, on the server too.
    let m = api
        .update_machine(vm.machine_id, &UpdateMachine { agent_profile: Some(PROFILE_CONTROL), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(m.agent_profile, PROFILE_CONTROL);

    // Her key for both computers.
    let created = api
        .create_agent_key(&NewAgentKey {
            name: "CI".into(),
            machines: vec![vm.machine_id, other.id],
            expires_in_days: 1,
            groups: vec![],
        })
        .await
        .unwrap();
    assert!(created.key.starts_with(rdesk_proto::api::AGENT_KEY_PREFIX));

    // `rdesk mcp`, as Claude Code starts it: the key in its environment.
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_rdesk"))
        .arg("mcp")
        .env("RDESK_AGENT_KEY", &created.key)
        .env("RDESK_CONFIG_DIR", dir.path().join("agent"))
        .env_remove("RDESK_HOST_DIR")
        .env("RUST_LOG", "warn,rdesk=info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut c =
        Client { stdin: child.stdin.take().unwrap(), stdout: BufReader::new(child.stdout.take().unwrap()), next: 0 };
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
    assert_eq!(init["serverInfo"]["name"], "rdesk");
    c.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;

    let tools = c.request("tools/list", json!({})).await;
    let names: Vec<&str> = tools["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    for t in ["list_computers", "run_command", "shell_open", "read_file", "write_file", "screenshot", "click"] {
        assert!(names.contains(&t), "{t} missing from {names:?}");
    }

    let (err, list) = c.call("list_computers", json!({})).await;
    assert!(!err, "{list}");
    assert!(list.contains("\"VM\"") && list.contains("\"Laptop\""), "{list}");

    // A command on the VM: its output and exit code.
    let (err, out) = c.call("run_command", json!({ "computer": "VM", "command": "echo hello-agent" })).await;
    assert!(!err, "{out}");
    let ran: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(ran["exit_code"], 0, "{out}");
    assert!(ran["stdout"].as_str().unwrap().contains("hello-agent"), "{out}");
    // One that runs too long is stopped.
    let slow = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
    let (err, out) = c.call("run_command", json!({ "computer": "VM", "command": slow, "timeout_secs": 2 })).await;
    assert!(!err, "{out}");
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["timed_out"], true, "{out}");
    // Files: written there, then read back.
    let path = dir.path().join("from-agent.txt").display().to_string();
    let (err, out) =
        c.call("write_file", json!({ "computer": "VM", "path": path, "content": "written by an agent" })).await;
    assert!(!err, "{out}");
    let (err, out) = c.call("read_file", json!({ "computer": "VM", "path": path })).await;
    assert!(!err && out == "written by an agent", "{out}");
    // The host shows the agent's session.
    wait_for("the VM to report a session", || async {
        api.machines().await.unwrap().iter().any(|m| m.id == vm.machine_id && m.in_session)
    })
    .await;

    // The laptop's switch is off: refused.
    let (err, out) = c.call("run_command", json!({ "computer": "Laptop", "command": "echo no" })).await;
    assert!(err, "{out}");
    assert!(out.contains("off"), "{out}");

    // The VM taken off the key (same key): refused there, and its session ends.
    let both = EditAgentKey { machines: vec![vm.machine_id, other.id], groups: vec![] };
    let k = api
        .update_agent_key(created.info.id, &EditAgentKey { machines: vec![other.id], groups: vec![] })
        .await
        .unwrap();
    assert_eq!(k.machines.len(), 1);
    let (err, out) = c.call("run_command", json!({ "computer": "VM", "command": "echo gone" })).await;
    assert!(err, "{out}");
    assert!(out.contains("does not reach"), "{out}");
    wait_for("the VM's agent session to end once off the key", || async {
        api.machines().await.unwrap().iter().any(|m| m.id == vm.machine_id && !m.in_session)
    })
    .await;
    // Put back: it works again, with the same key.
    api.update_agent_key(created.info.id, &both).await.unwrap();
    let (err, out) = c.call("run_command", json!({ "computer": "VM", "command": "echo back" })).await;
    assert!(!err, "{out}");
    assert!(out.contains("back"), "{out}");

    // Revoked: refused at once, and the VM's session ends.
    api.revoke_agent_key(created.info.id).await.unwrap();
    let (err, out) = c.call("run_command", json!({ "computer": "VM", "command": "echo again" })).await;
    assert!(err, "{out}");
    assert!(out.contains("not valid"), "{out}");
    wait_for("the VM's agent session to end", || async {
        api.machines().await.unwrap().iter().any(|m| m.id == vm.machine_id && !m.in_session)
    })
    .await;
    drop(c);
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
}
