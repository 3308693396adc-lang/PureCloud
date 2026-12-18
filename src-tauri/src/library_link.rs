//! Paired, encrypted requests over the existing companion listener.
//! The bearer used for drive operations is deliberately never accepted here.
use crate::AppState;
use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::SocketAddrV4,
    time::{Duration, Instant},
};
use tauri::{Emitter, State};
use tokio::sync::{oneshot, Mutex};

pub const ROUTE: &str = "/v1/library/exchange";
pub const UNIFIED_HELLO_ROUTE: &str = "/v1/unified/hello";
pub const UNIFIED_LIBRARY_ROUTE: &str = "/v1/unified/library";
pub const UNIFIED_VAULT_ROUTE: &str = "/v1/unified/vault";
pub const MAX: usize = 4 * 1024 * 1024;
const INVALID: &str = "配对已失效，请重新连接";
const FAILED: &str =
    "无法连接另一台设备，请确认两端已打开 PureCloud，使用同一 Tailscale 账号或局域网";

#[derive(Default)]
pub struct Link {
    host: Mutex<Option<Session>>,
    peer: Mutex<Option<Peer>>,
    ts_peer: Mutex<Option<TailscalePeer>>,
    listener: Mutex<Option<u16>>,
    pairing: Mutex<()>,
    app_handle: Mutex<Option<tauri::AppHandle>>,
    ts_secret: Mutex<String>,
    library_session: Mutex<Option<String>>,
    vault_permission: Mutex<Option<(std::net::IpAddr, std::time::Instant)>>,
    trusted_pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
}
#[derive(Clone)]
struct Peer {
    addresses: Vec<SocketAddrV4>,
    key: [u8; 32],
    active: SocketAddrV4,
    control: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct TailscalePeer {
    pub ip: String,
    pub port: u16,
    pub hostname: String,
    pub os: String,
    pub is_desktop: bool,
    pub files_port: u16,
    pub drives_count: usize,
    pub control: u16,
}

fn constant_time_secret_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.is_empty() || ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn tailnet(ip: &std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

async fn embedded(state: &State<'_, AppState>) -> Option<(String, u16)> {
    let enabled = state
        .manager
        .lock()
        .await
        .config
        .computer_remote
        .use_embedded_tailscale;
    let (proxy, hostname) = crate::resolve_outbound_proxy_for_tsnet(state).await;
    let mut manager = state.ts_manager.lock().await;
    let info = manager
        .get_status(proxy.as_deref(), &hostname, enabled)
        .await;
    if info.running && info.logged_in && info.self_ip.parse().is_ok_and(|ip| tailnet(&ip)) {
        Some((info.self_ip, manager.control_port()))
    } else {
        None
    }
}

async fn forward_host(control: u16, port: u16) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .build()
    else {
        return false;
    };
    client
        .post(format!(
            "http://127.0.0.1:{control}/library/host?port={port}"
        ))
        .send()
        .await
        .is_ok_and(|r| r.status() == 204)
}

fn relay_url(address: SocketAddrV4, control: Option<u16>) -> String {
    match control {
        Some(port) if tailnet(address.ip()) => {
            format!("http://127.0.0.1:{port}/library/forward?peer={address}")
        }
        _ => format!("http://{address}{ROUTE}"),
    }
}

async fn choose_peer(
    mut addresses: Vec<SocketAddrV4>,
    key: [u8; 32],
    control: Option<u16>,
) -> Result<Peer, String> {
    addresses.sort_by_key(|address| !tailnet(address.ip()));
    if let Some(port) = control {
        for address in addresses.iter().filter(|a| tailnet(a.ip())) {
            if send_through((*address, key), json!({"kind":"ping"}), Some(port))
                .await
                .is_ok_and(|v| v["ok"] == true)
            {
                return Ok(Peer {
                    active: *address,
                    control: Some(port),
                    addresses,
                    key,
                });
            }
        }
    }
    let (active, _) = connect_peer(addresses.clone(), key).await?;
    Ok(Peer {
        active,
        control: None,
        addresses,
        key,
    })
}

struct Session {
    key: [u8; 32],
    app: tauri::AppHandle,
    pending: HashMap<String, oneshot::Sender<Value>>,
    recent: HashMap<String, Instant>,
}
fn cipher(key: &[u8; 32]) -> Aes256Gcm {
    Aes256Gcm::new(key.into())
}
fn seal(key: &[u8; 32], aad: &[u8], body: &Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(body).map_err(|_| INVALID)?;
    if bytes.len() > MAX * 3 / 4 - 128 {
        return Err("同步内容过大".into());
    }
    let nonce = rand::random::<[u8; 12]>();
    let encrypted = cipher(key)
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: &bytes, aad })
        .map_err(|_| INVALID)?;
    Ok(B64.encode([nonce.as_slice(), &encrypted].concat()))
}
fn open(key: &[u8; 32], aad: &[u8], body: &str) -> Result<Value, String> {
    if body.len() > MAX {
        return Err(INVALID.into());
    }
    let packet = B64.decode(body).map_err(|_| INVALID)?;
    if packet.len() < 28 {
        return Err(INVALID.into());
    }
    let (nonce, data) = packet.split_at(12);
    let bytes = cipher(key)
        .decrypt(Nonce::from_slice(nonce), Payload { msg: data, aad })
        .map_err(|_| INVALID)?;
    serde_json::from_slice(&bytes).map_err(|_| INVALID.into())
}
fn pairing_code(lan: Option<&str>, vpn: Option<&str>, key: [u8; 32]) -> Result<String, String> {
    let mut addresses = Vec::new();
    for endpoint in [lan, vpn].into_iter().flatten() {
        let address = endpoint.trim_start_matches("http://").trim_end_matches('/');
        if valid_address(address).is_ok() && !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    if addresses.is_empty() {
        return Err("未找到可用地址，请连接 Tailscale 或在高级设置中启用跨设备接入".into());
    }
    Ok(format!(
        "pure-library://{}#{}",
        addresses.join(","),
        B64.encode(key)
    ))
}

fn valid_address(addr: &str) -> Result<SocketAddrV4, String> {
    let address = addr.parse::<SocketAddrV4>().map_err(|_| INVALID)?;
    let ip = address.ip();
    if !(ip.is_private() || tailnet(ip)) || address.port() < 1024 {
        return Err(INVALID.into());
    }
    Ok(address)
}

fn parse_pair(code: &str) -> Result<(Vec<SocketAddrV4>, [u8; 32]), String> {
    let (addr, secret) = code
        .trim()
        .strip_prefix("pure-library://")
        .and_then(|c| c.split_once('#'))
        .ok_or(INVALID)?;
    let mut addresses = Vec::new();
    for value in addr.split(',') {
        if addresses.len() == 2 {
            return Err(INVALID.into());
        }
        addresses.push(valid_address(value)?);
    }
    let key = B64
        .decode(secret)
        .map_err(|_| INVALID)?
        .try_into()
        .map_err(|_| INVALID)?;
    Ok((addresses, key))
}

async fn connect_peer(
    addresses: Vec<SocketAddrV4>,
    key: [u8; 32],
) -> Result<(SocketAddrV4, [u8; 32]), String> {
    let mut failure = FAILED.to_string();
    for address in addresses {
        match send((address, key), json!({"kind":"ping"})).await {
            Ok(reply) if reply["ok"] == true => return Ok((address, key)),
            Ok(_) => failure = INVALID.into(),
            Err(e) if e != FAILED => failure = e,
            Err(_) => {}
        }
    }
    Err(failure)
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

const LINK_AAD: &[u8] = b"purecloud/read/link/v1";

struct SavedLink {
    file: std::path::PathBuf,
    wrapping: [u8; 32],
}

impl SavedLink {
    fn new(root: &std::path::Path, secret: &str) -> Result<Self, String> {
        use sha2::{Digest, Sha256};
        if secret.is_empty() {
            return Err("本机设备密钥尚未就绪".into());
        }
        let wrapping = Sha256::new()
            .chain_update(LINK_AAD)
            .chain_update(secret.as_bytes())
            .finalize()
            .into();
        Ok(Self {
            file: root.join("reader-pair.enc"),
            wrapping,
        })
    }
    async fn read(&self) -> Result<Option<(bool, String)>, String> {
        let bytes = match tokio::fs::read_to_string(&self.file).await {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("无法读取已保存的设备配对".into()),
        };
        let record = open(&self.wrapping, LINK_AAD, &bytes)?;
        let code = record["code"].as_str().ok_or(INVALID)?;
        parse_pair(code)?;
        Ok(Some((
            record["host"].as_bool().ok_or(INVALID)?,
            code.into(),
        )))
    }
    async fn write(&self, host: bool, code: &str) -> Result<(), String> {
        parse_pair(code)?;
        let data = seal(&self.wrapping, LINK_AAD, &json!({"host":host,"code":code}))?;
        let tmp = self.file.with_extension("enc.tmp");
        tokio::fs::write(&tmp, data)
            .await
            .map_err(|_| "无法写入设备配对")?;
        tokio::fs::rename(tmp, &self.file)
            .await
            .map_err(|_| "无法保存设备配对".into())
    }
    async fn forget(&self) -> Result<(), String> {
        match tokio::fs::remove_file(&self.file).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("无法解除本机配对，请检查存储权限".into()),
        }
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    #[tokio::test]
    async fn test_pc_bug_025_pair_survives_restart_and_unpair() {
        let root = std::env::temp_dir().join(format!("pc025-{}", rand::random::<u64>()));
        tokio::fs::create_dir(&root).await.unwrap();
        let code = pairing_code(
            Some("http://192.168.4.5:5245"),
            Some("http://100.64.2.9:5245"),
            [9; 32],
        )
        .unwrap();
        for host in [true, false] {
            let saved = SavedLink::new(&root, "fixture").unwrap();
            saved.write(host, &code).await.unwrap();
            assert!(!tokio::fs::read_to_string(&saved.file)
                .await
                .unwrap()
                .contains(&code));
            assert!(SavedLink::new(&root, "other")
                .unwrap()
                .read()
                .await
                .is_err());
            let restored = SavedLink::new(&root, "fixture")
                .unwrap()
                .read()
                .await
                .unwrap()
                .unwrap();
            assert_eq!(restored.0, host);
            assert_eq!(parse_pair(&restored.1).unwrap(), parse_pair(&code).unwrap());
        }
        let saved = SavedLink::new(&root, "fixture").unwrap();
        saved.forget().await.unwrap();
        assert!(saved.read().await.unwrap().is_none());
        tokio::fs::remove_dir(root).await.unwrap();
    }
}

#[tauri::command]
pub async fn library_pair(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    action: String,
    code: Option<String>,
) -> Result<Value, String> {
    crate::paths::require_regular_network("library pairing")?;
    let link = state.bridge_manager.lock().await.library.clone();
    let _gate = link.pairing.lock().await;
    let storage = {
        let mgr = state.manager.lock().await;
        SavedLink::new(&mgr.paths.data_dir, &mgr.config.openlist_admin_password)?
    };
    let mut host_key = None;
    if action == "status" && link.host.lock().await.is_none() && link.peer.lock().await.is_none() {
        if let Some((is_host, record)) = storage.read().await? {
            let (mut addresses, key) = parse_pair(&record)?;
            if is_host {
                host_key = Some(key);
            } else {
                // Keep the pairing while offline. The normal sync loop negotiates a live route.
                addresses.sort_by_key(|a| !tailnet(a.ip()));
                let control = if tailnet(addresses[0].ip()) {
                    embedded(&state).await.map(|(_, p)| p)
                } else {
                    None
                };
                *link.peer.lock().await = Some(Peer {
                    active: addresses[0],
                    addresses,
                    key,
                    control,
                });
            }
        }
    }
    if action == "host" || host_key.is_some() {
        let status = state.bridge_manager.lock().await.status_snapshot().await;
        if !status.running {
            return Err("请在同步的连接设置中开启本机服务".into());
        }
        let mut endpoint = status.tailscale_endpoint;
        let mut listener = None;
        if let Some((ip, control)) = embedded(&state).await {
            if forward_host(control, status.active_port).await {
                listener = Some(control);
                endpoint = Some(format!("http://{ip}:{}", status.active_port));
            } else if endpoint.is_none() {
                return Err("内嵌 Tailscale 暂时无法接收同步，请在设备页刷新连接".into());
            }
        }
        let current = link.host.lock().await.as_ref().map(|s| s.key);
        let key = host_key.or(current).unwrap_or_else(rand::random);
        let pairing = pairing_code(status.lan_endpoint.as_deref(), endpoint.as_deref(), key)?;
        if host_key.is_none() {
            storage.write(true, &pairing).await?;
        }
        if current.is_none() {
            *link.host.lock().await = Some(Session {
                key,
                app,
                pending: HashMap::new(),
                recent: HashMap::new(),
            });
        }
        *link.listener.lock().await = listener;
        *link.peer.lock().await = None;
        return Ok(
            json!({"mode":"host","code":pairing,"network":if endpoint.is_some() {"Tailscale"} else {"LAN"}}),
        );
    }
    match action.as_str() {
        "connect" | "off" => {
            let next = if action == "connect" {
                let (addresses, key) = parse_pair(code.as_deref().ok_or(INVALID)?)
                    .map_err(|_| "请粘贴另一台设备在「同步」生成的完整设备码")?;
                let control = if addresses.iter().any(|a| tailnet(a.ip())) {
                    embedded(&state).await.map(|(_, port)| port)
                } else {
                    None
                };
                Some(choose_peer(addresses, key, control).await?)
            } else {
                None
            };
            if next.is_some() {
                storage
                    .write(false, code.as_deref().ok_or(INVALID)?)
                    .await?;
            } else {
                storage.forget().await?;
            }
            *link.peer.lock().await = next;
            *link.host.lock().await = None;
            let listener = link.listener.lock().await.take();
            if let Some(port) = listener {
                forward_host(port, 0).await;
            }
        }
        "status" => (),
        _ => return Err(INVALID.into()),
    }
    if let Some(peer) = link.peer.lock().await.as_ref() {
        return Ok(
            json!({"mode":"peer","network":if tailnet(peer.active.ip()) {"Tailscale"} else {"LAN"}}),
        );
    }
    if let Some(ts_peer) = link.ts_peer.lock().await.as_ref() {
        return Ok(json!({
            "mode": "tailscale",
            "network": "Tailscale",
            "peer_hostname": ts_peer.hostname,
            "peer_ip": ts_peer.ip,
        }));
    }
    let mode = if link.host.lock().await.is_some() {
        "host"
    } else {
        "off"
    };
    Ok(json!({"mode":mode}))
}

async fn send((address, key): (SocketAddrV4, [u8; 32]), payload: Value) -> Result<Value, String> {
    send_through((address, key), payload, None).await
}
async fn send_through(
    (address, key): (SocketAddrV4, [u8; 32]),
    payload: Value,
    control: Option<u16>,
) -> Result<Value, String> {
    let id = B64.encode(rand::random::<[u8; 16]>());
    let body = seal(
        &key,
        ROUTE.as_bytes(),
        &json!({"id":id,"time":now(),"payload":payload}),
    )?;
    let deadline = match payload["kind"].as_str() {
        Some("ping") => 12,
        Some("sync") => 30,
        _ => 138,
    };
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(deadline))
        .build()
        .map_err(|_| FAILED)?;
    let mut res = http
        .post(relay_url(address, control))
        .body(body)
        .send()
        .await
        .map_err(|_| FAILED)?;
    if res.status().is_server_error() {
        return Err(FAILED.into());
    }
    if !res.status().is_success() {
        return Err(INVALID.into());
    }
    let mut buf = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| FAILED)? {
        if buf.len() + chunk.len() > MAX + 256 {
            return Err(INVALID.into());
        }
        buf.extend_from_slice(&chunk);
    }
    let reply: Value = serde_json::from_slice(&buf).map_err(|_| INVALID)?;
    open(&key, id.as_bytes(), reply["reply"].as_str().ok_or(INVALID)?)
}

