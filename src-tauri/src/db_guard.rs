//! OpenList SQLite 在线快照与启动前恢复。

use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BACKUP_SUBDIR: &str = "db_backups";
const LATEST_BACKUP_NAME: &str = "data.db.latest";
const SNAPSHOT_PREFIX: &str = "data.db.bak.";
const INTENTIONAL_EMPTY_MARKER: &str = ".user_cleared_all_drives";
const MAX_SNAPSHOT_GENERATIONS: usize = 5;
static DB_OPERATIONS: Mutex<()> = Mutex::new(());
static NEXT_STAGING_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbInspection {
    Missing,
    Healthy { storage_count: usize },
    EmptyValid,
    Corrupt(String),
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbHealOutcome {
    AlreadyHealthy {
        storage_count: usize,
    },
    IntentionalEmpty,
    Restored {
        backup_path: PathBuf,
        storage_count: usize,
        reason: String,
    },
    NoBackupAvailable,
    Deferred(String),
}

pub fn backup_dir_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BACKUP_SUBDIR)
}

fn intentional_empty_marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join(INTENTIONAL_EMPTY_MARKER)
}

fn unix_millis_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn staging_id() -> String {
    format!(
        "{}.{}.{}",
        unix_millis_now(),
        std::process::id(),
        NEXT_STAGING_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// 记录最后一次主动清空。恢复只会使用写在这次清空之后的健康快照。
pub fn mark_intentional_empty(data_dir: &Path) -> Result<(), String> {
    let _guard = DB_OPERATIONS.lock().unwrap_or_else(|err| err.into_inner());
    fs::create_dir_all(data_dir).map_err(|err| err.to_string())?;
    let staged = data_dir.join(format!(".user_cleared_all_drives.{}.tmp", staging_id()));
    let marker = intentional_empty_marker_path(data_dir);
    let result = fs::write(&staged, format!("cleared_at_ms={}\n", unix_millis_now()))
        .and_then(|()| sync_file(&staged))
        .and_then(|()| fs::rename(&staged, marker));
    if result.is_err() {
        let _ = fs::remove_file(staged);
    }
    result.map_err(|err| format!("无法记录挂载清空状态: {err}"))
}

fn inspect_error(context: &str, err: rusqlite::Error) -> DbInspection {
    let message = format!("{context}: {err}");
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => DbInspection::Corrupt(message),
        _ => DbInspection::Unavailable(message),
    }
}

/// 对指定 SQLite 数据库文件做只读完整性检查并统计非测试挂载数量。
pub fn inspect_openlist_db(db_path: &Path) -> DbInspection {
    let meta_len = match fs::metadata(db_path) {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return DbInspection::Unavailable("数据库路径不是文件".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return DbInspection::Missing,
        Err(e) => return DbInspection::Unavailable(format!("无法读取数据库元数据: {e}")),
    };
    if meta_len == 0 {
        return DbInspection::Corrupt("数据库文件长度为 0 字节".to_string());
    }

    let conn = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => return inspect_error("无法打开 SQLite 文件", e),
    };
    let _ = conn.busy_timeout(Duration::from_millis(1200));
    if let Err(err) = conn.execute_batch("BEGIN") {
        return inspect_error("无法开始 SQLite 检查", err);
    }

    let quick_check: Result<String, _> =
        conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0));
    match quick_check {
        Ok(status) if status.eq_ignore_ascii_case("ok") => {}
        Ok(other) => return DbInspection::Corrupt(format!("PRAGMA quick_check 异常: {other}")),
        Err(e) => return inspect_error("PRAGMA quick_check 失败", e),
    }

    let has_table: i64 = match conn.query_row(
            "SELECT COUNT(1) FROM sqlite_master WHERE type='table' AND name='x_storages'",
            [],
            |row| row.get(0),
        ) {
        Ok(count) => count,
        Err(err) => return inspect_error("无法检查挂载表", err),
    };
    if has_table == 0 {
        return DbInspection::EmptyValid;
    }

    let storage_count: i64 = match conn.query_row(
            "SELECT COUNT(1) FROM x_storages WHERE mount_path IS NOT NULL AND TRIM(mount_path) != '' AND mount_path NOT LIKE '/smoke_%'",
            [],
            |row| row.get(0),
        ) {
        Ok(count) => count,
        Err(err) => return inspect_error("无法读取挂载数量", err),
    };

    if storage_count > 0 {
        DbInspection::Healthy {
            storage_count: storage_count as usize,
        }
    } else {
        DbInspection::EmptyValid
    }
}

