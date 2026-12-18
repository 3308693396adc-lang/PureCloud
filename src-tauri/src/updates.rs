//! Optional GitHub release notification. The client never installs executables.
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Update {
    Unconfigured,
    Current,
    Available { version: String, url: String },
}

fn valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    [owner, name].iter().all(|v| {
        !v.is_empty()
            && v.len() <= 100
            && !v.starts_with('.')
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
    })
}

fn version(raw: &str) -> Option<[u64; 3]> {
    let mut parts = raw.split('.');
    let mut out = [0; 3];
    for part in &mut out {
        let v = parts.next()?;
        if !v.bytes().all(|b| b.is_ascii_digit()) || (v.len() > 1 && v.starts_with('0')) {
            return None;
        }
        *part = v.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn select(repo: &str, release: &Value, current: &str, platform: &str) -> Result<Update, String> {
    if release["draft"] != false || release["prerelease"] != false {
        return Err("未找到正式版".into());
    }
    let tag = release["tag_name"].as_str().ok_or("版本信息不完整")?;
    let raw = tag.strip_prefix('v').unwrap_or(tag);
    if version(raw).ok_or("版本号不符合规范")? <= version(current).ok_or("本机版本号无效")?
    {
        return Ok(Update::Current);
    }
    let name = format!("PureCloud-{raw}-{platform}");
    let assets = release["assets"].as_array().ok_or("未找到下载文件")?;
    if !assets.iter().any(|a| {
        a["name"] == name && a["state"] == "uploaded" && a["size"].as_u64().unwrap_or(0) > 0
    }) {
        return Err("新版本尚未提供适用于此设备的安装包".into());
    }
    // Only open an independently constructed GitHub URL. Ignore release body and external links.
    Ok(Update::Available {
        version: raw.to_string(),
        url: format!("https://github.com/{repo}/releases/download/{tag}/{name}"),
    })
}

fn release_page(repo: &str, current: &str) -> Option<String> {
    if !valid_repo(repo) || version(current).is_none() {
        return None;
    }
    Some(format!("https://github.com/{repo}/releases/tag/v{current}"))
}

/// Source archives live with the installed release, even when a newer version exists.
#[tauri::command]
pub fn public_release_page() -> Option<String> {
    release_page(
        option_env!("PURECLOUD_PUBLIC_REPO").unwrap_or("").trim(),
        env!("CARGO_PKG_VERSION"),
    )
}

#[tauri::command]
pub async fn check_public_update() -> Result<Update, String> {
    let repo = option_env!("PURECLOUD_PUBLIC_REPO").unwrap_or("").trim();
    if repo.is_empty() {
        return Ok(Update::Unconfigured);
    }
    if !valid_repo(repo) {
        return Err("更新仓库地址无效".into());
    }
    let platform = if cfg!(all(target_os = "android", target_arch = "aarch64")) {
        "arm64.apk"
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        "win64.zip"
    } else {
        return Ok(Update::Unconfigured);
    };
    crate::paths::require_regular_network("public update")?;
    let error = |_| "无法连接 GitHub，请稍后重试".to_string();
    let mut response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .user_agent("PureCloud-Release-Check")
        .build()
        .map_err(error)?
        .get(format!(
            "https://api.github.com/repos/{repo}/releases/latest"
        ))
        .send()
        .await
        .map_err(error)?;
    if !response.status().is_success() {
        return Err("暂时无法获取正式版信息".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(error)? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err("版本信息过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let release = serde_json::from_slice(&bytes).map_err(|_| "版本信息无法解析")?;
    select(repo, &release, env!("CARGO_PKG_VERSION"), platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn source_page_is_version_specific() {
        assert_eq!(
            release_page("Demo/PureCloud", "1.0.0").as_deref(),
            Some("https://github.com/Demo/PureCloud/releases/tag/v1.0.0")
        );
        assert_eq!(release_page("", "1.0.0"), None);
        assert_eq!(release_page("Demo/../other", "1.0.0"), None);
        assert_eq!(release_page("Demo/PureCloud", "latest"), None);
    }

    #[test]
    fn release_checks() {
        assert!(valid_repo("Demo/PureCloud"));
        for bad in [
            "",
            "Demo",
            "https://host/repo",
            "demo/..",
            "org/name?x",
            "org/repo/other",
        ] {
            assert!(!valid_repo(bad));
        }
        let mut r = json!({"draft":false,"prerelease":false,"tag_name":"v1.10.0",
            "assets":[{"name":"PureCloud-1.10.0-arm64.apk","state":"uploaded","size":9,
            "browser_download_url":"https://example.invalid/untrusted"}]});
        match select("Demo/PureCloud", &r, "1.9.9", "arm64.apk").unwrap() {
            Update::Available {url, ..} => assert_eq!(url,
                "https://github.com/Demo/PureCloud/releases/download/v1.10.0/PureCloud-1.10.0-arm64.apk"),
            _ => panic!("update missing"),
        }
        assert!(select("Demo/PureCloud", &r, "1.0.0", "win64.zip").is_err());
        assert!(matches!(
            select("Demo/PureCloud", &r, "1.10.0", "arm64.apk"),
            Ok(Update::Current)
        ));
        assert!(matches!(
            select("Demo/PureCloud", &r, "2.0.0", "arm64.apk"),
            Ok(Update::Current)
        ));
        r["prerelease"] = json!(true);
        assert!(select("Demo/PureCloud", &r, "1.0.0", "arm64.apk").is_err());
        for tag in ["1.0.1-beta", "1.2", "v01.2.3", "1.2.3/other", "1.2.3.4"] {
            assert!(version(tag).is_none());
        }
    }

    #[tokio::test]
    async fn no_repository_means_no_request() {
        if option_env!("PURECLOUD_PUBLIC_REPO")
            .unwrap_or("")
            .is_empty()
        {
            assert!(matches!(
                check_public_update().await,
                Ok(Update::Unconfigured)
            ));
        }
    }
}
