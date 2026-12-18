use super::{
    decrypt_vault_with_raw_key, encrypt_bytes_with_prefix, is_virtual_or_unusable_lan_iface,
    SyncVaultPayload, VAULT_PREFIX_V2,
};
use curve25519_dalek::{edwards::CompressedEdwardsY, traits::IsIdentity};
use futures_util::future::join_all;
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{watch, Semaphore};
use tokio::time::{timeout, timeout_at, Instant};

const PAIR_HEADER: &[u8; 4] = b"CGP3";
const DISCOVERY_PROBE: &[u8; 4] = b"CGD3";
const DISCOVERY_REPLY: &[u8; 4] = b"CGR3";
const SPAKE_MESSAGE_LEN: usize = 33;
const READY: u8 = 0;
const INVALID: u8 = 1;
const LOCKED: u8 = 2;
pub(super) const MAX_VAULT_BYTES: usize = 8 * 1024 * 1024;
const MAX_PAIR_ATTEMPTS: usize = 15;
const PAIR_TIMEOUT: Duration = Duration::from_secs(8);
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1400);
const DISCOVERY_RETRY: Duration = Duration::from_millis(280);

pub(super) fn ipv4_interfaces() -> Vec<(String, if_addrs::Ifv4Addr)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(if_addrs::Interface::is_oper_up)
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(addr)
                if !is_virtual_or_unusable_lan_iface(addr.ip, &interface.name) =>
            {
                Some((interface.name, addr))
            }
            _ => None,
        })
        .collect()
}

pub(super) fn serve_discovery(
    socket: UdpSocket,
    port: u16,
    mut stop: watch::Receiver<bool>,
    deadline: Instant,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut packet = [0u8; 64];
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = tokio::time::sleep_until(deadline) => break,
                result = socket.recv_from(&mut packet) => {
                    let Ok((20, peer)) = result else { continue };
                    if &packet[..4] == DISCOVERY_PROBE {
                        let mut reply = [0u8; 22];
                        reply[..4].copy_from_slice(DISCOVERY_REPLY);
                        reply[4..20].copy_from_slice(&packet[4..20]);
                        reply[20..].copy_from_slice(&port.to_be_bytes());
                        let _ = socket.send_to(&reply, peer).await;
                    }
                }
            }
        }
    })
}

async fn discover_on_interface(
    ip: Ipv4Addr,
    broadcast: Option<Ipv4Addr>,
    unicast_targets: Vec<Ipv4Addr>,
    port: u16,
    probe: [u8; 20],
    ignore_peer: impl Fn(SocketAddr) -> bool,
) -> Vec<SocketAddr> {
    let Ok(socket) = UdpSocket::bind((ip, 0)).await else {
        return Vec::new();
    };
    let broadcast = broadcast.filter(|_| socket.set_broadcast(true).is_ok());
    let started = Instant::now();
    let deadline = started + DISCOVERY_TIMEOUT;
    let mut interval = tokio::time::interval(DISCOVERY_RETRY);
    let mut packet = [0u8; 64];
    let mut addresses = Vec::new();
    let mut tried_unicast = false;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            _ = interval.tick() => {
                if let Some(target) = broadcast {
                    let _ = socket.send_to(&probe, (target, port)).await;
                }
                if !tried_unicast && addresses.is_empty()
                    && (broadcast.is_none() || started.elapsed() >= DISCOVERY_RETRY * 2)
                {
                    // Some access points filter broadcast while allowing traffic between peers.
                    // Send the same nonce-only probe once to neighbors on this interface.
                    tried_unicast = true;
                    let _ = timeout_at(deadline, async {
                        for target in &unicast_targets {
                            let _ = socket.send_to(&probe, (*target, port)).await;
                        }
                    })
                    .await;
                }
            }
            result = socket.recv_from(&mut packet) => {
                let Ok((22, mut peer)) = result else { continue };
                if &packet[..4] != DISCOVERY_REPLY || packet[4..20] != probe[4..] {
                    continue;
                }
                peer.set_port(u16::from_be_bytes([packet[20], packet[21]]));
                if peer.port() != 0 && !ignore_peer(peer) && !addresses.contains(&peer) {
                    addresses.push(peer);
                    if addresses.len() == 8 {
                        break;
                    }
                }
            }
        }
    }
    addresses
}

