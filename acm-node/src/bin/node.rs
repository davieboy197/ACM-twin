//! `node` — a real ACM Twin node on iroh.
//!
//! This is the program Phase 1 was missing: two real machines (or two
//! processes on one machine) find each other and pass a task, over a
//! QUIC connection whose identity is the Twin key.
//!
//! Usage:
//! ```text
//! node listen [port]                          wait for tasks (port 0 = any free port)
//! node send <endpoint-id> <socket-addr> <task words...>
//! ```
//!
//! Identity: the node's Twin key lives in a key file — `twin.key` in
//! the current directory, or the path in `$ACM_TWIN_KEY`. The file
//! holds 64 raw bytes: the Twin signing seed (32) + recovery seed
//! (32), written with mode 0600. Each machine MUST have its own key
//! file: two nodes sharing one file have the same endpoint id (the
//! same Twin) and cannot dial each other. The file is a prototype
//! store — it holds private keys in the clear, like the Phase 0 Twin
//! export. Production must use the OS keychain.
//!
//! Pairing, per connection (OpenDrop/TentaFlow pattern, on the
//! existing types):
//! 1. The sender opens a channel and says hello with its endpoint id.
//! 2. The listener shows a fresh 6-digit pairing code on its screen
//!    and sends a 32-byte nonce challenge.
//! 3. The sender asks the user to type the code it sees on the
//!    listener's screen, signs the nonce with its Twin key
//!    (`SignedHandshake`), and sends code + handshake.
//! 4. The listener checks the code, verifies the handshake, and
//!    checks the handshake's device id is the same key as the
//!    TLS-authenticated endpoint id. Only then does it run the task.
//!
//! The task: the sender's words become one Private task. The listener
//! routes it with the existing routing rules — a Private task only
//! ever goes to a paired device — and runs it locally with the local
//! AI backend, then replies with the result as JSON. One task per
//! connection; run `send` again for another task.
//!
//! Local-only: relays are disabled (see `acm-net/src/transport.rs`),
//! so the sender must be given the listener's socket address
//! (`listen` prints it, plus a ready-to-paste dial address).
//!
//! Sync (`sync-listen` / `sync-send`): the same transport carries
//! Twin Memory sync (Loro CRDT, `acm-twin::sync`). A sync peer must
//! already be paired — `listen` records every successfully paired
//! peer in `paired.json` next to the key file — and must not be
//! revoked (checked against the local Twin Memory store). Sync
//! state lives in `twin-memory.loro` (a Loro snapshot); the plain
//! JSON memory store stays the default fallback, per the sync
//! module's honest limits. Like everything else here, a live sync
//! is unproven in this sandbox (UDP is blocked); run it on real
//! hardware with `ACM_NET_LIVE=1` tests as the guide.
//!
//! A2A (`a2a-card` / `a2a-listen` / `a2a-send`): the Twin's A2A
//! Agent Card (A2A v1.0, `acm-twin::a2a`), signed by the Twin key,
//! and one A2A task exchange over the same iroh channel. The
//! listener sends its signed card as the first frame after pairing;
//! the sender verifies the card (the `kid` must be the peer's
//! endpoint id) before sending a `SendMessage` JSON-RPC request,
//! and the listener answers with a completed (or failed) Task.
//! The exchange is JSON-RPC 2.0 over iroh frames — no HTTPS, no
//! central server. A live two-machine A2A exchange is unproven in
//! this sandbox, like the rest of the live transport; the
//! round-trip is covered in-process by the `acm-twin` tests.
//!
//! MCP (`mcp-serve`): the Twin as an MCP server over stdio
//! (`acm-ai::mcp`, protocol 2025-06-18), with the real signed
//! Twin Memory store and the real attestation verifier wired in
//! (`mcp_wiring.rs`). Paired device ids for the Twin gate come
//! from `$ACM_MCP_PAIRED_DEVICES` (comma-separated hex device
//! ids); with it unset, every caller is untrusted and only
//! public work runs. Memory written over MCP is saved to
//! `twin-memory.json` after each line.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use acm_ai::{run_ai_task, AiKind, AiTask, LocalBackend};
use acm_core::{fresh_nonce, Capability, DeviceId, KnownDevice, SignedHandshake, Task, TrustLevel};
use acm_net::{EndpointId, FramedChannel, IrohTransport, PairingSession};
use acm_twin::revocation::RevocationList;
use acm_twin::sync::{FrameTransport, SyncError, SyncedMemory};
use acm_twin::{
    build_send_message_request, parse_send_message_response, sign_agent_card, verify_signed_card,
    A2aMessage, A2aServer, AgentCard, PairedDevice, SignedAgentCard, TwinContext, TwinId,
    TwinIdentity, TwinMemoryStore, TwinProfile,
};
use serde_json::json;

#[path = "mcp_wiring/mod.rs"]
mod mcp_wiring;

// --- BEGIN: UI subcommand (workstream 2, v0.1.0) ---
// The local web UI lives in `src/http.rs` (plus static assets in
// `acm-node/ui/`). It is a child module of this binary so it can reuse
// the pairing, key and store helpers above. Nothing else in this file
// was restructured for it.
// --- END: UI subcommand (workstream 2, v0.1.0) ---
#[path = "../http.rs"]
mod http;

const KEY_BYTES: usize = 64;

