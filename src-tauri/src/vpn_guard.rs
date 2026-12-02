use crate::storage::{list_mounted_drives, toggle_mounted_drive, CloudDriveKind};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const STANDBY_FILENAME: &str = "gdrive_vpn_standby.json";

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
/// - 当检测到用户开启 VPN (`gdrive_reachable == true`)：自动调用 `/api/admin/storage/enable` 热唤醒待机中的 `/gdrive`；
/// - 当检测到用户关闭 VPN (`gdrive_reachable == false`)：自动将运行中的 `/gdrive` 切入待机保护，防止阻塞 `/` 目录浏览。
/// 返回 `true` 表示存储启用状态发生了变更。
pub async fn reconcile_runtime_gdrive_state(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    data_dir: &Path,
    gdrive_reachable: bool,
) -> bool {
    let Ok(drives) = list_mounted_drives(client, base_url, token).await else {
        return false;
    };

    let mut changed = false;

    if gdrive_reachable {
        let standby = read_standby_mounts(data_dir);
        if standby.is_empty() {
            return false;
        }
        let mut woke_mounts = Vec::new();
        for d in &drives {
            let in_standby = standby
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&d.mount_path))
                || d.status.contains("待机保护");
            if d.kind == CloudDriveKind::Gdrive && in_standby {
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
}