fn unicast_targets(address: &if_addrs::Ifv4Addr) -> Vec<Ipv4Addr> {
    let ip = u32::from(address.ip);
    let prefix = address.prefixlen;
    if !address.ip.is_private() || !(1..=30).contains(&prefix) {
        return Vec::new();
    }
    let mask = u32::MAX << (32 - prefix);
    let subnet = ip & mask;
    let broadcast = subnet | !mask;
    // Bound discovery on large networks to the local /24 within the actual subnet.
    let block = ip & 0xffffff00;
    let first = (subnet + 1).max(block);
    let last = (broadcast - 1).min(block | 255);
    (first..=last).filter(|peer| *peer != ip).map(Ipv4Addr::from).collect()
}

async fn discover(port: u16, sender_on_this_device: Option<u16>) -> Vec<SocketAddr> {
    let interfaces = ipv4_interfaces();
    let local_ips: HashSet<_> = interfaces.iter().map(|(_, addr)| addr.ip).collect();
    let ignore_peer = |peer: SocketAddr| {
        let is_local = match peer.ip() {
            std::net::IpAddr::V4(ip) => ip.is_loopback() || local_ips.contains(&ip),
            _ => false,
        };
        is_local && sender_on_this_device == Some(peer.port())
    };
    let mut routes: Vec<_> = interfaces
        .into_iter()
        .map(|(_, addr)| (
            addr.ip,
            addr.broadcast.filter(|broadcast| *broadcast != addr.ip),
            unicast_targets(&addr),
        ))
        .collect();
    routes.extend([
        (Ipv4Addr::UNSPECIFIED, Some(Ipv4Addr::BROADCAST), Vec::new()),
        (Ipv4Addr::LOCALHOST, Some(Ipv4Addr::LOCALHOST), Vec::new()),
    ]);
    let mut probe = [0u8; 20];
    probe[..4].copy_from_slice(DISCOVERY_PROBE);
    rand::thread_rng().fill_bytes(&mut probe[4..]);
    let mut seen = HashSet::new();
    join_all(
        routes
            .into_iter()
            .map(|(ip, broadcast, peers)| {
                discover_on_interface(ip, broadcast, peers, port, probe, &ignore_peer)
            }),
    )
    .await
    .into_iter()
    .flatten()
    .filter(|peer| seen.insert(*peer))
    .take(8)
    .collect()
}

pub(super) struct Sender {
    pub short_code: String,
    pub qr_path: String,
    pub qr_blob: String,
    pub compressed_vault: Vec<u8>,
    pub pulled: Arc<AtomicUsize>,
    attempts: AtomicUsize,
}