async fn send_trusted_via_tsbridge(
    peer: &TailscalePeer,
    path: &str,
    method_get: bool,
    payload: Option<&Value>,
    timeout_secs: u64,
) -> Result<Value, String> {
    let url = format!(
        "http://127.0.0.1:{}/sync/forward?peer={}:{}&path={}",
        peer.control, peer.ip, peer.port, path
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|_| FAILED)?;
    let req = if method_get {
        http.get(&url)
    } else {
        let body = serde_json::to_vec(payload.unwrap_or(&json!({}))).map_err(|_| INVALID)?;
        http.post(&url)
            .header("Content-Type", "application/json")
            .body(body)
    };
    let res = req.send().await.map_err(|_| FAILED)?;
    if res.status().is_server_error() {
        return Err(FAILED.into());
    }
    if !res.status().is_success() {
        return Err("对端未授权或版本过旧，请确认两端均为新版 PureCloud 并登录同一 Tailscale 账号".into());
    }
    res.json::<Value>().await.map_err(|_| INVALID.into())
}

#[tauri::command]
pub async fn library_exchange(state: State<'_, AppState>, payload: Value) -> Result<Value, String> {
    crate::paths::require_regular_network("library client")?;
    let link = state.bridge_manager.lock().await.library.clone();
    if let Some(peer) = link.peer.lock().await.clone() {
        let result = send_through((peer.active, peer.key), payload.clone(), peer.control).await;
        if !matches!(payload["kind"].as_str(), Some("sync" | "models"))
            || !matches!(&result, Err(error) if error == FAILED)
        {
            return result;
        }
        let control = if peer.addresses.iter().any(|a| tailnet(a.ip())) {
            embedded(&state).await.map(|(_, port)| port)
        } else {
            None
        };
        let next = choose_peer(peer.addresses, peer.key, control).await?;
        let reply = send_through((next.active, next.key), payload, next.control).await?;
        let mut guard = link.peer.lock().await;
        if guard
            .as_ref()
            .is_some_and(|current| current.key == next.key)
        {
            *guard = Some(next);
            return Ok(reply);
        }
        return Err(INVALID.into());
    }

    let peer = link.ts_peer.lock().await.clone();
    if let Some(ts_peer) = peer {
        if !link.library_allowed(&ts_peer.ip).await {
            return Err("请先在两台设备上确认同步".into());
        }
        let deadline = match payload["kind"].as_str() {
            Some("ping") => 12,
            Some("sync") => 30,
            _ => 138,
        };
        return send_trusted_via_tsbridge(
            &ts_peer, UNIFIED_LIBRARY_ROUTE, false, Some(&payload), deadline,
        ).await;
    }
    Err(INVALID.into())
}