/// Path of the Twin key file: `$ACM_TWIN_KEY`, else `twin.key` here.
fn key_path() -> PathBuf {
    std::env::var("ACM_TWIN_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("twin.key"))
}

/// Load the Twin keypair from `path`, or create and save a new one.
/// File format: 64 raw bytes, signing seed then recovery seed.
fn load_or_create_twin(path: &Path) -> Result<TwinIdentity, String> {
    if path.exists() {
        let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if bytes.len() != KEY_BYTES {
            return Err(format!(
                "key file {} is {} bytes, expected {KEY_BYTES} (signing + recovery seeds)",
                path.display(),
                bytes.len()
            ));
        }
        let signing: [u8; 32] = bytes[0..32].try_into().unwrap();
        let recovery: [u8; 32] = bytes[32..64].try_into().unwrap();
        TwinIdentity::from_private_keys(&signing, &recovery)
            .map_err(|e| format!("key file {} is not a valid Twin key: {e}", path.display()))
    } else {
        let twin = TwinIdentity::generate();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        let mut bytes = Vec::with_capacity(KEY_BYTES);
        bytes.extend_from_slice(&twin.signing_private_key_bytes());
        bytes.extend_from_slice(&twin.recovery_private_key_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
            file.write_all(&bytes)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        #[cfg(not(unix))]
        {
            fs::write(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        println!("new Twin key saved to {} (mode 0600)", path.display());
        Ok(twin)
    }
}

/// The address this machine would use to reach the internet, without
/// sending anything. Used only to print a dialable LAN address.
fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// First socket address the transport is listening on, if any.
fn first_ip_addr(transport: &IrohTransport) -> Option<SocketAddr> {
    transport
        .local_addr()
        .ip_addrs()
        .next()
        .map(|a| SocketAddr::new(a.ip(), a.port()))
}

fn usage() -> ! {
    eprintln!("usage:");
    eprintln!(
        "  node listen [port]                         wait for tasks (port 0 = any free port)"
    );
    eprintln!("  node send <endpoint-id> <socket-addr> <task words...>");
    eprintln!(
        "  node sync-listen [port]                  wait for memory sync (paired peers only)"
    );
    eprintln!("  node sync-send <endpoint-id> <socket-addr>");
    eprintln!(
        "  node a2a-card                             print this Twin's signed A2A Agent Card"
    );
    eprintln!(
        "  node a2a-listen [port]                   wait for A2A task exchanges (paired peers)"
    );
    eprintln!("  node a2a-send <endpoint-id> <socket-addr> <message words...>");
    eprintln!("  node mcp-serve                           Twin as MCP server on stdio");
    // --- BEGIN: UI subcommand (workstream 2, v0.1.0) ---
    eprintln!(
        "  node ui [port]                             local web app (default 127.0.0.1:8080)"
    );
    eprintln!("                                             ACM_UI_HOST=0.0.0.0 to reach it from the home network");
    // --- END: UI subcommand (workstream 2, v0.1.0) ---
    eprintln!();
    eprintln!("Twin key file: $ACM_TWIN_KEY, else ./twin.key (created on first run).");
    eprintln!("Paired peers: $ACM_TWIN_PAIRED, else ./paired.json (written by listen).");
    eprintln!("Sync snapshot: $ACM_TWIN_SYNC_SNAPSHOT, else ./twin-memory.loro.");
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("listen") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => 0,
            };
            run_listen(port).await
        }
        Some("send") => {
            if args.len() < 4 {
                usage();
            }
            let peer_id = match args[1].parse::<EndpointId>() {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("bad endpoint id '{}': {e}", args[1]);
                    usage();
                }
            };
            let addr = match args[2].parse::<SocketAddr>() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("bad socket address '{}': {e}", args[2]);
                    usage();
                }
            };
            run_send(peer_id, addr, args[3..].join(" ")).await
        }
        Some("sync-listen") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => 0,
            };
            run_sync_listen(port).await
        }
        Some("sync-send") => {
            if args.len() < 3 {
                usage();
            }
            let peer_id = match args[1].parse::<EndpointId>() {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("bad endpoint id '{}': {e}", args[1]);
                    usage();
                }
            };
            let addr = match args[2].parse::<SocketAddr>() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("bad socket address '{}': {e}", args[2]);
                    usage();
                }
            };
            run_sync_send(peer_id, addr).await
        }
        Some("a2a-card") => run_a2a_card(),
        Some("a2a-listen") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => 0,
            };
            run_a2a_listen(port).await
        }
        Some("a2a-send") => {
            if args.len() < 4 {
                usage();
            }
            let peer_id = match args[1].parse::<EndpointId>() {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("bad endpoint id '{}': {e}", args[1]);
                    usage();
                }
            };
            let addr = match args[2].parse::<SocketAddr>() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("bad socket address '{}': {e}", args[2]);
                    usage();
                }
            };
            run_a2a_send(peer_id, addr, args[3..].join(" ")).await
        }
        Some("mcp-serve") => run_mcp_serve(),
        // --- BEGIN: UI subcommand (workstream 2, v0.1.0) ---
        Some("ui") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => http::ui_port_from_env(),
            };
            http::run_ui(port, http::ui_host_from_env()).await
        }
        // --- END: UI subcommand (workstream 2, v0.1.0) ---
        _ => usage(),
    };
    if let Err(e) = result {
        eprintln!("node: {e}");
        std::process::exit(1);
    }
}

