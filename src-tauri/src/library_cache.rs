//! Offline copies are addressed only by content-version keys, never by client file paths.
use crate::{fast_transfer, get_or_init_media_gateway, AppState};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tauri::State;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const PREFIX: &str = "/.pure-offline/";

fn key(path: &str, size: u64, modified: &str) -> Result<String, String> {
    let ext = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if !path.starts_with('/')
        || path.starts_with(PREFIX)
        || ext.is_empty()
        || ext.len() > 10
        || !ext.bytes().all(|c| c.is_ascii_alphanumeric())
        || path.split(['/', '\\']).any(|p| p == ".." || p == ".")
    {
        return Err("文件路径无效".into());
    }
    let digest = Sha256::digest(format!("{path}\0{size}\0{modified}"));
    Ok(format!("{PREFIX}{digest:x}.{ext}"))
}

pub fn resolve(root: &Path, path: &str) -> Option<PathBuf> {
    let file = path.strip_prefix(PREFIX)?;
    let (digest, ext) = file.split_once('.')?;
    if digest.len() != 64
        || !digest.bytes().all(|c| c.is_ascii_hexdigit())
        || ext.is_empty()
        || ext.len() > 10
        || !ext.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(root.join("library_offline").join(file))
}

struct Pending(PathBuf);
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tauri::command]
pub async fn library_copy(
    state: State<'_, AppState>,
    path: String,
    size: u64,
    modified: String,
    action: String,
) -> Result<Option<String>, String> {
    crate::paths::require_regular_network("library offline")?;
    let root = state.manager.lock().await.paths.data_dir.clone();
    let id = key(&path, size, &modified)?;
    let file = resolve(&root, &id).ok_or("无效的离线文件")?;
    let present = tokio::fs::metadata(&file)
        .await
        .ok()
        .is_some_and(|m| m.is_file() && m.len() > 0 && (size == 0 || m.len() == size));
    match action.as_str() {
        "status" => return Ok(present.then_some(id)),
        "remove" => {
            if present {
                tokio::fs::remove_file(file)
                    .await
                    .map_err(|_| "请先关闭正在使用的文件")?;
            }
            return Ok(None);
        }
        "save" if present => return Ok(Some(id)),
        "save" => (),
        _ => return Err("无效的离线操作".into()),
    }
    let url = get_or_init_media_gateway(&state)
        .await?
        .build_file_stream_url(&path);
    let mut res = fast_transfer::pooled_local_loopback_client()?
        .get(url)
        .header("Accept-Encoding", "identity")
        .send()
        .await
        .map_err(|_| "无法连接文件")?;
    if res.status() != reqwest::StatusCode::OK {
        return Err("当前文件无法下载".into());
    }
    let expected = if size > 0 {
        size
    } else {
        res.content_length().ok_or("无法确认文件大小")?
    };
    let msg = "离线保存失败，请检查可用空间";
    tokio::fs::create_dir_all(root.join("library_offline"))
        .await
        .map_err(|_| msg)?;
    let pending = Pending(file.with_extension(format!("{:016x}.tmp", rand::random::<u64>())));
    let mut out = tokio::fs::File::create_new(&pending.0)
        .await
        .map_err(|_| msg)?;
    let mut count = 0;
    while let Some(bytes) = res.chunk().await.map_err(|_| "传输中断")? {
        count += bytes.len() as u64;
        if count > expected {
            return Err("文件大小已变化，请刷新后重试".into());
        }
        out.write_all(&bytes).await.map_err(|_| msg)?;
    }
    if count == 0 || count != expected {
        return Err("文件不完整".into());
    }
    out.sync_all().await.map_err(|_| msg)?;
    drop(out);
    tokio::fs::rename(&pending.0, file).await.map_err(|_| msg)?;
    Ok(Some(id))
}

fn range(header: Option<&str>, size: u64) -> Option<(u64, u64)> {
    let last = size.checked_sub(1)?;
    let Some(header) = header else {
        return Some((0, last));
    };
    let (a, b) = header.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if a.is_empty() {
        (size.saturating_sub(b.parse().ok()?), last)
    } else {
        (
            a.parse().ok()?,
            if b.is_empty() {
                last
            } else {
                last.min(b.parse().ok()?)
            },
        )
    };
    (start <= end).then_some((start, end))
}