#[tauri::command]
pub async fn library_reply(
    state: State<'_, AppState>,
    id: String,
    payload: Value,
) -> Result<(), String> {
    let link = state.bridge_manager.lock().await.library.clone();
    {
        let mut guard = link.host.lock().await;
        if let Some(session) = guard.as_mut() {
            if let Some(tx) = session.pending.remove(&id) {
                return tx.send(payload).map_err(|_| FAILED.into());
            }
        }
    }
    let tx = link.trusted_pending.lock().await.remove(&id).ok_or(INVALID)?;
    tx.send(payload).map_err(|_| FAILED.into())
}

impl Link {
    pub(crate) async fn clear_vault_permission(&self) {
        self.vault_permission.lock().await.take();
        self.library_session.lock().await.take();
        self.set_ts_peer(None).await;
    }

    pub(crate) async fn library_allowed(&self, ip: &str) -> bool {
        !ip.is_empty() && self.library_session.lock().await.as_deref() == Some(ip)
    }

    pub(crate) async fn take_vault_permission(&self, remote: &str) -> bool {
        let Ok(peer) = remote.parse::<std::net::IpAddr>() else { return false; };
        let mut grant = self.vault_permission.lock().await;
        if grant.as_ref().is_some_and(|(ip, deadline)| {
            *ip == peer && std::time::Instant::now() < *deadline
        }) {
            grant.take();
            *self.library_session.lock().await = Some(remote.to_owned());
            return true;
        }
        false
    }