/// The devices the listener routes between: itself (paired) and a
/// much stronger stranger (untrusted). Mirrors the demo: a Private
/// task must never go to the stranger, however fast it is.
fn known_devices(self_id: &str) -> Vec<KnownDevice> {
    vec![
        KnownDevice {
            id: DeviceId("stranger".into()),
            trust: TrustLevel::Untrusted,
            capability: Capability {
                device_name: "stranger".into(),
                cpu_cores: 64,
                ram_gb: 128.0,
                has_npu: true,
                battery_percent: None,
                plugged_in: true,
            },
        },
        KnownDevice {
            id: DeviceId(self_id.into()),
            trust: TrustLevel::Paired,
            capability: Capability {
                device_name: "this-node".into(),
                cpu_cores: 8,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        },
    ]
}

async fn run_listen(port: u16) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let twin_id = twin.twin_id().0.clone();
    let transport = IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port)
        .await
        .map_err(|e| e.to_string())?;
    println!("ACM node listening");
    println!("  endpoint id (= Twin id): {}", transport.endpoint_id_hex());
    println!("  relays: disabled (local-only)");
    if let Some(addr) = first_ip_addr(&transport) {
        println!("  listening on: {addr}");
        println!(
            "  dial from localhost: node send {} 127.0.0.1:{}",
            transport.endpoint_id_hex(),
            addr.port()
        );
        if let Some(lan) = lan_ip() {
            println!(
                "  dial from the LAN:   node send {} {}:{}",
                transport.endpoint_id_hex(),
                lan,
                addr.port()
            );
        }
    }
    println!("  waiting for connections (Ctrl-C to stop)…");

    loop {
        let mut channel = match transport.accept_channel().await {
            Ok(ch) => ch,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let remote = channel.remote_id();
        println!("\nconnection from {remote}");

        // 1–3. Hello, pairing code + nonce, auth. Shared with
        //    `a2a-listen`; see `listener_pair`.
        let remote = match listener_pair(&mut channel, remote).await {
            Ok(remote) => remote,
            Err(_) => continue,
        };
        note_paired(&paired_path(), &remote.to_string());

        // 4. One task, routed by the existing rules, run locally.
        let task_frame = match channel.recv_frame().await {
            Ok(Some(frame)) => frame,
            _ => {
                println!("  peer went away before the task");
                continue;
            }
        };
        let task: Task = match serde_json::from_slice(&task_frame) {
            Ok(t) => t,
            Err(e) => {
                let _ = channel
                    .send_frame(
                        json!({"status":"error","reason":format!("bad task: {e}")})
                            .to_string()
                            .as_bytes(),
                    )
                    .await;
                println!("  bad task JSON: {e}");
                continue;
            }
        };
        println!("  task {} (private): {}", task.id, task.payload);
        let known = known_devices(&twin_id);
        let ai = AiTask {
            id: task.id.clone(),
            prompt: task.payload.clone(),
            sensitivity: task.sensitivity,
            kind: AiKind::Summarise,
            model: None,
        };
        match run_ai_task(&ai, &known, &LocalBackend) {
            Ok(result) => {
                println!("  ran on {}: {}", result.device.0, result.output);
                let _ = channel
                    .send_frame(
                        json!({"status":"ok","ran_on":result.device.0,"output":result.output})
                            .to_string()
                            .as_bytes(),
                    )
                    .await;
            }
            Err(e) => {
                println!("  task refused by routing: {e}");
                let _ = channel
                    .send_frame(
                        json!({"status":"error","reason":e.to_string()})
                            .to_string()
                            .as_bytes(),
                    )
                    .await;
            }
        }
        let _ = channel.finish();
    }
}

/// Check the auth frame: pairing code, handshake signature, and the
/// binding between the handshake and the TLS-authenticated peer.
fn authenticate(session: &PairingSession, auth: &[u8], remote: &EndpointId) -> serde_json::Value {
    let v: serde_json::Value = match serde_json::from_slice(auth) {
        Ok(v) => v,
        Err(e) => return json!({"status":"rejected","reason":format!("bad auth JSON: {e}")}),
    };
    let code = v.get("code").and_then(|c| c.as_str()).unwrap_or("");
    if let Err(e) = session.confirm(code) {
        return json!({"status":"rejected","reason":format!("pairing code: {e}")});
    }
    let handshake = match parse_handshake(&v) {
        Ok(h) => h,
        Err(e) => return json!({"status":"rejected","reason":e}),
    };
    if let Err(e) = PairingSession::verify_handshake(&handshake) {
        return json!({"status":"rejected","reason":format!("handshake: {e}")});
    }
    if handshake.device_id.0 != remote.to_string() {
        return json!({"status":"rejected","reason":"handshake device id is not the authenticated endpoint id"});
    }
    json!({"status":"ok"})
}

fn parse_handshake(v: &serde_json::Value) -> Result<SignedHandshake, String> {
    let device_id = v
        .get("device_id")
        .and_then(|d| d.as_str())
        .ok_or("auth has no device_id")?;
    let public_key: Vec<u8> =
        serde_json::from_value(v.get("public_key").ok_or("auth has no public_key")?.clone())
            .map_err(|_| "auth public_key is not a byte array")?;
    let nonce: Vec<u8> = serde_json::from_value(v.get("nonce").ok_or("auth has no nonce")?.clone())
        .map_err(|_| "auth nonce is not a byte array")?;
    let signature: Vec<u8> =
        serde_json::from_value(v.get("signature").ok_or("auth has no signature")?.clone())
            .map_err(|_| "auth signature is not a byte array")?;
    Ok(SignedHandshake {
        device_id: DeviceId(device_id.to_string()),
        public_key: public_key
            .try_into()
            .map_err(|_| "auth public_key is not 32 bytes")?,
        nonce: nonce.try_into().map_err(|_| "auth nonce is not 32 bytes")?,
        signature,
    })
}