/// 使用 SQLite 原生 `VACUUM INTO` 将 `src_db` 在线一致性原子克隆到 `dst_db`（先写 `.tmp` 再原子 `rename`）。
fn atomic_sqlite_online_backup(src_db: &Path, dst_db: &Path) -> Result<(), String> {
    if let Some(parent) = dst_db.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建备份目录失败: {e}"))?;
    }
    let tmp_path = dst_db.with_extension(format!("{}.tmp", staging_id()));

    let result = (|| {
        let src_conn = Connection::open_with_flags(
            src_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("打开源数据库失败: {e}"))?;
        let _ = src_conn.busy_timeout(Duration::from_millis(1500));

        let tmp_str = tmp_path.to_string_lossy().to_string();
        src_conn
            .execute("VACUUM INTO ?1", [&tmp_str])
            .map_err(|e| format!("执行 SQLite 在线 VACUUM INTO 备份失败: {e}"))?;
        drop(src_conn);
        let inspected = inspect_openlist_db(&tmp_path);
        if !matches!(inspected, DbInspection::Healthy { .. }) {
            return Err(format!("临时备份完整性校验未通过: {inspected:?}"));
        }
        sync_file(&tmp_path).map_err(|err| format!("刷盘数据库快照失败: {err}"))?;
        fs::rename(&tmp_path, dst_db).map_err(|err| format!("原子落盘数据库快照失败: {err}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn sync_file(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()
}

/// 当且仅当 `data_dir/data.db` 健康且非空时，原子保存快照并轮转。
pub fn backup_healthy_db(data_dir: &Path) -> Result<Option<PathBuf>, String> {
    let _guard = DB_OPERATIONS.lock().unwrap_or_else(|err| err.into_inner());
    let db_path = data_dir.join("data.db");
    match inspect_openlist_db(&db_path) {
        DbInspection::Healthy { .. } => backup_after_inspection(data_dir, &db_path).map(Some),
        DbInspection::Unavailable(err) => Err(err),
        _ => Ok(None),
    }
}

fn backup_after_inspection(data_dir: &Path, db_path: &Path) -> Result<PathBuf, String> {
    let bdir = backup_dir_path(data_dir);
    let latest_path = bdir.join(LATEST_BACKUP_NAME);
    atomic_sqlite_online_backup(db_path, &latest_path)?;
    let generation = staging_id();
    let staged = bdir.join(format!("snapshot.{generation}.tmp"));
    let snapshot = bdir.join(format!("{SNAPSHOT_PREFIX}{generation}"));
    let backup = fs::copy(&latest_path, &staged)
        .and_then(|_| sync_file(&staged))
        .and_then(|()| fs::rename(&staged, snapshot));
    if backup.is_ok() {
        prune_old_snapshots(&bdir);
    } else {
        let _ = fs::remove_file(staged);
    }
    Ok(latest_path)
}

fn prune_old_snapshots(bdir: &Path) {
    let Ok(entries) = std::fs::read_dir(bdir) else {
        return;
    };
    let mut snaps: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with(SNAPSHOT_PREFIX))
        })
        .collect();
    snaps.sort();
    if snaps.len() > MAX_SNAPSHOT_GENERATIONS {
        let drop_count = snaps.len() - MAX_SNAPSHOT_GENERATIONS;
        for old in snaps.into_iter().take(drop_count) {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// 按最新优先顺序列出全部候选健康备份文件。
fn find_latest_healthy_backup(
    data_dir: &Path,
    last_intentional_clear: Option<SystemTime>,
) -> Option<(PathBuf, usize)> {
    let bdir = backup_dir_path(data_dir);
    if !bdir.is_dir() {
        return None;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let latest = bdir.join(LATEST_BACKUP_NAME);
    if latest.is_file() {
        candidates.push(latest);
    }

    if let Ok(entries) = std::fs::read_dir(&bdir) {
        let mut snaps: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with(SNAPSHOT_PREFIX))
            })
            .collect();
        snaps.sort();
        snaps.reverse();
        candidates.extend(snaps);
    }

    for cand in candidates {
        if last_intentional_clear.is_some_and(|cleared| {
            !fs::metadata(&cand)
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified > cleared)
        }) {
            continue;
        }
        if let DbInspection::Healthy { storage_count } = inspect_openlist_db(&cand) {
            if storage_count > 0 {
                return Some((cand, storage_count));
            }
        }
    }
    None
}