    pub async fn set_app(&self, app: tauri::AppHandle) {
        *self.app_handle.lock().await = Some(app);
    }

    pub async fn set_ts_secret(&self, secret: String) {
        *self.ts_secret.lock().await = secret;
    }

    pub async fn verify_ts_secret(&self, provided: &str) -> bool {
        let guard = self.ts_secret.lock().await;
        constant_time_secret_eq(guard.as_str(), provided.trim())
    }

    pub async fn set_ts_peer(&self, peer: Option<TailscalePeer>) {
        *self.ts_peer.lock().await = peer;
    }

    pub async fn emit_sync_updated(&self) {
        if let Some(app) = self.app_handle.lock().await.clone() {
            let _ = app.emit_to("main", "drives-updated", ());
            let _ = app.emit_to("main", "unified-sync-updated", ());
        }
    }

    pub async fn receive_trusted(&self, bytes: &[u8]) -> Result<Value, String> {
        let payload: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let kind = payload["kind"].as_str().ok_or(INVALID)?;
        if !matches!(kind, "ask" | "models" | "sync" | "ping") {
            return Err(INVALID.into());
        }
        if kind == "ping" {
            return Ok(json!({"ok": true}));
        }
        let app = {
            let h = self.app_handle.lock().await.clone();
            if h.is_some() {
                h
            } else {
                self.host.lock().await.as_ref().map(|s| s.app.clone())
            }
        }
        .ok_or(FAILED)?;

        let id = B64.encode(rand::random::<[u8; 16]>());
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.trusted_pending.lock().await;
            pending.retain(|_, ch| !ch.is_closed());
            if pending.len() >= 8 {
                return Err(INVALID.into());
            }
            pending.insert(id.clone(), tx);
        }
        let msg = json!({
            "id": id,
            "trusted": true,
            "payload": payload,
        });
        if app.emit_to("main", "library-request", &msg).is_err() {
            self.trusted_pending.lock().await.remove(&id);
            return Err(FAILED.into());
        }
        let result = tokio::time::timeout(Duration::from_secs(130), rx).await;
        self.trusted_pending.lock().await.remove(&id);
        result.map_err(|_| FAILED)?.map_err(|_| FAILED.into())
    }
    pub async fn receive(&self, bytes: &[u8]) -> Result<Value, String> {
        let (id, rx) = {
            let mut guard = self.host.lock().await;
            let session = guard.as_mut().ok_or(INVALID)?;
            let msg = open(
                &session.key,
                ROUTE.as_bytes(),
                std::str::from_utf8(bytes).map_err(|_| INVALID)?,
            )?;
            let id = msg["id"]
                .as_str()
                .filter(|v| v.len() == 22)
                .ok_or(INVALID)?
                .to_string();
            let stamp = msg["time"].as_i64().ok_or(INVALID)?;
            let kind = msg["payload"]["kind"].as_str().ok_or(INVALID)?;
            session
                .recent
                .retain(|_, at| at.elapsed() < Duration::from_secs(130));
            session.pending.retain(|_, tx| !tx.is_closed());
            if now().abs_diff(stamp) > 60
                || session.recent.contains_key(&id)
                || session.recent.len() >= 100
                || session.pending.len() >= 4
                || !matches!(kind, "ask" | "models" | "sync" | "ping")
            {
                return Err(INVALID.into());
            }
            session.recent.insert(id.clone(), Instant::now());
            if kind == "ping" {
                return Ok(json!({"reply":seal(&session.key,id.as_bytes(),&json!({"ok":true}))?}));
            }
            let (tx, rx) = oneshot::channel();
            session
                .app
                .emit_to("main", "library-request", &msg)
                .map_err(|_| FAILED)?;
            session.pending.insert(id.clone(), tx);
            (id, rx)
        };
        let result = tokio::time::timeout(Duration::from_secs(130), rx).await;
        let mut guard = self.host.lock().await;
        let session = guard.as_mut().ok_or(INVALID)?;
        session.pending.remove(&id);
        let value = result.map_err(|_| FAILED)?.map_err(|_| FAILED)?;
        Ok(json!({"reply":seal(&session.key,id.as_bytes(),&value)?}))
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct UnifiedPeerSummary {
    pub ip: String,
    pub hostname: String,
    pub dns_name: String,
    pub os: String,
    pub online: bool,
    pub same_account: bool,
    pub is_desktop: bool,
    pub relay: String,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct UnifiedConnectedPeer {
    pub ip: String,
    pub port: u16,
    pub hostname: String,
    pub os: String,
    pub is_desktop: bool,
    pub files_port: u16,
    pub drives_count: usize,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct UnifiedSyncStatusDto {
    pub tailscale_available: bool,
    pub tailscale_logged_in: bool,
    pub tailscale_running: bool,
    pub tailscale_state: String,
    pub self_hostname: String,
    pub self_ip: String,
    pub tailnet_name: String,
    pub auth_url: String,
    pub mode: String,
    pub connected_peer: Option<UnifiedConnectedPeer>,
    pub same_account_peers: Vec<UnifiedPeerSummary>,
    pub library_authorized: bool,
    pub computer_configured: bool,
    pub computer_host: String,
    pub last_error: String,
}

pub(crate) fn is_desktop_peer_os(os: &str) -> bool {
    matches!(
        os.trim().to_ascii_lowercase().as_str(),
        "windows" | "macos" | "darwin" | "linux"
    )
}

pub(crate) fn is_purecloud_peer_hostname(hostname: &str) -> bool {
    let lower = hostname.trim().to_ascii_lowercase();
    lower.contains("purecloud") || lower.contains("cloudglass")
}

pub(crate) fn rank_same_account_peers(
    peers: &[crate::embedded_tailscale::EmbeddedTailscalePeerDto],
    prefer_desktop: bool,
) -> Vec<UnifiedPeerSummary> {
    let mut out: Vec<UnifiedPeerSummary> = peers
        .iter()
        .filter(|p| p.same_account && !p.ip.trim().is_empty())
        .map(|p| UnifiedPeerSummary {
            ip: p.ip.trim().to_string(),
            hostname: p.hostname.trim().to_string(),
            dns_name: p.dns_name.trim().to_string(),
            os: p.os.trim().to_string(),
            online: p.online,
            same_account: p.same_account,
            is_desktop: is_desktop_peer_os(&p.os),
            relay: p.relay.trim().to_string(),
        })
        .collect();
    out.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| {
                let a_pc = is_purecloud_peer_hostname(&a.hostname);
                let b_pc = is_purecloud_peer_hostname(&b.hostname);
                b_pc.cmp(&a_pc)
            })
            .then_with(|| {
                let a_pref = a.is_desktop == prefer_desktop;
                let b_pref = b.is_desktop == prefer_desktop;
                b_pref.cmp(&a_pref)
            })
            .then_with(|| a.hostname.to_ascii_lowercase().cmp(&b.hostname.to_ascii_lowercase()))
    });
    out
}