/// The listener side of pairing, shared by `listen` and
/// `a2a-listen`: hello check, fresh pairing code + nonce, then
/// code + signed handshake. Prints stage diagnostics itself and
/// returns the authenticated remote id on success; callers just
/// `continue` on `Err`.
async fn listener_pair(
    channel: &mut FramedChannel,
    remote: EndpointId,
) -> Result<EndpointId, String> {
    // 1. Hello: the sender states its id; it must match the
    //    TLS-authenticated endpoint id.
    let hello = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            println!("  peer went away before hello");
            return Err("peer went away before hello".into());
        }
        Err(e) => {
            println!("  hello read failed: {e}");
            return Err(format!("hello read failed: {e}"));
        }
    };
    let hello_id = serde_json::from_slice::<serde_json::Value>(&hello)
        .ok()
        .and_then(|v| v.get("hello")?.as_str().map(String::from));
    if hello_id.as_deref() != Some(remote.to_string().as_str()) {
        let _ = channel
            .send_frame(
                json!({"status":"rejected","reason":"hello id does not match the authenticated endpoint id"})
                    .to_string()
                    .as_bytes(),
            )
            .await;
        println!("  rejected: hello id {hello_id:?} != authenticated {remote}");
        return Err("hello id does not match the authenticated endpoint id".into());
    }

    // 2. Fresh pairing code for this connection, and a nonce.
    let session = PairingSession::start();
    println!(
        "  pairing code (type it on the sender): {}",
        session.code_display()
    );
    let nonce = fresh_nonce();
    if channel.send_frame(&nonce).await.is_err() {
        println!("  could not send the nonce challenge");
        return Err("could not send the nonce challenge".into());
    }

    // 3. Auth: code + signed handshake over the nonce.
    let auth = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        _ => {
            println!("  peer went away before auth");
            return Err("peer went away before auth".into());
        }
    };
    let reply = authenticate(&session, &auth, &remote);
    let authed = reply["status"] == "ok";
    if channel
        .send_frame(reply.to_string().as_bytes())
        .await
        .is_err()
    {
        println!("  could not send the auth result");
        return Err("could not send the auth result".into());
    }
    if !authed {
        let reason = reply["reason"].as_str().unwrap_or("?");
        println!("  rejected: {reason}");
        return Err(reason.to_string());
    }
    println!("  paired with {remote}");
    Ok(remote)
}

/// The sender side of pairing, shared by `send` and `a2a-send`:
/// hello, nonce challenge, then the user types the code shown on
/// the listener and we prove we hold the Twin key.
async fn sender_pair(channel: &mut FramedChannel, twin: &TwinIdentity) -> Result<(), String> {
    let twin_id = twin.twin_id().0.clone();

    // 1. Hello with our id.
    channel
        .send_frame(json!({"hello": twin_id}).to_string().as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    // 2. Nonce challenge, then ask the user for the code on the
    //    listener's screen.
    let nonce = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) if frame.len() == 32 => frame,
        Some(_) => return Err("listener sent a bad nonce challenge".into()),
        None => return Err("listener closed the connection".into()),
    };
    print!("pairing code shown on the listener: ");
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let code = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map(|_| line.trim().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    // 3. Auth: code + handshake proving we hold the Twin key.
    let nonce32: [u8; 32] = nonce.try_into().unwrap();
    let handshake = SignedHandshake {
        device_id: DeviceId(twin_id.clone()),
        public_key: twin.public_key_bytes(),
        nonce: nonce32,
        signature: twin.sign_bytes(&nonce32),
    };
    channel
        .send_frame(
            json!({
                "code": code,
                "device_id": handshake.device_id.0,
                "public_key": handshake.public_key.to_vec(),
                "nonce": handshake.nonce.to_vec(),
                "signature": handshake.signature,
            })
            .to_string()
            .as_bytes(),
        )
        .await
        .map_err(|e| e.to_string())?;

    let auth_result = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection during pairing".into()),
    };
    let auth_json: serde_json::Value =
        serde_json::from_slice(&auth_result).map_err(|e| format!("bad auth reply: {e}"))?;
    if auth_json["status"] != "ok" {
        return Err(format!(
            "pairing rejected: {}",
            auth_json["reason"].as_str().unwrap_or("?")
        ));
    }
    Ok(())
}

// ── A2A: signed Agent Card + one task exchange ──────────────────────
//
// The card is derived from this Twin's signed manifest (see
// `acm-twin::a2a`). `a2a-card` prints it. `a2a-listen` pairs as
// usual, then sends its signed card as the first frame and answers
// one `SendMessage` JSON-RPC request per connection with a Task
// run by the local AI backend. `a2a-send` pairs, verifies the
// card against the peer's authenticated endpoint id, then sends
// one `SendMessage` and prints the Task. One exchange per
// connection; run `a2a-send` again for another task.

/// Build this Twin's manifest for the card. The card only uses the
/// profile name and the Twin id, so the context is empty and no
/// devices are listed; the manifest is signed and verified in the
/// usual way before the card is derived from it.
fn twin_manifest_for_card(twin: &TwinIdentity) -> Result<AgentCard, String> {
    let manifest = twin
        .sign_manifest(TwinProfile::new("Guy"), TwinContext::new(), vec![])
        .map_err(|e| e.to_string())?;
    AgentCard::from_manifest(&manifest).map_err(|e| e.to_string())
}

fn run_a2a_card() -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let card = twin_manifest_for_card(&twin)?;
    let signed = sign_agent_card(&twin, &card).map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&signed).map_err(|e| e.to_string())?
    );
    Ok(())
}