pub async fn serve(
    root: &Path,
    path: &str,
    stream: &mut TcpStream,
    head: bool,
    header: Option<&str>,
    mime: &str,
) -> Result<(), ()> {
    let file = resolve(root, path).ok_or(())?;
    let Ok(mut input) = tokio::fs::File::open(file).await else {
        return stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            .await
            .map_err(|_| ());
    };
    let size = input.metadata().await.map_err(|_| ())?.len();
    let Some((start, end)) = range(header, size) else {
        return stream.write_all(format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.map_err(|_| ());
    };
    let status = if header.is_some() {
        format!("206 Partial Content\r\nContent-Range: bytes {start}-{end}/{size}")
    } else {
        "200 OK".into()
    };
    let len = end - start + 1;
    let headers = format!("HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Length,Content-Range,Accept-Ranges\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n");
    stream.write_all(headers.as_bytes()).await.map_err(|_| ())?;
    if !head {
        input
            .seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|_| ())?;
        let sent = tokio::io::copy(&mut input.take(len), stream)
            .await
            .map_err(|_| ())?;
        if sent != len {
            return Err(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_keys_and_seek_ranges_are_bounded() {
        let root = Path::new("fixture");
        let id = key("/cloud/demo.mp4", 100, "v1").unwrap();
        assert_ne!(id, key("/cloud/demo.mp4", 100, "v2").unwrap());
        assert!(resolve(root, &id)
            .unwrap()
            .starts_with(root.join("library_offline")));
        assert!(resolve(root, &format!("{id}/../../other")).is_none());
        assert!(key("/cloud/../secret", 1, "").is_err());
        assert_eq!(range(Some("bytes=-12"), 100), Some((88, 99)));
        assert_eq!(range(Some("bytes=7-"), 100), Some((7, 99)));
        assert_eq!(range(Some("bytes=100-"), 100), None);
        assert_eq!(range(Some("bytes=20-10"), 100), None);
        assert_eq!(range(Some("bytes=0-0"), 100), Some((0, 0)));
    }
}

// A reading copy is always written under app data, never to the supplied source path.
#[tauri::command]
pub async fn save_subtitle_notes(
    state: State<'_, AppState>,
    window: tauri::WebviewWindow,
    path: String,
    text: String,
) -> Result<(), String> {
    if window.label() != "main" || path.len() > 4096 || text.len() > 16 * 1024 * 1024 {
        return Err("批注副本过大或来源无效".into());
    }
    let root = state.manager.lock().await.paths.data_dir.join("批注");
    let name = note_name(&path)?;
    static WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = WRITE.lock().await;
    let err = "无法保存到本机批注目录，请检查可用空间";
    tokio::fs::create_dir_all(&root).await.map_err(|_| err)?;
    let temp = root.join(format!("{name}.tmp"));
    tokio::fs::write(&temp, text).await.map_err(|_| err)?;
    tokio::fs::rename(temp, root.join(name))
        .await
        .map_err(|_| err.to_owned())
}

fn note_name(path: &str) -> Result<String, String> {
    let id = key(path, 0, "")?;
    let base = path.rsplit('/').next().unwrap_or_default();
    if !matches!(
        base.rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "srt" | "vtt"
    ) {
        return Err("请选择字幕".into());
    }
    let title: String = base
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
        .take(40)
        .collect();
    Ok(format!(
        "{}-{}.txt",
        title,
        &id[PREFIX.len()..PREFIX.len() + 20]
    ))
}

#[cfg(test)]
mod subtitle_tests {
    use super::*;
    #[test]
    fn test_pc_bug_024_isolated_notes() {
        let name = note_name("/quark/a.vtt").unwrap();
        assert_ne!(name, note_name("/local/a.vtt").unwrap());
        assert!(name.ends_with(".txt"));
        assert_eq!(Path::new(&name).components().count(), 1);
        assert!(note_name("/../a.vtt").is_err());
    }
}