async fn probe_first_matching_peer(
    control_port: u16,
    same_account_peers: &[UnifiedPeerSummary],
) -> Option<TailscalePeer> {
    let candidates: Vec<&UnifiedPeerSummary> = same_account_peers
        .iter()
        .filter(|p| p.online)
        .take(12)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let futs = candidates
        .iter()
        .map(|peer| probe_unified_hello(control_port, &peer.ip, 5245, &peer.hostname, &peer.os));
    let results = futures_util::future::join_all(futs).await;
    results.into_iter().flatten().next()
}

async fn probe_unified_hello(
    control: u16,
    ip: &str,
    port: u16,
    fallback_hostname: &str,
    fallback_os: &str,
) -> Option<TailscalePeer> {
    let candidate = TailscalePeer {
        ip: ip.to_string(),
        port,
        hostname: fallback_hostname.to_string(),
        os: fallback_os.to_string(),
        is_desktop: is_desktop_peer_os(fallback_os),
        files_port: 0,
        drives_count: 0,
        control,
    };
    let reply = send_trusted_via_tsbridge(&candidate, UNIFIED_HELLO_ROUTE, true, None, 8)
        .await
        .ok()?;
    if reply["ok"] != true {
        return None;
    }
    let hostname = reply["hostname"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_hostname)
        .to_string();
    let os = reply["os"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_os)
        .to_string();
    let is_desktop = reply["is_desktop"]
        .as_bool()
        .unwrap_or_else(|| is_desktop_peer_os(&os));
    let files_port = reply["files_port"].as_u64().unwrap_or(0) as u16;
    let drives_count = reply["drives_count"].as_u64().unwrap_or(0) as usize;
    Some(TailscalePeer {
        ip: ip.to_string(),
        port,
        hostname,
        os,
        is_desktop,
        files_port,
        drives_count,
        control,
    })
}

pub async fn ensure_tailscale_sync_host_registered(state: &State<'_, AppState>) {
    let (proxy, hostname, ol_port) = {
        let mgr = state.manager.lock().await;
        let effective_proxy = if mgr.sandbox_policy().is_enabled() {
            None
        } else {
            crate::proxy::resolve_effective_proxy_with_data_dir(
                &mgr.config,
                Some(&mgr.paths.data_dir),
            )
            .effective_proxy
        };
        let host = crate::config::normalize_embedded_ts_hostname(
            &mgr.config.computer_remote.embedded_ts_hostname,
        );
        (effective_proxy, host, mgr.config.preferred_port)
    };
    let bridge_port = {
        let br = state.bridge_manager.lock().await;
        let snap = br.status_snapshot().await;
        if snap.running && snap.active_port >= 1024 {
            snap.active_port
        } else {
            5245
        }
    };
    let files_port = if cfg!(target_os = "android") {
        0
    } else if ol_port >= 1024 {
        ol_port
    } else {
        5244
    };
    let mut ts = state.ts_manager.lock().await;
    let _ = ts
        .configure_sync_host(proxy.as_deref(), &hostname, bridge_port, files_port)
        .await;
}