async fn run_a2a_listen(port: u16) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let twin_id = twin.twin_id().0.clone();
    let transport = IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port)
        .await
        .map_err(|e| e.to_string())?;
    println!("ACM node A2A listener");
    println!("  endpoint id (= Twin id): {}", transport.endpoint_id_hex());
    println!("  relays: disabled (local-only)");
    if let Some(addr) = first_ip_addr(&transport) {
        println!("  listening on: {addr}");
        println!(
            "  dial from localhost: node a2a-send {} 127.0.0.1:{} <message>",
            transport.endpoint_id_hex(),
            addr.port()
        );
    }
    println!("  waiting for connections (Ctrl-C to stop)…");

    loop {
        let mut channel = match transport.accept_channel().await {
            Ok(ch) => ch,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let remote = channel.remote_id();
        println!("\nconnection from {remote}");
        let remote = match listener_pair(&mut channel, remote).await {
            Ok(remote) => remote,
            Err(_) => continue,
        };
        note_paired(&paired_path(), &remote.to_string());

        // First frame after pairing: our signed Agent Card, so the
        // peer can check who it is talking to before sending a task.
        let card = match twin_manifest_for_card(&twin)
            .and_then(|card| sign_agent_card(&twin, &card).map_err(|e| e.to_string()))
        {
            Ok(signed) => signed,
            Err(e) => {
                println!("  could not build our Agent Card: {e}");
                continue;
            }
        };
        let card_bytes = match serde_json::to_vec(&card) {
            Ok(b) => b,
            Err(e) => {
                println!("  could not serialize our Agent Card: {e}");
                continue;
            }
        };
        if channel.send_frame(&card_bytes).await.is_err() {
            println!("  could not send our Agent Card");
            continue;
        }
        println!(
            "  sent signed Agent Card ({}), awaiting one A2A task",
            card.card.name
        );

        // One A2A task exchange: a JSON-RPC 2.0 SendMessage frame,
        // answered with a Task. The task runs through the same
        // routing as `listen`: Private, local backend only.
        let request_frame = match channel.recv_frame().await {
            Ok(Some(frame)) => frame,
            _ => {
                println!("  peer went away before the A2A request");
                continue;
            }
        };
        let request_text = String::from_utf8_lossy(&request_frame).into_owned();
        let twin_id_for_task = twin_id.clone();
        let mut server = A2aServer::new();
        let response = server.handle_request(&request_text, &|prompt: &str| {
            let known = known_devices(&twin_id_for_task);
            let ai = AiTask {
                id: format!(
                    "a2a-{}",
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0)
                ),
                prompt: prompt.to_string(),
                sensitivity: acm_core::Sensitivity::Private,
                kind: AiKind::Summarise,
                model: None,
            };
            run_ai_task(&ai, &known, &LocalBackend)
                .map(|r| r.output)
                .map_err(|e| e.to_string())
        });
        println!("  A2A task answered");
        if channel.send_frame(response.as_bytes()).await.is_err() {
            println!("  could not send the A2A response");
            continue;
        }
        let _ = channel.finish();
    }
}

async fn run_a2a_send(peer_id: EndpointId, addr: SocketAddr, text: String) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "our endpoint id (= Twin id): {}",
        transport.endpoint_id_hex()
    );
    println!("dialling {peer_id} at {addr} …");
    let mut channel = transport
        .open_channel(acm_net::peer_addr(peer_id, &[addr]))
        .await
        .map_err(|e| {
            format!("connect failed: {e} (is the listener running, and is the address right?)")
        })?;
    println!("connected to {peer_id}");
    sender_pair(&mut channel, &twin).await?;
    println!("paired with {peer_id}");

    // First frame after pairing: the peer's signed Agent Card.
    // It is only trusted if the signature checks out AND the `kid`
    // is the peer we just authenticated over TLS.
    let card_frame = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection before sending its Agent Card".into()),
    };
    let signed_card: SignedAgentCard = serde_json::from_slice(&card_frame)
        .map_err(|e| format!("peer sent a card that is not a signed Agent Card: {e}"))?;
    verify_signed_card(&signed_card, Some(&peer_id.to_string()))
        .map_err(|e| format!("peer's Agent Card failed verification: {e}"))?;
    println!(
        "verified Agent Card for '{}' (Twin {})",
        signed_card.card.name, peer_id
    );

    // One A2A task exchange: a SendMessage request, answered with
    // a Task.
    let message_id = format!(
        "msg-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let message = A2aMessage::user_text(&message_id, &text);
    let request = build_send_message_request(&format!("req-{message_id}"), &message)
        .map_err(|e| e.to_string())?;
    channel
        .send_frame(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let reply_frame = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection before answering".into()),
    };
    let reply_text = String::from_utf8_lossy(&reply_frame).into_owned();
    let task = parse_send_message_response(&reply_text).map_err(|e| e.to_string())?;
    println!("task {}: {:?}", task.id, task.status.state);
    println!(
        "{}",
        serde_json::to_string_pretty(&task).map_err(|e| e.to_string())?
    );
    let _ = channel.finish();
    transport.close().await;
    Ok(())
}

async fn run_send(peer_id: EndpointId, addr: SocketAddr, task_text: String) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "our endpoint id (= Twin id): {}",
        transport.endpoint_id_hex()
    );
    println!("dialling {peer_id} at {addr} …");
    let mut channel = transport
        .open_channel(acm_net::peer_addr(peer_id, &[addr]))
        .await
        .map_err(|e| {
            format!("connect failed: {e} (is the listener running, and is the address right?)")
        })?;
    println!("connected to {peer_id}");

    // 1–3. Hello, nonce, code + handshake. Shared with `a2a-send`;
    //    see `sender_pair`.
    sender_pair(&mut channel, &twin).await?;
    println!("paired with {peer_id}");

    // 4. The task: always Private — it must only run on a paired device.
    let task = Task {
        id: format!(
            "cli-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
        sensitivity: acm_core::Sensitivity::Private,
        payload: task_text,
    };
    channel
        .send_frame(
            serde_json::to_vec(&task)
                .map_err(|e| e.to_string())?
                .as_slice(),
        )
        .await
        .map_err(|e| e.to_string())?;
    let reply = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection before replying".into()),
    };
    let reply_json: serde_json::Value =
        serde_json::from_slice(&reply).map_err(|e| format!("bad reply: {e}"))?;
    println!(
        "reply: {}",
        serde_json::to_string_pretty(&reply_json).unwrap()
    );
    let _ = channel.finish();
    transport.close().await;
    Ok(())
}

