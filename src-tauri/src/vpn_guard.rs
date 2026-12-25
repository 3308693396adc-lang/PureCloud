use crate::storage::{
    is_storage_auth_expired_status, list_mounted_drives, toggle_mounted_drive, CloudDriveKind,
    MountedDriveSummary,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

const STANDBY_FILENAME: &str = "gdrive_vpn_standby.json";
const AUTO_HEAL_COOLDOWN: Duration = Duration::from_secs(30);

fn auto_heal_cooldown_map() -> &'static StdMutex<HashMap<String, Instant>> {
    static MAP: OnceLock<StdMutex<HashMap<String, Instant>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// 判断启用中的 Google Drive 是否处于可自动热重连的网络/代理瞬断异常态（排除 `invalid_grant` 等鉴权过期）
pub fn is_recoverable_network_storage_error(status: &str, disabled: bool) -> bool {
    if disabled {
        return false;
    }
    let trimmed = status.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("work") {
        return false;
    }
    !is_storage_auth_expired_status(trimmed, false)
}

/// 检查挂载列表中是否存在因网络瞬断卡在非 `work` 态、可自动热重连自愈的 Google Drive
pub fn has_recoverable_gdrive_error(drives: &[MountedDriveSummary]) -> bool {
    drives
        .iter()
        .any(|d| d.kind == CloudDriveKind::Gdrive && is_recoverable_network_storage_error(&d.status, d.disabled))
}

fn should_attempt_auto_heal(mount_path: &str, cooldown: Duration) -> bool {
    if cooldown.is_zero() {
        return true;
    }
    let key = mount_path.trim().to_ascii_lowercase();
    let Ok(mut guard) = auto_heal_cooldown_map().lock() else {
        return true;
    };
    if let Some(last) = guard.get(&key) {
        if last.elapsed() < cooldown {
            return false;
        }
    }
    guard.insert(key, Instant::now());
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StandbyStateFile {
    #[serde(default)]
    pub standby_mounts: Vec<String>,
}

fn standby_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STANDBY_FILENAME)
}

/// 读取当前因未开启 VPN 而自动进入待机保护的 Google Drive 挂载路径列表（如 `["/gdrive"]`）
pub fn read_standby_mounts(data_dir: &Path) -> Vec<String> {
    let path = standby_file_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let parsed: StandbyStateFile = serde_json::from_str(&raw).unwrap_or_default();
    let mut out = Vec::new();
    for m in parsed.standby_mounts {
        let clean = m.trim().to_string();
        if !clean.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&clean)) {
            out.push(clean);
        }
    }
    out
}

fn write_standby_mounts(data_dir: &Path, mounts: &[String]) {
    let path = standby_file_path(data_dir);
    let mut dedup: Vec<String> = Vec::new();
    for m in mounts {
        let clean = m.trim().to_string();
        if !clean.is_empty() && !dedup.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
            dedup.push(clean);
        }
    }
    if dedup.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let _ = std::fs::create_dir_all(data_dir);
    let payload = StandbyStateFile {
        standby_mounts: dedup,
    };
    if let Ok(json_str) = serde_json::to_string_pretty(&payload) {
        let _ = std::fs::write(&path, json_str);
    }
}

pub fn add_standby_mounts(data_dir: &Path, mounts: &[String]) {
    let mut current = read_standby_mounts(data_dir);
    for m in mounts {
        if !current.iter().any(|x| x.eq_ignore_ascii_case(m)) {
            current.push(m.clone());
        }
    }
    write_standby_mounts(data_dir, &current);
}

pub fn remove_standby_mounts(data_dir: &Path, mounts: &[String]) {
    let current = read_standby_mounts(data_dir);
    if current.is_empty() {
        return;
    }
    let filtered: Vec<String> = current
        .into_iter()
        .filter(|item| !mounts.iter().any(|rm| rm.eq_ignore_ascii_case(item)))
        .collect();
    write_standby_mounts(data_dir, &filtered);
}

/// 快速检查本地 SQLite `data.db` 或待机列表是否包含任何 Google Drive 存储。
/// 若尚未配置过 Google Drive，冷启动可 0ms 跳过预探测直接拉起 OpenList。
pub fn has_google_drive_configured(data_dir: &Path) -> bool {
    if !read_standby_mounts(data_dir).is_empty() {
        return true;
    }
    let db_path = data_dir.join("data.db");
    if !db_path.exists() {
        return false;
    }
    let Ok(conn) = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(800));
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(1) FROM x_storages WHERE LOWER(driver) LIKE '%google%' OR LOWER(mount_path) LIKE '/gdrive%'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    count > 0
}

