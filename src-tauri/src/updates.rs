//! Optional GitHub release notification. The client never installs executables.
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Update {
    Unconfigured,
    Current,
    Available {
        version: String,
        url: String,
        release_url: String,
        notes: Vec<String>,
    },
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

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']').map(|p| i + 1 + p) {
                if close_bracket + 1 < chars.len() && chars[close_bracket + 1] == '(' {
                    if let Some(close_paren) = chars[close_bracket + 2..].iter().position(|&c| c == ')').map(|p| close_bracket + 2 + p) {
                        for &c in &chars[i + 1..close_bracket] {
                            out.push(c);
                        }
                        i = close_paren + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn sanitize_note_line(raw: &str) -> Option<String> {
    let stripped = strip_html_tags(&strip_markdown_links(raw));
    let mut tokens = Vec::new();
    for word in stripped.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            continue;
        }
        let cleaned: String = word
            .chars()
            .filter(|&c| !c.is_control() && c != '*' && c != '`')
            .collect();
        if !cleaned.is_empty() {
            tokens.push(cleaned);
        }
    }
    let joined = tokens.join(" ");
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut clipped: String = trimmed.chars().take(140).collect();
    if trimmed.chars().count() > 140 {
        clipped.push('…');
    }
    Some(clipped)
}

/// 从 GitHub Release `body` 安全提取纯文本改动要点（剥离外链与 HTML，仅做展示，不执行任何链接）。
pub(crate) fn extract_release_notes(body: Option<&str>) -> Vec<String> {
    let Some(raw_body) = body else {
        return Vec::new();
    };
    let mut section_bullets = Vec::new();
    let mut fallback_bullets = Vec::new();
    let mut in_changes_section = false;
    let mut saw_changes_heading = false;

    for raw_line in raw_body.lines() {
        let line = raw_line.trim();
        if line.starts_with('#') {
            let heading = line.trim_start_matches('#').trim();
            let lower = heading.to_ascii_lowercase();
            in_changes_section = heading.contains("更新")
                || heading.contains("改动")
                || heading.contains("变更")
                || heading.contains("新增")
                || heading.contains("修复")
                || lower.contains("change")
                || lower.contains("what's new")
                || lower.contains("release notes");
            if in_changes_section {
                saw_changes_heading = true;
            }
            continue;
        }
        let bullet = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("• "));
        if let Some(content) = bullet {
            if let Some(clean) = sanitize_note_line(content) {
                if in_changes_section && section_bullets.len() < 6 {
                    section_bullets.push(clean);
                } else if fallback_bullets.len() < 6 {
                    fallback_bullets.push(clean);
                }
            }
        }
    }

    if saw_changes_heading && !section_bullets.is_empty() {
        section_bullets
    } else {
        fallback_bullets
    }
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
    // Only open independently constructed GitHub URLs. Release body is rendered as plain text only.
    Ok(Update::Available {
        version: raw.to_string(),
        url: format!("https://github.com/{repo}/releases/download/{tag}/{name}"),
        release_url: format!("https://github.com/{repo}/releases/tag/{tag}"),
        notes: extract_release_notes(release["body"].as_str()),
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
        let mut r = json!({
            "draft": false,
            "prerelease": false,
            "tag_name": "v1.10.0",
            "body": "## 本次更新\n- 支持抖音**多模态**图文与视频混合解析并自由勾选\n- 修复保存路径记忆 [详情](https://evil.example/x) <script>alert(1)</script>\n## 下载\n- 不应混入下载段",
            "assets": [{
                "name": "PureCloud-1.10.0-arm64.apk",
                "state": "uploaded",
                "size": 9,
                "browser_download_url": "https://example.invalid/untrusted"
            }]
        });
        match select("Demo/PureCloud", &r, "1.9.9", "arm64.apk").unwrap() {
            Update::Available {
                version: ver,
                url,
                release_url,
                notes,
            } => {
                assert_eq!(ver, "1.10.0");
                assert_eq!(
                    url,
                    "https://github.com/Demo/PureCloud/releases/download/v1.10.0/PureCloud-1.10.0-arm64.apk"
                );
                assert_eq!(
                    release_url,
                    "https://github.com/Demo/PureCloud/releases/tag/v1.10.0"
                );
                assert_eq!(notes.len(), 2);
                assert_eq!(notes[0], "支持抖音多模态图文与视频混合解析并自由勾选");
                assert!(!notes[1].contains("https://"));
                assert!(!notes[1].contains("<script>"));
                assert!(notes[1].contains("修复保存路径记忆"));
            }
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