// ── Sync glue: paired list, revocation gate, FrameTransport ──
//
// These are the pieces the five proposals left for the
// coordinator: the pairing this binary performs is now
// remembered, the sync commands refuse unpaired or revoked
// peers, and a `FramedChannel` is a `FrameTransport` so
// `SyncedMemory::sync_session` runs over a real iroh
// connection.

/// Path of the paired-device list: `$ACM_TWIN_PAIRED`, else
/// `paired.json` next to the Twin key file. A JSON array of
/// endpoint-id hex strings, written by `listen` after a
/// successful pairing and read by `sync-*` before syncing.
fn paired_path() -> PathBuf {
    if let Ok(p) = std::env::var("ACM_TWIN_PAIRED") {
        return PathBuf::from(p);
    }
    let mut p = key_path();
    p.set_file_name("paired.json");
    p
}

/// Path of the plain Twin Memory store: `$ACM_TWIN_MEMORY`, else
/// `twin-memory.json` next to the Twin key file. The sync gate
/// reads the revocation list from here.
fn memory_path() -> PathBuf {
    if let Ok(p) = std::env::var("ACM_TWIN_MEMORY") {
        return PathBuf::from(p);
    }
    let mut p = key_path();
    p.set_file_name("twin-memory.json");
    p
}

/// Path of the sync snapshot: `$ACM_TWIN_SYNC_SNAPSHOT`, else
/// `twin-memory.loro` next to the Twin key file. Loro snapshot
/// bytes, written after every successful sync exchange.
fn sync_snapshot_path() -> PathBuf {
    if let Ok(p) = std::env::var("ACM_TWIN_SYNC_SNAPSHOT") {
        return PathBuf::from(p);
    }
    let mut p = key_path();
    p.set_file_name("twin-memory.loro");
    p
}

fn load_paired_ids(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

fn note_paired(path: &Path, id: &str) {
    let mut ids = load_paired_ids(path);
    if ids.iter().any(|p| p == id) {
        return;
    }
    ids.push(id.to_string());
    if let Ok(json) = serde_json::to_string_pretty(&ids) {
        let _ = fs::write(path, json);
    }
}

/// Load the plain memory store if it exists, else start empty.
/// Used only for the revocation gate; sync state itself lives
/// in the snapshot file (see `load_synced`).
fn load_or_create_memory(twin: &TwinIdentity) -> Result<TwinMemoryStore, String> {
    let path = memory_path();
    if path.exists() {
        TwinMemoryStore::load(&path).map_err(|e| format!("cannot load {}: {e}", path.display()))
    } else {
        Ok(TwinMemoryStore::new(twin))
    }
}

/// Load the synced store from its snapshot file, if one exists.
fn load_synced(twin: &TwinIdentity, path: &Path) -> Result<SyncedMemory, String> {
    let mut synced = SyncedMemory::new(twin);
    if path.exists() {
        let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let report = synced
            .apply_remote_updates(&bytes, TrustLevel::Paired)
            .map_err(|e| format!("saved sync snapshot is unusable: {e}"))?;
        if !report.rejected.is_empty() {
            return Err(format!(
                "saved sync snapshot has rejected entries: {:?}",
                report.rejected
            ));
        }
    }
    Ok(synced)
}

/// The trust gate for a sync peer: the peer must already be paired
/// (recorded in paired.json by a successful `node listen` pairing)
/// and must not be revoked. Pure, so it is unit-testable. The
/// peer id is the Twin id, which is the hex of the Twin's public
/// key, so the revocation check is a key check.
fn sync_peer_allowed(
    paired: &[String],
    list: &RevocationList,
    peer_id: &str,
) -> Result<(), String> {
    if !paired.iter().any(|p| p == peer_id) {
        return Err(format!(
            "peer {peer_id} is not paired — pair it first with `node send`"
        ));
    }
    if list.is_revoked_key(peer_id) {
        return Err(format!("peer {peer_id} is revoked"));
    }
    Ok(())
}

/// The glue the sync module asked for: a `FramedChannel` wrapped so
/// it is a `FrameTransport`, letting `SyncedMemory::sync_session`
/// run over a real iroh connection. A newtype is needed because
/// neither the trait (acm-twin) nor the channel (acm-net) is
/// defined in this crate, so a direct impl would break the orphan
/// rules. Untestable live here (UDP is blocked in this sandbox);
/// the mapping itself is one line each way, and the trust gate
/// above is where the testable logic lives.
pub struct ChannelTransport(pub FramedChannel);

impl FrameTransport for ChannelTransport {
    async fn send_frame(&mut self, bytes: Vec<u8>) -> Result<(), SyncError> {
        self.0
            .send_frame(&bytes)
            .await
            .map_err(|e| SyncError::Transport(e.to_string()))
    }

    async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, SyncError> {
        self.0
            .recv_frame()
            .await
            .map_err(|e| SyncError::Transport(e.to_string()))
    }
}

async fn run_sync_listen(port: u16) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let transport = IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port)
        .await
        .map_err(|e| e.to_string())?;
    println!("ACM node sync listener");
    println!("  endpoint id (= Twin id): {}", transport.endpoint_id_hex());
    println!("  relays: disabled (local-only)");
    if let Some(addr) = first_ip_addr(&transport) {
        println!("  listening on: {addr}");
    }
    println!("  waiting for sync peers (Ctrl-C to stop)…");

    loop {
        let channel = match transport.accept_channel().await {
            Ok(ch) => ch,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let remote = channel.remote_id().to_string();
        let paired = load_paired_ids(&paired_path());
        let store = match load_or_create_memory(&twin) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  cannot load memory store: {e}");
                continue;
            }
        };
        let (list, _) = RevocationList::collect_from_store(&store, &twin.verifying_key());
        if let Err(e) = sync_peer_allowed(&paired, &list, &remote) {
            println!("  refusing sync with {remote}: {e}");
            continue;
        }
        let mut synced = match load_synced(&twin, &sync_snapshot_path()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  cannot load sync snapshot: {e}");
                continue;
            }
        };
        let mut sync_channel = ChannelTransport(channel);
        match synced
            .sync_session(&mut sync_channel, TrustLevel::Paired, false)
            .await
        {
            Ok(report) => {
                println!("  synced with {remote}: applied {:?}, conflicts {:?}, dropped_private {:?}, rejected {:?}",
                    report.applied, report.conflicts, report.dropped_private, report.rejected);
                match synced.export_snapshot() {
                    Ok(bytes) => {
                        if let Err(e) = fs::write(sync_snapshot_path(), bytes) {
                            eprintln!("  could not save sync snapshot: {e}");
                        } else {
                            println!("  saved sync snapshot ({} entries visible)", synced.len());
                        }
                    }
                    Err(e) => eprintln!("  could not export sync snapshot: {e}"),
                }
            }
            Err(e) => println!("  sync with {remote} failed: {e}"),
        }
        let _ = sync_channel.0.finish();
    }
}