/// 在拉起 OpenList 子进程前对 `data.db` 执行无损网络自适应保护：
/// - 无 VPN 时：将启用态的 `GoogleDrive` 置为临时待机 (`disabled = 1`) 并记录到 `gdrive_vpn_standby.json`，
///   彻底消除 OpenList `LoadStorages` 因连接 `googleapis.com` TCP 超时导致的全局 30~60s 死锁阻塞；
/// - 有 VPN 时：将此前自动待机的 `GoogleDrive` 恢复为启用态 (`disabled = 0`)，确保三大网盘全部秒开。
pub fn prepare_sqlite_before_openlist_spawn(data_dir: &Path, gdrive_reachable: bool) {
    let db_path = data_dir.join("data.db");
    if !db_path.exists() {
        return;
    }
    let Ok(conn) = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE) else {
        return;
    };
    let _ = conn.busy_timeout(Duration::from_millis(1500));

    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(1) FROM sqlite_master WHERE type='table' AND name='x_storages'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return;
    }

    if !gdrive_reachable {
        let mut active_gdrives: Vec<String> = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT mount_path FROM x_storages WHERE disabled = 0 AND (LOWER(driver) LIKE '%google%' OR LOWER(mount_path) LIKE '/gdrive%')",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
                for r in rows.flatten() {
                    active_gdrives.push(r);
                }
            }
        }
        if !active_gdrives.is_empty() {
            add_standby_mounts(data_dir, &active_gdrives);
            let _ = conn.execute(
                "UPDATE x_storages SET disabled = 1, status = '未开启 VPN · 待机保护中' WHERE disabled = 0 AND (LOWER(driver) LIKE '%google%' OR LOWER(mount_path) LIKE '/gdrive%')",
                [],
            );
        }
    } else {
        let standby = read_standby_mounts(data_dir);
        if !standby.is_empty() {
            for mp in &standby {
                let _ = conn.execute(
                    "UPDATE x_storages SET disabled = 0, status = 'work' WHERE LOWER(mount_path) = LOWER(?1) AND disabled = 1",
                    [mp],
                );
            }
            write_standby_mounts(data_dir, &[]);
        }
    }

    // /computer 采用按需懒连接策略：每次内核冷启动默认置于待机态，避免电脑关机或 Tailscale 未连时阻塞启动或首页加载
    let _ = conn.execute(
        "UPDATE x_storages SET disabled = 1, status = '懒加载待机 · 点击连接电脑' WHERE disabled = 0 AND LOWER(mount_path) = '/computer'",
        [],
    );

    // 阿里云盘并发自愈：放宽旧版默认 callback_concurrency (2 -> 6)，降低多视频并行预览/跨盘传输触发 callback admission 超时概率
    let aliyun_rows: Vec<(i64, String)> = {
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, addition FROM x_storages WHERE LOWER(driver) LIKE '%aliyun%' AND addition LIKE '%callback_concurrency%'",
        ) {
            if let Ok(mapped) = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            }) {
                for r in mapped.flatten() {
                    out.push(r);
                }
            }
        }
        out
    };
    for (id, raw_add) in aliyun_rows {
        if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw_add) {
            let cur = val
                .get("callback_concurrency")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if cur > 0 && cur < 6 {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("callback_concurrency".to_string(), serde_json::json!(6));
                }
                if let Ok(updated) = serde_json::to_string(&val) {
                    let _ = conn.execute(
                        "UPDATE x_storages SET addition = ?1 WHERE id = ?2",
                        rusqlite::params![updated, id],
                    );
                }
            }
        }
    }
}

/// OpenList 运行期间动态热协调 Google Drive 状态（无需重启 OpenList 进程）：
/// - 当检测到用户开启 VPN (`gdrive_reachable == true`)：
///   1. 自动调用 `/api/admin/storage/enable` 热唤醒待机中的 `/gdrive*`；
///   2. 自动热重连（`disable -> enable`）因启动/切节点瞬断卡在非 `work` 网络异常态的 Google Drive（跳过 `invalid_grant` 鉴权过期，并带冷却防抖）；
/// - 当检测到用户关闭 VPN (`gdrive_reachable == false`)：自动将运行中的 `/gdrive*` 切入待机保护，防止阻塞 `/` 目录浏览。
/// 返回 `true` 表示存储启用状态发生了变更。
pub async fn reconcile_runtime_gdrive_state(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    data_dir: &Path,
    gdrive_reachable: bool,
) -> bool {
    reconcile_runtime_gdrive_state_with_cooldown(
        client,
        base_url,
        token,
        data_dir,
        gdrive_reachable,
        AUTO_HEAL_COOLDOWN,
    )
    .await
}