impl Sender {
    pub fn new(
        short_code: String,
        qr_path: String,
        qr_blob: String,
        compressed_vault: Vec<u8>,
        pulled: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            short_code,
            qr_path,
            qr_blob,
            compressed_vault,
            pulled,
            attempts: AtomicUsize::new(0),
        }
    }

    pub fn serve(
        self,
        listener: TcpListener,
        mut stop: watch::Receiver<bool>,
        deadline: Instant,
    ) -> tokio::task::JoinHandle<()> {
        let sender = Arc::new(self);
        let connections = Arc::new(Semaphore::new(16));
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = stop.changed() => break,
                    _ = tokio::time::sleep_until(deadline) => break,
                    result = listener.accept() => {
                        let Ok((stream, _)) = result else { continue };
                        let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
                        let sender = sender.clone();
                        let mut connection_stop = stop.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            tokio::select! {
                                biased;
                                _ = connection_stop.wait_for(|stopped| *stopped) => {}
                                _ = tokio::time::sleep_until(deadline) => {}
                                _ = timeout(PAIR_TIMEOUT, sender.handle(stream)) => {}
                            }
                        });
                    }
                }
            }
        })
    }

    async fn handle(&self, mut stream: TcpStream) -> io::Result<()> {
        let mut header = [0u8; 4];
        stream.read_exact(&mut header).await?;
        if &header == PAIR_HEADER {
            self.send_paired_vault(&mut stream).await?;
        } else if &header == b"GET " {
            self.send_qr_vault(&mut stream).await?;
        }
        stream.shutdown().await
    }

    async fn send_qr_vault(&self, stream: &mut TcpStream) -> io::Result<()> {
        let mut first_line = String::new();
        let mut reader = BufReader::new((&mut *stream).take(2048));
        reader.read_line(&mut first_line).await?;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        let found = first_line.ends_with('\n')
            && first_line.split_whitespace().next() == Some(self.qr_path.as_str());
        let (status, body) = if found {
            ("200 OK", self.qr_blob.as_str())
        } else {
            ("404 Not Found", "Not Found")
        };
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await?;
        stream.write_all(body.as_bytes()).await?;
        if found {
            self.pulled.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    async fn send_paired_vault(&self, stream: &mut TcpStream) -> io::Result<()> {
        let mut client_message = [0u8; SPAKE_MESSAGE_LEN];
        stream.read_exact(&mut client_message).await?;
        if self
            .attempts
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_PAIR_ATTEMPTS).then_some(n + 1)
            })
            .is_err()
        {
            return stream.write_u8(LOCKED).await;
        }
        let (receiver, sender) = pairing_identities();
        let (exchange, server_message) = Spake2::<Ed25519Group>::start_b(
            &Password::new(self.short_code.as_bytes()),
            &receiver,
            &sender,
        );
        let Some((confirm, vault_key)) = finish_pairing(exchange, &client_message) else {
            return stream.write_u8(INVALID).await;
        };
        stream.write_u8(READY).await?;
        stream.write_all(&server_message).await?;
        let mut proof = [0u8; 32];
        stream.read_exact(&mut proof).await?;
        if !bool::from(proof.ct_eq(&confirm)) {
            return stream.write_u8(INVALID).await;
        }
        let blob = encrypt_bytes_with_prefix(VAULT_PREFIX_V2, &self.compressed_vault, &vault_key)
            .map_err(io::Error::other)?;
        let size = u32::try_from(blob.len())
            .ok()
            .filter(|size| *size as usize <= MAX_VAULT_BYTES)
            .ok_or_else(|| io::Error::other("sync vault too large"))?;
        stream.write_u8(READY).await?;
        stream.write_u32(size).await?;
        stream.write_all(blob.as_bytes()).await?;
        self.pulled.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn pairing_identities() -> (Identity, Identity) {
    (
        Identity::new(b"PureCloud LAN v3 receiver"),
        Identity::new(b"PureCloud LAN v3 sender"),
    )
}

fn finish_pairing(
    exchange: Spake2<Ed25519Group>,
    peer: &[u8; SPAKE_MESSAGE_LEN],
) -> Option<([u8; 32], [u8; 32])> {
    let point = CompressedEdwardsY::from_slice(&peer[1..]).ok()?.decompress()?;
    if point.is_identity() || !point.is_torsion_free() {
        return None;
    }
    let secret = exchange.finish(peer).ok()?;
    let kdf = Hkdf::<Sha256>::new(Some(b"PureCloud LAN v3"), &secret);
    let mut confirm = [0; 32];
    let mut vault_key = [0; 32];
    kdf.expand(b"receiver-to-sender confirmation", &mut confirm).ok()?;
    kdf.expand(b"sender-to-receiver vault", &mut vault_key).ok()?;
    Some((confirm, vault_key))
}

#[derive(Debug)]
enum PairError {
    Transport,
    Incompatible,
    InvalidCode,
    Locked,
}

impl From<io::Error> for PairError {
    fn from(_: io::Error) -> Self {
        Self::Transport
    }
}

fn read_pair_status(status: u8) -> Result<(), PairError> {
    match status {
        READY => Ok(()),
        INVALID => Err(PairError::InvalidCode),
        LOCKED => Err(PairError::Locked),
        _ => Err(PairError::Incompatible),
    }
}