async fn run_sync_send(peer_id: EndpointId, addr: SocketAddr) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let peer_hex = peer_id.to_string();
    let paired = load_paired_ids(&paired_path());
    let store = load_or_create_memory(&twin)?;
    let (list, _) = RevocationList::collect_from_store(&store, &twin.verifying_key());
    sync_peer_allowed(&paired, &list, &peer_hex)?;
    let mut synced = load_synced(&twin, &sync_snapshot_path())?;
    println!("syncing with {peer_id} (paired, not revoked) …");
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let channel = transport
        .open_channel(acm_net::peer_addr(peer_id, &[addr]))
        .await
        .map_err(|e| format!("connect failed: {e}"))?;
    let mut sync_channel = ChannelTransport(channel);
    let report = synced
        .sync_session(&mut sync_channel, TrustLevel::Paired, true)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "sync report: applied {:?}, conflicts {:?}, dropped_private {:?}, rejected {:?}",
        report.applied, report.conflicts, report.dropped_private, report.rejected
    );
    let snapshot = synced.export_snapshot().map_err(|e| e.to_string())?;
    fs::write(sync_snapshot_path(), snapshot).map_err(|e| e.to_string())?;
    println!("saved sync snapshot ({} entries visible)", synced.len());
    let _ = sync_channel.0.finish();
    transport.close().await;
    Ok(())
}