#[tauri::command]
pub async fn unified_sync_discover(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<UnifiedSyncStatusDto, String> {
    crate::paths::require_regular_network("unified tailscale sync")?;
    let link = state.bridge_manager.lock().await.library.clone();
    link.set_app(app).await;

    ensure_tailscale_sync_host_registered(&state).await;

    let (proxy, hostname, computer_host) = {
        let mgr = state.manager.lock().await;
        let resolved = crate::proxy::resolve_effective_proxy_with_data_dir(
            &mgr.config,
            Some(&mgr.paths.data_dir),
        );
        (
            resolved.effective_proxy,
            crate::config::normalize_embedded_ts_hostname(
                &mgr.config.computer_remote.embedded_ts_hostname,
            ),
            mgr.config.computer_remote.host.trim().to_string(),
        )
    };

    let (ts_status, control_port) = {
        let mut ts = state.ts_manager.lock().await;
        let st = ts.get_status(proxy.as_deref(), &hostname, true).await;
        let cp = ts.control_port();
        (st, cp)
    };

    let same_account_peers =
        rank_same_account_peers(&ts_status.peers, cfg!(target_os = "android"));
    let mut connected: Option<TailscalePeer> = None;
    if ts_status.running && ts_status.logged_in && control_port > 0 {
        let allowed = link.library_session.lock().await.clone();
        let candidates: Vec<_> = same_account_peers.iter()
            .filter(|p| allowed.as_ref().is_none_or(|ip| ip == &p.ip))
            .cloned().collect();
        connected = probe_first_matching_peer(control_port, &candidates).await;
    } else {
        link.clear_vault_permission().await;
    }
    let library_authorized = match connected.as_ref() {
        Some(peer) => link.library_allowed(&peer.ip).await,
        None => false,
    };
    link.set_ts_peer(if library_authorized { connected.clone() } else { None }).await;

    let mode = if link.peer.lock().await.is_some() {
        "peer".to_string()
    } else if library_authorized {
        "tailscale".to_string()
    } else if link.host.lock().await.is_some() {
        "host".to_string()
    } else {
        "off".to_string()
    };

    Ok(UnifiedSyncStatusDto {
        tailscale_available: ts_status.available,
        tailscale_logged_in: ts_status.logged_in,
        tailscale_running: ts_status.running,
        tailscale_state: ts_status.state,
        self_hostname: crate::config::normalize_embedded_ts_hostname(&ts_status.hostname),
        self_ip: ts_status.self_ip,
        tailnet_name: ts_status.tailnet_name,
        auth_url: ts_status.auth_url,
        mode,
        connected_peer: connected.map(|p| UnifiedConnectedPeer {
            ip: p.ip,
            port: p.port,
            hostname: p.hostname,
            os: p.os,
            is_desktop: p.is_desktop,
            files_port: p.files_port,
            drives_count: p.drives_count,
        }),
        same_account_peers,
        library_authorized,
        computer_configured: !computer_host.is_empty(),
        computer_host,
        last_error: ts_status.last_error,
    })
}

/// An incoming exchange is authorized for one specific online peer, once.
/// This approval is never serialized into a profile or synchronized preferences.
#[tauri::command]
pub async fn authorize_vault_once(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    peer_ip: Option<String>,
) -> Result<(), String> {
    let link = state.bridge_manager.lock().await.library.clone();
    link.clear_vault_permission().await;
    let Some(ip) = peer_ip else { return Ok(()); };
    let addr = ip.parse::<std::net::IpAddr>().map_err(|_| "无效设备地址")?;
    let status = unified_sync_discover(state, app).await?;
    if !status.same_account_peers.iter().any(|p| p.online && p.same_account && p.ip == ip) {
        return Err("仅可授权已在线的同账号设备".into());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    *link.vault_permission.lock().await = Some((addr, deadline));
    Ok(())
}

#[tauri::command]
pub async fn unified_sync_pull_all(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    peer_ip: Option<String>,
    push_local: Option<bool>,
) -> Result<crate::sync_vault::SyncImportReport, String> {
    crate::paths::require_regular_network("unified tailscale sync")?;
    let link = state.bridge_manager.lock().await.library.clone();
    link.set_app(app.clone()).await;

    // Never fall back to a different device after the user has approved one.
    let ip = peer_ip.filter(|v| !v.is_empty()).ok_or("请先选择同步设备")?;
    let status = unified_sync_discover(state.clone(), app.clone()).await?;
    if !status.same_account_peers.iter().any(|p| p.online && p.same_account && p.ip == ip) {
        return Err("已选择的同账号设备不在线，请重新确认".into());
    }
    let control = state.ts_manager.lock().await.control_port();
    let peer = probe_unified_hello(control, &ip, 5245, &ip, "").await
        .filter(|p| p.ip == ip).ok_or("无法确认已选择的设备")?;
    let (client, base_url, token, data_dir, gdrive_ok, local_prefs, local_ol_port, local_ol_pwd) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        let prefs = crate::sync_vault::SyncedAppPreferences::from_config(&mgr.config);
        (
            c,
            u,
            t,
            mgr.paths.data_dir.clone(),
            mgr.gdrive_status.reachable,
            prefs,
            mgr.config.preferred_port,
            mgr.config.openlist_admin_password.clone(),
        )
    };
    let push_vault = if push_local.unwrap_or(false) {
        let computer_access = if cfg!(target_os = "android") {
            None
        } else {
            Some(crate::sync_vault::SyncedComputerAccess {
                host: String::new(),
                port: if local_ol_port >= 1024 {
                    local_ol_port
                } else {
                    5244
                },
                username: "admin".to_string(),
                password: local_ol_pwd,
                root_folder_path: "/local".to_string(),
            })
        };
        crate::sync_vault::build_live_sync_vault(
            &client,
            &base_url,
            &token,
            &data_dir,
            Some(local_prefs),
            None,
            computer_access,
        )
        .await
        .ok()
    } else {
        None
    };

    let req_body = json!({
        "push_vault": push_vault,
    });
    let resp = send_trusted_via_tsbridge(&peer, UNIFIED_VAULT_ROUTE, false, Some(&req_body), 35)
        .await?;
    if resp["ok"] != true {
        let err = resp["error"]
            .as_str()
            .unwrap_or("对端拒绝了统一同步请求，请确认两端均为新版 PureCloud");
        return Err(err.to_string());
    }
    let remote_vault: crate::sync_vault::SyncVaultPayload =
        serde_json::from_value(resp["vault"].clone())
            .map_err(|e| format!("解析对端同步数据失败: {e}"))?;
    let remote_computer = remote_vault.computer_access.clone();

    let mut report = crate::sync_vault::apply_vault_to_openlist_adaptive(
        &client,
        &base_url,
        &token,
        remote_vault,
        Some(&data_dir),
        gdrive_ok,
    )
    .await?;

    // 若对端为电脑且提供了 OpenList 凭据，自动配置本机「电脑」直连（使用本次实测连通的 Tailscale IP）并静默挂载 /computer
    if cfg!(target_os = "android") || peer.is_desktop {
        if let Some(comp) = remote_computer {
            let resolved_host = if !peer.ip.trim().is_empty() {
                peer.ip.trim().to_string()
            } else {
                comp.host.trim().to_string()
            };
            if !resolved_host.is_empty() && !comp.password.trim().is_empty() {
                let next_cfg = {
                    let mut mgr = state.manager.lock().await;
                    mgr.config.computer_remote.host = resolved_host;
                    mgr.config.computer_remote.port = if comp.port >= 1024 { comp.port } else { 5244 };
                    mgr.config.computer_remote.protocol = "openlist".to_string();
                    mgr.config.computer_remote.username = if comp.username.trim().is_empty() {
                        "admin".to_string()
                    } else {
                        comp.username.clone()
                    };
                    mgr.config.computer_remote.password = comp.password.clone();
                    mgr.config.computer_remote.root_folder_path =
                        if comp.root_folder_path.trim().is_empty() {
                            "/local".to_string()
                        } else {
                            comp.root_folder_path.clone()
                        };
                    mgr.config.computer_remote.use_embedded_tailscale = true;
                    mgr.config.set_drive_hidden("/computer", false);
                    let _ = mgr.config.save(&mgr.paths.config_file);
                    mgr.config.computer_remote.clone()
                };
                if let Ok((effective_cfg, _, _)) =
                    crate::prepare_effective_computer_config(&state, &next_cfg).await
                {
                    if crate::storage::mount_computer_drive(
                        &client,
                        &base_url,
                        &token,
                        &effective_cfg,
                        true,
                    )
                    .await
                    .is_ok()
                    {
                        report.computer_connected = true;
                    }
                }
            }
        }
    }

    *link.library_session.lock().await = Some(peer.ip.clone());
    link.set_ts_peer(Some(peer)).await;
    crate::apply_post_sync_side_effects(&app, &state, &report).await;
    Ok(report)
}

#[cfg(test)]
mod pc_bug_026_unified_tests {
    use super::*;
    use crate::embedded_tailscale::EmbeddedTailscalePeerDto;

    #[tokio::test]
    async fn test_pc_bug_026_trusted_secret_and_ping_validation() {
        let link = Link::default();
        assert!(!link.verify_ts_secret("").await);
        assert!(!link.verify_ts_secret("anything").await);
        link.set_ts_secret("super_secret_hex_value_123456".to_string())
            .await;
        assert!(link.verify_ts_secret("super_secret_hex_value_123456").await);
        assert!(!link.verify_ts_secret("super_secret_hex_value_123457").await);
        assert!(!link.verify_ts_secret("").await);

        let pong = link.receive_trusted(br#"{"kind":"ping"}"#).await.unwrap();
        assert_eq!(pong["ok"], true);
        assert!(link.receive_trusted(br#"{"kind":"delete_all"}"#).await.is_err());
        assert!(link.receive_trusted(b"not-json").await.is_err());
    }

    #[test]
    fn test_pc_bug_026_peer_ranking_and_hostname_migration() {
        let peers = vec![
            EmbeddedTailscalePeerDto {
                hostname: "stranger-pc".into(),
                ip: "100.64.0.9".into(),
                os: "windows".into(),
                online: true,
                same_account: false,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "purecloud-mobile".into(),
                ip: "100.64.0.2".into(),
                os: "android".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "purecloud-desktop".into(),
                ip: "100.64.0.1".into(),
                os: "windows".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "offline-desktop".into(),
                ip: "100.64.0.3".into(),
                os: "linux".into(),
                online: false,
                same_account: true,
                ..Default::default()
            },
        ];
        let ranked_mobile = rank_same_account_peers(&peers, true);
        assert_eq!(ranked_mobile.len(), 3);
        assert_eq!(ranked_mobile[0].hostname, "purecloud-desktop");
        assert_eq!(ranked_mobile[1].hostname, "purecloud-mobile");
        assert_eq!(ranked_mobile[2].hostname, "offline-desktop");
        assert!(ranked_mobile.iter().all(|p| p.same_account));

        assert_eq!(
            crate::config::normalize_embedded_ts_hostname("cloudglass-mobile"),
            crate::config::default_embedded_ts_hostname()
        );
        assert_eq!(
            crate::config::normalize_embedded_ts_hostname(""),
            crate::config::default_embedded_ts_hostname()
        );
        assert_eq!(
            crate::config::normalize_embedded_ts_hostname("my-purecloud"),
            "my-purecloud"
        );
    }

    #[test]
    fn test_ps_bug_002_peer_ranking_prioritizes_purecloud_beyond_four_peers() {
        let peers = vec![
            EmbeddedTailscalePeerDto {
                hostname: "a-nas-server".into(),
                ip: "100.64.0.10".into(),
                os: "linux".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "b-dev-box".into(),
                ip: "100.64.0.11".into(),
                os: "linux".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "c-workstation".into(),
                ip: "100.64.0.12".into(),
                os: "windows".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "d-macbook".into(),
                ip: "100.64.0.13".into(),
                os: "macos".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "e-win-server".into(),
                ip: "100.64.0.14".into(),
                os: "windows".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
            EmbeddedTailscalePeerDto {
                hostname: "purecloud-desktop".into(),
                ip: "100.64.0.20".into(),
                os: "windows".into(),
                online: true,
                same_account: true,
                ..Default::default()
            },
        ];
        let ranked = rank_same_account_peers(&peers, true);
        assert_eq!(ranked.len(), 6);
        assert_eq!(
            ranked[0].hostname, "purecloud-desktop",
            "purecloud-desktop must be ranked first even when 5+ other desktop nodes precede it alphabetically"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_pc_bug_022_isolated_route() {
        let node = "100.64.8.2:5245".parse().unwrap();
        let lan = "10.1.0.2:5245".parse().unwrap();
        assert_eq!(
            relay_url(node, Some(5246)),
            "http://127.0.0.1:5246/library/forward?peer=100.64.8.2:5245"
        );
        assert_eq!(relay_url(lan, Some(5246)), format!("http://{lan}{ROUTE}"));
        assert_eq!(relay_url(node, None), format!("http://{node}{ROUTE}"));
    }

    #[test]
    fn test_pc_bug_021_pair_lan_and_tailscale() {
        let key = [3; 32];
        let code = pairing_code(
            Some("http://192.168.0.2:5252/"),
            Some("http://100.64.0.2:5252"),
            key,
        )
        .unwrap();
        let (addresses, decoded) = parse_pair(&code).unwrap();
        assert_eq!(decoded, key);
        assert_eq!(addresses.len(), 2);
        assert!(addresses[0].ip().is_private());
        assert_eq!(addresses[1].ip().octets()[0], 100);
        assert!(parse_pair(&code.replace("100.64.0.2", "8.8.8.8")).is_err());
        assert!(parse_pair(&code.replace("192.168.0.2", "localhost")).is_err());
        let old = format!("pure-library://192.168.0.2:5252#{}", B64.encode(key));
        assert_eq!(parse_pair(&old).unwrap().0, addresses[..1]);
        assert!(pairing_code(None, None, key).is_err());
    }

    #[tokio::test]
    async fn test_pc_bug_021_failover_then_sync_encrypted_payload() {
        use crate::companion_bridge::{read_http_request_head, read_small_http_body};
        use tokio::{io::AsyncWriteExt, net::TcpListener};
        let key = [42; 32];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let good = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
        let unavailable = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first = SocketAddrV4::new(*good.ip(), unavailable.local_addr().unwrap().port());
        let server = tokio::spawn(async move {
            for (socket, status, kind) in [
                (&unavailable, 503, "ping"),
                (&listener, 200, "ping"),
                (&listener, 200, "sync"),
            ] {
                let (mut stream, _) = socket.accept().await.unwrap();
                let (req, prefix) = read_http_request_head(&mut stream).await.unwrap();
                assert_eq!(req.method, "POST");
                assert_eq!(req.route_path, ROUTE);
                let bytes = read_small_http_body(&mut stream, prefix, req.content_length, MAX)
                    .await
                    .unwrap();
                let msg =
                    open(&key, ROUTE.as_bytes(), std::str::from_utf8(&bytes).unwrap()).unwrap();
                assert_eq!(msg["payload"]["kind"], kind);
                let reply = if kind == "sync" {
                    assert_eq!(msg["payload"]["items"][0]["page"], 7);
                    json!({"items":[{"page":9}]})
                } else {
                    json!({"ok":status == 200})
                };
                let packet = seal(&key, msg["id"].as_str().unwrap().as_bytes(), &reply).unwrap();
                let body = json!({"reply":packet}).to_string();
                let response = format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let peer = connect_peer(vec![first, good], key).await.unwrap();
        assert_eq!(peer.0, good);
        let reply = send(peer, json!({"kind":"sync","items":[{"page":7}]}))
            .await
            .unwrap();
        assert_eq!(reply["items"][0]["page"], 9);
        server.await.unwrap();
    }

    #[test]
    fn encrypted_messages_bind_direction_and_session() {
        let key = [8; 32];
        let msg = json!({"kind":"sync","page":13});
        let data = seal(&key, b"request", &msg).unwrap();
        assert_eq!(open(&key, b"request", &data).unwrap(), msg);
        assert!(open(&key, b"response", &data).is_err());
        assert!(open(&[7; 32], b"request", &data).is_err());
        for addr in [
            "127.0.0.1:8000",
            "8.8.8.8:8080",
            "host:8080",
            "192.168.3.2:22",
        ] {
            assert!(parse_pair(&format!("pure-library://{addr}#{}", B64.encode(key))).is_err());
        }
        assert!(parse_pair(&format!(
            "pure-library://100.64.5.2:5245#{}",
            B64.encode(key)
        ))
        .is_ok());
    }
}

#[cfg(test)]
mod vault_consent_tests {
    use super::Link;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn vault_consent_requires_matching_peer_and_expires() {
        let link = Link::default();
        let peer = "100.64.0.7";
        assert!(!link.library_allowed(peer).await);
        assert!(!link.take_vault_permission(peer).await);
        let ip = peer.parse().unwrap();
        *link.vault_permission.lock().await = Some((ip, Instant::now() + Duration::from_secs(60)));
        assert!(!link.take_vault_permission("100.64.0.8").await);
        assert!(!link.take_vault_permission("").await);
        assert!(link.take_vault_permission(peer).await);
        assert!(link.library_allowed(peer).await);
        assert!(!link.library_allowed("100.64.0.8").await);
        assert!(!link.take_vault_permission(peer).await);
        *link.vault_permission.lock().await = Some((ip, Instant::now()));
        assert!(!link.take_vault_permission(peer).await);
        *link.vault_permission.lock().await = Some((ip, Instant::now() + Duration::from_secs(60)));
        link.clear_vault_permission().await;
        assert!(!link.library_allowed(peer).await);
        assert!(!link.take_vault_permission(peer).await);
    }
}