async fn receive(peer: SocketAddr, short_code: &str) -> Result<SyncVaultPayload, PairError> {
    let mut stream = timeout(Duration::from_secs(2), TcpStream::connect(peer))
        .await
        .map_err(|_| PairError::Transport)??;
    let (receiver, sender) = pairing_identities();
    let (exchange, client_message) = Spake2::<Ed25519Group>::start_a(
        &Password::new(short_code.as_bytes()),
        &receiver,
        &sender,
    );
    stream.write_all(PAIR_HEADER).await?;
    stream.write_all(&client_message).await?;
    read_pair_status(stream.read_u8().await.map_err(|_| PairError::Incompatible)?)?;
    let mut server_message = [0u8; SPAKE_MESSAGE_LEN];
    stream.read_exact(&mut server_message).await?;
    let (confirm, vault_key) =
        finish_pairing(exchange, &server_message).ok_or(PairError::Incompatible)?;
    stream.write_all(&confirm).await?;
    read_pair_status(stream.read_u8().await?)?;
    let size = stream.read_u32().await? as usize;
    if size == 0 || size > MAX_VAULT_BYTES {
        return Err(PairError::Incompatible);
    }
    let mut blob = vec![0; size];
    stream.read_exact(&mut blob).await?;
    let blob = std::str::from_utf8(&blob).map_err(|_| PairError::Incompatible)?;
    decrypt_vault_with_raw_key(blob, &vault_key).map_err(|_| PairError::Incompatible)
}

async fn manual_addresses(raw: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let value = raw.trim().trim_end_matches('/');
    let input = if value.contains("://") { value.to_owned() } else { format!("http://{value}") };
    let url = reqwest::Url::parse(&input)
        .ok()
        .filter(|url| url.path() == "/" && url.query().is_none() && url.fragment().is_none()
            && url.username().is_empty() && url.password().is_none())
        .ok_or_else(|| "请填写发送端显示的 IP:端口，例如 192.168.1.5:45244".to_string())?;
    let host = url.host_str().ok_or("发送端地址缺少主机")?;
    let resolved = timeout(
        Duration::from_secs(2),
        tokio::net::lookup_host((host, url.port().unwrap_or(port))),
    )
    .await
    .map_err(|_| "解析发送端地址超时")?
    .map_err(|_| "无法解析发送端地址")?;
    Ok(resolved.filter(SocketAddr::is_ipv4).take(8).collect())
}