/// `mcp-serve`: the Twin as an MCP server over stdio, with the
/// real signed Twin Memory store and the real attestation
/// verifier wired in (see `mcp_wiring.rs`).
///
/// Paired device ids for the Twin gate come from
/// `$ACM_MCP_PAIRED_DEVICES` (comma-separated hex device ids).
/// The gate cares about trust, not scores, so the capability
/// recorded for each listed device is a placeholder — the real
/// capability advertisements live in the signed manifest, which
/// this node does not persist yet. With the variable unset,
/// every caller is untrusted and only public work runs.
///
/// Memory written over MCP is saved to `twin-memory.json`
/// after each line, so a restart keeps it. Revoked Twin ids
/// are read from that same store.
fn run_mcp_serve() -> Result<(), String> {
    let twin = Rc::new(load_or_create_twin(&key_path())?);
    let store = Rc::new(RefCell::new(load_or_create_memory(&twin)?));
    let paired_ids: Vec<String> = std::env::var("ACM_MCP_PAIRED_DEVICES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let devices: Vec<KnownDevice> = paired_ids
        .iter()
        .map(|id| KnownDevice {
            id: DeviceId(id.clone()),
            trust: TrustLevel::Paired,
            capability: Capability {
                device_name: id.clone(),
                cpu_cores: 1,
                ram_gb: 1.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        })
        .collect();
    let paired_devices: Vec<PairedDevice> = paired_ids
        .iter()
        .map(|id| PairedDevice::new(DeviceId(id.clone()), TrustLevel::Paired, id))
        .collect();
    let (rev_list, _rejected) =
        RevocationList::collect_from_store(&store.borrow(), &twin.verifying_key());
    let revoked: Vec<TwinId> = rev_list
        .entries()
        .values()
        .filter_map(|e| e.public_key_hex.clone())
        .map(TwinId)
        .collect();
    let mut server = mcp_wiring::wired_server(
        &twin.twin_id().0,
        devices,
        Rc::clone(&twin),
        Rc::clone(&store),
        paired_devices,
        revoked,
    );
    eprintln!(
        "mcp-serve: Twin {} — reading JSON-RPC lines on stdin",
        twin.twin_id().0
    );
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin read failed: {e}"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(reply) = server.handle_line(&line, now) {
            println!("{reply}");
        }
        let _ = store.borrow().save(&memory_path());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::PairingCode;

    #[test]
    fn twin_key_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("twin.key");
        let twin = load_or_create_twin(&path).unwrap();
        let id = twin.twin_id().0.clone();
        // Loading the same file gives the same Twin.
        let again = load_or_create_twin(&path).unwrap();
        assert_eq!(again.twin_id().0, id);
        // The file is 64 bytes and not world-readable.
        assert_eq!(fs::metadata(&path).unwrap().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn twin_key_file_rejects_wrong_length() {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-bad-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("twin.key");
        fs::write(&path, [0u8; 10]).unwrap();
        assert!(load_or_create_twin(&path).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn endpoint_id_is_the_twin_id() {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-ep-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("twin.key");
        let twin = load_or_create_twin(&path).unwrap();
        let transport = IrohTransport::open(&twin.signing_private_key_bytes())
            .await
            .unwrap();
        assert_eq!(transport.endpoint_id_hex(), twin.twin_id().0);
        transport.close().await;
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn auth_handshake_binds_to_the_remote_id() {
        let twin = TwinIdentity::generate();
        let remote: EndpointId = twin
            .twin_id()
            .0
            .parse()
            .expect("twin id parses as an endpoint id");
        let nonce = fresh_nonce();
        let handshake = SignedHandshake {
            device_id: DeviceId(twin.twin_id().0.clone()),
            public_key: twin.public_key_bytes(),
            nonce,
            signature: twin.sign_bytes(&nonce),
        };
        assert!(PairingSession::verify_handshake(&handshake).is_ok());
        assert_eq!(handshake.device_id.0, remote.to_string());

        // A handshake for a different twin fails the binding.
        let other = TwinIdentity::generate();
        let mut tampered = handshake.clone();
        tampered.device_id = DeviceId(other.twin_id().0.clone());
        assert!(PairingSession::verify_handshake(&tampered).is_err());
    }

    #[test]
    fn pairing_code_flow() {
        let session = PairingSession::start();
        let shown = session.code_display().to_string();
        assert_eq!(shown.len(), 6);
        assert!(session.confirm(&shown).is_ok());
        assert!(session.confirm("000000").is_err());
        let _ = PairingCode::generate();
    }

    #[test]
    fn task_json_roundtrip() {
        let task = Task {
            id: "cli-1".into(),
            sensitivity: acm_core::Sensitivity::Private,
            payload: "summarise my notes".into(),
        };
        let bytes = serde_json::to_vec(&task).unwrap();
        let back: Task = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back, task);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-{}-{}",
            tag,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn paired_file_roundtrip_and_dedupe() {
        let dir = temp_dir("paired");
        let path = dir.join("paired.json");
        // Missing file reads as empty.
        assert!(load_paired_ids(&path).is_empty());
        note_paired(&path, "aaaa");
        note_paired(&path, "bbbb");
        // Recording the same peer twice does not duplicate it.
        note_paired(&path, "aaaa");
        assert_eq!(load_paired_ids(&path), vec!["aaaa", "bbbb"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Build a revocation list that revokes one Twin key, via the
    /// same path the sync gate uses (plain store + collect). The
    /// peer id is the Twin id, which is the hex of the Twin's
    /// public key — so this is a key revocation.
    fn revoked_list_for(twin: &TwinIdentity, key_hex: &str) -> RevocationList {
        use acm_twin::revocation::store_revocation;
        let mut store = TwinMemoryStore::new(twin);
        store_revocation(
            &mut store,
            twin,
            None,
            Some(key_hex),
            1_700_000_000,
            "stolen",
            &DeviceId("laptop".into()),
        )
        .unwrap();
        let (list, rejected) = RevocationList::collect_from_store(&store, &twin.verifying_key());
        assert!(rejected.is_empty());
        list
    }

    #[test]
    fn sync_peer_gate_allows_paired_not_revoked() {
        let twin = TwinIdentity::generate();
        let paired = vec![twin.twin_id().0.clone()];
        let empty = RevocationList::new();
        assert!(sync_peer_allowed(&paired, &empty, &twin.twin_id().0).is_ok());
    }

    #[test]
    fn sync_peer_gate_refuses_unpaired() {
        let twin = TwinIdentity::generate();
        let empty = RevocationList::new();
        let err = sync_peer_allowed(&[], &empty, &twin.twin_id().0).unwrap_err();
        assert!(err.contains("not paired"));
    }

    #[test]
    fn sync_peer_gate_refuses_revoked() {
        let twin = TwinIdentity::generate();
        // Revoke the peer's Twin key (the endpoint id is the Twin id,
        // which is the hex of that key).
        let list = revoked_list_for(&twin, &twin.twin_id().0);
        let paired = vec![twin.twin_id().0.clone()];
        let err = sync_peer_allowed(&paired, &list, &twin.twin_id().0).unwrap_err();
        assert!(err.contains("revoked"));
    }

    #[test]
    fn a2a_card_for_local_twin_verifies() {
        let twin = TwinIdentity::generate();
        let card = twin_manifest_for_card(&twin).unwrap();
        assert_eq!(card.name, "Guy");
        assert_eq!(card.supported_interfaces[0].protocol_binding, "JSONRPC");
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok());
    }

    #[test]
    fn a2a_card_rejected_for_wrong_peer() {
        let twin = TwinIdentity::generate();
        let other = TwinIdentity::generate();
        let card = twin_manifest_for_card(&twin).unwrap();
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert!(verify_signed_card(&signed, Some(&other.twin_id().0)).is_err());
    }

    #[test]
    fn a2a_task_exchange_roundtrip() {
        // The same handler `a2a-listen` uses, driven in-process:
        // one SendMessage in, one completed Task out.
        let mut server = A2aServer::new();
        let message = A2aMessage::user_text("msg-1", "summarise my notes");
        let request = build_send_message_request("req-1", &message).unwrap();
        let response = server.handle_request(&request, &|prompt: &str| {
            Ok(format!("summary of: {prompt}"))
        });
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, acm_twin::TaskState::Completed);
        assert_eq!(
            task.artifacts.unwrap()[0].parts[0],
            acm_twin::A2aPart::text("summary of: summarise my notes")
        );
    }
}