fn restore_snapshot(data_dir: &Path, backup: &Path) -> Result<(), String> {
    let id = staging_id();
    let staged = data_dir.join(format!("data.db.restore.{id}.tmp"));
    let quarantine = data_dir.join(format!("data.db.corrupt.{id}"));
    let mut moved = Vec::new();
    let result = (|| {
        fs::copy(backup, &staged).map_err(|err| format!("暂存数据库快照失败: {err}"))?;
        sync_file(&staged).map_err(|err| format!("刷盘恢复快照失败: {err}"))?;
        if !matches!(inspect_openlist_db(&staged), DbInspection::Healthy { .. }) {
            return Err("恢复快照完整性校验失败".into());
        }
        if matches!(
            inspect_openlist_db(&data_dir.join("data.db")),
            DbInspection::Unavailable(_) | DbInspection::Healthy { .. }
        ) {
            return Err("原数据库的状态已变化，请稍后重试".into());
        }
        for file in ["data.db", "data.db-wal", "data.db-shm", "data.db-journal"] {
            let active = data_dir.join(file);
            if active.try_exists().map_err(|err| err.to_string())? {
                fs::create_dir_all(&quarantine).map_err(|err| err.to_string())?;
                let saved = quarantine.join(file);
                fs::rename(&active, &saved).map_err(|err| format!("隔离 {file} 失败: {err}"))?;
                moved.push((active, saved));
            }
        }
        // 发布时不覆盖可能刚由其他进程建立的数据库。
        fs::hard_link(&staged, data_dir.join("data.db"))
            .map_err(|err| format!("发布恢复快照失败: {err}"))
    })();
    let _ = fs::remove_file(staged);
    if let Err(err) = result {
        for (active, saved) in moved.into_iter().rev() {
            if let Err(rollback) = fs::hard_link(&saved, &active) {
                log::warn!("[db_guard] 无法恢复隔离文件，保留 {}: {rollback}", saved.display());
            } else {
                let _ = fs::remove_file(saved);
            }
        }
        return Err(err);
    }
    Ok(())
}

/// 在 OpenList 持有数据库之前检查并恢复快照。
pub fn heal_db_before_openlist_spawn(data_dir: &Path) -> DbHealOutcome {
    let _guard = DB_OPERATIONS.lock().unwrap_or_else(|err| err.into_inner());
    let db_path = data_dir.join("data.db");
    let last_clear = match fs::metadata(intentional_empty_marker_path(data_dir))
        .and_then(|meta| meta.modified())
    {
        Ok(modified) => Some(modified),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return DbHealOutcome::Deferred(format!("无法读取挂载清空状态: {err}")),
    };
    match inspect_openlist_db(&db_path) {
        DbInspection::Healthy { storage_count } => {
            let latest = backup_dir_path(data_dir).join(LATEST_BACKUP_NAME);
            if !latest.is_file() {
                let _ = backup_after_inspection(data_dir, &db_path);
            }
            DbHealOutcome::AlreadyHealthy { storage_count }
        }
        DbInspection::Unavailable(err) => DbHealOutcome::Deferred(err),
        other => {
            let Some((backup_path, storage_count)) = find_latest_healthy_backup(data_dir, last_clear)
            else {
                return if last_clear.is_some() {
                    DbHealOutcome::IntentionalEmpty
                } else {
                    DbHealOutcome::NoBackupAvailable
                };
            };
            if let Err(err) = restore_snapshot(data_dir, &backup_path) {
                return DbHealOutcome::Deferred(err);
            }
            let reason = format!("{other:?}");
            log::warn!("[db_guard] {reason}，已恢复 {storage_count} 个挂载配置");
            DbHealOutcome::Restored {
                backup_path,
                storage_count,
                reason,
            }
        }
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_cloudglass_app_OpenListForegroundService_nativePrepareOpenListDb(
    mut env: jni::JNIEnv<'_>,
    _service: jni::objects::JObject<'_>,
    data_dir: jni::objects::JString<'_>,
) -> jni::sys::jboolean {
    let Ok(data_dir) = env.get_string(&data_dir) else {
        return jni::sys::JNI_FALSE;
    };
    let data_dir = String::from(data_dir);
    if let DbHealOutcome::Deferred(reason) = heal_db_before_openlist_spawn(Path::new(&data_dir)) {
        log::warn!("[db_guard] Android 挂载数据库暂不可启动: {reason}");
        return jni::sys::JNI_FALSE;
    }
    jni::sys::JNI_TRUE
}