pub(super) async fn pull(
    short_code: &str,
    explicit_host: Option<&str>,
    discovery_port: u16,
    sender_on_this_device: Option<u16>,
) -> Result<SyncVaultPayload, String> {
    let peers = match explicit_host {
        Some(host) => manual_addresses(host, discovery_port).await?,
        None => discover(discovery_port, sender_on_this_device).await,
    };
    if peers.is_empty() {
        return Err("未找到发送端。请确认两端连接同一 Wi-Fi，且发送端的同步码仍在有效期内。也可粘贴发送端复制的短码和地址。".into());
    }
    let mut best_error = "无法连接发送端。请核对 IP:端口、局域网访问权限或使用离线码。";
    let mut best_priority = 0;
    // 同一发送端可能从多个接口回应。依次尝试，避免多次拉取同一份配置。
    for peer in peers {
        let result = timeout(PAIR_TIMEOUT, receive(peer, short_code))
            .await
            .unwrap_or(Err(PairError::Transport));
        let (priority, error) = match result {
            Ok(vault) => return Ok(vault),
            Err(PairError::InvalidCode) => (3, "同步码不匹配。请核对发送端当前显示的 6 位数字。"),
            Err(PairError::Locked) => (2, "发送端已达到配对尝试上限。请在发送端刷新同步码。"),
            Err(PairError::Incompatible) => (1, "同步协议握手失败。请确认两端都已更新到兼容版本。"),
            Err(PairError::Transport) => continue,
        };
        if priority > best_priority {
            best_error = error;
            best_priority = priority;
        }
    }
    Err(best_error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pc_bug_018_unicast_targets_respect_subnet_and_exclude_own_address() {
        let mut address = if_addrs::Ifv4Addr {
            ip: Ipv4Addr::new(192, 168, 50, 6),
            netmask: Ipv4Addr::new(255, 255, 255, 252),
            prefixlen: 30,
            broadcast: Some(Ipv4Addr::new(192, 168, 50, 7)),
        };
        assert_eq!(unicast_targets(&address), vec![Ipv4Addr::new(192, 168, 50, 5)]);
        address.prefixlen = 16;
        let targets = unicast_targets(&address);
        assert_eq!(targets.len(), 255);
        assert!(targets.iter().all(|ip| ip.octets()[..3] == [192, 168, 50]));
        assert!(!targets.contains(&address.ip));
        address.ip = Ipv4Addr::new(100, 68, 50, 6);
        assert!(unicast_targets(&address).is_empty());
    }

    #[tokio::test]
    async fn test_pc_bug_018_unicast_discovery_pairs_when_broadcast_cannot_reach_sender() {
        let local = Ipv4Addr::LOCALHOST;
        let discovery = UdpSocket::bind((local, 0)).await.unwrap();
        let discovery_port = discovery.local_addr().unwrap().port();
        let own_ip = Ipv4Addr::new(127, 0, 0, 2);
        let own_discovery = UdpSocket::bind((own_ip, discovery_port)).await.unwrap();
        let listener = TcpListener::bind((local, 0)).await.unwrap();
        let peer = listener.local_addr().unwrap();
        let own_peer = SocketAddr::from((own_ip, peer.port()));
        let vault: SyncVaultPayload = serde_json::from_value(serde_json::json!({
            "version": 2, "exported_at": "fixture", "source_os": "fixture-sender",
            "video_cookies_raw": "synthetic credentials for the loopback test"
        })).unwrap();
        let pulled = Arc::new(AtomicUsize::new(0));
        let (stop, stopped) = watch::channel(false);
        let sender = Sender::new(
            "001246".to_owned(),
            "/unused".to_owned(),
            String::new(),
            super::super::compress_vault(&vault).unwrap(),
            pulled.clone(),
        ).serve(listener, stopped, Instant::now() + Duration::from_secs(10));

        let mut probe = [17; 20];
        probe[..4].copy_from_slice(DISCOVERY_PROBE);
        let own_responder = tokio::spawn(async move {
            let mut received = [0; 64];
            let (size, client) = own_discovery.recv_from(&mut received).await.unwrap();
            assert_eq!(&received[..size], &probe);
            let mut reply = [0; 22];
            reply[..4].copy_from_slice(DISCOVERY_REPLY);
            reply[4..20].copy_from_slice(&received[4..size]);
            reply[20..].copy_from_slice(&own_peer.port().to_be_bytes());
            assert_eq!(own_discovery.send_to(&reply, client).await.unwrap(), reply.len());
        });
        let responder = tokio::spawn(async move {
            let mut received = [0; 64];
            let (size, client) = discovery.recv_from(&mut received).await.unwrap();
            assert_eq!(&received[..size], &probe);
            assert_eq!(client.ip(), local);
            let mut reply = [0; 22];
            reply[..4].copy_from_slice(DISCOVERY_REPLY);
            reply[4..20].copy_from_slice(&received[4..size]);
            reply[20..].copy_from_slice(&peer.port().to_be_bytes());
            assert_eq!(discovery.send_to(&reply, client).await.unwrap(), reply.len());
        });
        let peers = discover_on_interface(
            local, Some(own_ip), vec![local], discovery_port, probe, |peer| peer == own_peer,
        ).await;
        assert_eq!(peers, vec![peer]);
        timeout(Duration::from_secs(2), own_responder)
            .await
            .unwrap()
            .unwrap();
        responder.await.unwrap();
        let received = receive(peers[0], "001246").await.unwrap();
        assert_eq!(received.source_os, vault.source_os);
        assert_eq!(received.video_cookies_raw, vault.video_cookies_raw);
        assert!(matches!(receive(peer, "001247").await, Err(PairError::InvalidCode)));
        stop.send(true).unwrap();
        sender.await.unwrap();
        assert_eq!(pulled.load(Ordering::Relaxed), 1);
    }
}