pub(crate) async fn reconcile_runtime_gdrive_state_with_cooldown(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    data_dir: &Path,
    gdrive_reachable: bool,
    heal_cooldown: Duration,
) -> bool {
    let Ok(drives) = list_mounted_drives(client, base_url, token).await else {
        return false;
    };

    let mut changed = false;

    if gdrive_reachable {
        let standby = read_standby_mounts(data_dir);
        let mut woke_mounts = Vec::new();
        for d in &drives {
            if d.kind != CloudDriveKind::Gdrive {
                continue;
            }
            let in_standby = standby
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&d.mount_path))
                || d.status.contains("待机保护");
            if in_standby {
                if d.disabled {
                    if toggle_mounted_drive(client, base_url, token, d.id, true)
                        .await
                        .is_ok()
                    {
                        woke_mounts.push(d.mount_path.clone());
                        changed = true;
                    }
                } else {
                    woke_mounts.push(d.mount_path.clone());
                }
                continue;
            }

            // 自动热重连自愈：启用中但因冷启动/切节点网络超时卡在非 work 态（排除 invalid_grant 等鉴权失效）
            if is_recoverable_network_storage_error(&d.status, d.disabled)
                && should_attempt_auto_heal(&d.mount_path, heal_cooldown)
            {
                let _ = toggle_mounted_drive(client, base_url, token, d.id, false).await;
                if toggle_mounted_drive(client, base_url, token, d.id, true)
                    .await
                    .is_ok()
                {
                    changed = true;
                }
            }
        }
        if !woke_mounts.is_empty() {
            remove_standby_mounts(data_dir, &woke_mounts);
        }
    } else {
        let mut newly_paused = Vec::new();
        for d in &drives {
            if d.kind == CloudDriveKind::Gdrive && !d.disabled {
                // 先登记待机标记，随后热停用防止拖慢全局请求
                newly_paused.push(d.mount_path.clone());
                add_standby_mounts(data_dir, &[d.mount_path.clone()]);
                if toggle_mounted_drive(client, base_url, token, d.id, false)
                    .await
                    .is_ok()
                {
                    changed = true;
                }
            }
        }
        let _ = newly_paused;
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_standby_sqlite_guard_roundtrip() {
        let temp_dir = std::env::temp_dir().join(format!(
            "cg_vpn_guard_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let db_path = temp_dir.join("data.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE x_storages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    mount_path TEXT,
                    driver TEXT,
                    disabled INTEGER,
                    status TEXT
                );
                INSERT INTO x_storages (mount_path, driver, disabled, status) VALUES ('/aliyun', 'AliyundriveOpen', 0, 'work');
                INSERT INTO x_storages (mount_path, driver, disabled, status) VALUES ('/gdrive', 'GoogleDrive', 0, 'work');
                INSERT INTO x_storages (mount_path, driver, disabled, status) VALUES ('/computer', 'OpenList', 0, 'work');",
            )
            .unwrap();
        }

        assert!(has_google_drive_configured(&temp_dir));

        // 模拟无 VPN 冷启动保护：/gdrive 与 /computer 均应转入 disabled = 1，/aliyun 保持 disabled = 0
        prepare_sqlite_before_openlist_spawn(&temp_dir, false);
        assert_eq!(read_standby_mounts(&temp_dir), vec!["/gdrive".to_string()]);
        {
            let conn = Connection::open(&db_path).unwrap();
            let ali_dis: i64 = conn
                .query_row("SELECT disabled FROM x_storages WHERE mount_path='/aliyun'", [], |r| r.get(0))
                .unwrap();
            let gd_dis: i64 = conn
                .query_row("SELECT disabled FROM x_storages WHERE mount_path='/gdrive'", [], |r| r.get(0))
                .unwrap();
            let comp_dis: i64 = conn
                .query_row("SELECT disabled FROM x_storages WHERE mount_path='/computer'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ali_dis, 0);
            assert_eq!(gd_dis, 1);
            assert_eq!(comp_dis, 1);
        }

        // 模拟开启 VPN 后启动：/gdrive 自动恢复 disabled = 0，而 /computer 仍保持按需懒加载待机态
        prepare_sqlite_before_openlist_spawn(&temp_dir, true);
        assert!(read_standby_mounts(&temp_dir).is_empty());
        {
            let conn = Connection::open(&db_path).unwrap();
            let gd_dis: i64 = conn
                .query_row("SELECT disabled FROM x_storages WHERE mount_path='/gdrive'", [], |r| r.get(0))
                .unwrap();
            let comp_dis: i64 = conn
                .query_row("SELECT disabled FROM x_storages WHERE mount_path='/computer'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(gd_dis, 0);
            assert_eq!(comp_dis, 1);
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_pc_bug_034_runtime_reconcile_auto_heals_network_error_without_touching_invalid_grant() {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex;

        assert!(is_recoverable_network_storage_error(
            "Post https://www.googleapis.com/oauth2/v4/token: dial tcp: i/o timeout",
            false
        ));
        assert!(!is_recoverable_network_storage_error("invalid_grant", false));
        assert!(!is_recoverable_network_storage_error("work", false));
        assert!(!is_recoverable_network_storage_error("timeout", true));

        let temp_dir = std::env::temp_dir().join(format!(
            "cg_vpn_guard_heal_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        add_standby_mounts(&temp_dir, &["/gdrive_standby".to_string()]);

        struct MockOpenList {
            records: Vec<serde_json::Value>,
            calls: Vec<String>,
        }

        let state = Arc::new(Mutex::new(MockOpenList {
            records: vec![
                serde_json::json!({
                    "id": 101,
                    "mount_path": "/gdrive_net_err",
                    "driver": "GoogleDrive",
                    "remark": "网络瞬断盘",
                    "status": "Post https://www.googleapis.com/oauth2/v4/token: dial tcp 142.250.0.1:443: i/o timeout",
                    "disabled": false,
                    "order": 1,
                    "modified": ""
                }),
                serde_json::json!({
                    "id": 102,
                    "mount_path": "/gdrive_expired",
                    "driver": "GoogleDrive",
                    "remark": "令牌失效盘",
                    "status": "invalid_grant",
                    "disabled": false,
                    "order": 2,
                    "modified": ""
                }),
                serde_json::json!({
                    "id": 103,
                    "mount_path": "/gdrive_standby",
                    "driver": "GoogleDrive",
                    "remark": "待机保护盘",
                    "status": "未开启 VPN · 待机保护中",
                    "disabled": true,
                    "order": 3,
                    "modified": ""
                }),
            ],
            calls: vec![],
        }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_state = state.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let st = srv_state.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let resp_json = {
                        let mut g = st.lock().await;
                        if path.starts_with("/api/admin/storage/list") {
                            serde_json::json!({
                                "code": 200,
                                "message": "success",
                                "data": { "content": g.records.clone() }
                            })
                        } else if path.starts_with("/api/admin/storage/disable") {
                            let id: i64 = path
                                .split("id=")
                                .nth(1)
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            g.calls.push(format!("disable:{id}"));
                            if let Some(rec) = g
                                .records
                                .iter_mut()
                                .find(|r| r.get("id").and_then(|v| v.as_i64()) == Some(id))
                            {
                                rec["disabled"] = serde_json::json!(true);
                            }
                            serde_json::json!({ "code": 200, "message": "success", "data": null })
                        } else if path.starts_with("/api/admin/storage/enable") {
                            let id: i64 = path
                                .split("id=")
                                .nth(1)
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            g.calls.push(format!("enable:{id}"));
                            if let Some(rec) = g
                                .records
                                .iter_mut()
                                .find(|r| r.get("id").and_then(|v| v.as_i64()) == Some(id))
                            {
                                rec["disabled"] = serde_json::json!(false);
                                rec["status"] = serde_json::json!("work");
                            }
                            serde_json::json!({ "code": 200, "message": "success", "data": null })
                        } else {
                            serde_json::json!({ "code": 404, "message": "not found" })
                        }
                    };
                    let bytes = serde_json::to_vec(&resp_json).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&bytes).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base_url = format!("http://{addr}");

        let changed = reconcile_runtime_gdrive_state_with_cooldown(
            &client,
            &base_url,
            "tk",
            &temp_dir,
            true,
            Duration::ZERO,
        )
        .await;
        assert!(changed);
        assert!(read_standby_mounts(&temp_dir).is_empty());

        let g = state.lock().await;
        assert_eq!(g.calls, vec!["disable:101", "enable:101", "enable:103"]);
        assert_eq!(g.records[0]["status"].as_str(), Some("work"));
        assert_eq!(g.records[1]["status"].as_str(), Some("invalid_grant"));
        assert_eq!(g.records[2]["status"].as_str(), Some("work"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
