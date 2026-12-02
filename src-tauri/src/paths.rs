use std::path::PathBuf;

/// 跨平台便携路径管理器
/// Windows 严格锁定在 `F:\Pure series\PureCloud\Release\data`（或便携版同级 `data` 目录），绝不触碰 `C:\Users\...\AppData`
/// Android 锁定在应用私有目录 `filesDir/openlist`
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub temp_dir: PathBuf,
    pub webview_dir: PathBuf,
    pub config_file: PathBuf,
    pub bridge_config_file: PathBuf,
    pub video_cookies_file: PathBuf,
    pub release_dir: PathBuf,
}

impl AppPaths {
    /// Windows 启动早期解析（在 `tauri::Builder` 初始化前调用，用于重定向 WebView2 缓存目录）
    pub fn resolve_early() -> Self {
        let (release_dir, data_dir, temp_dir) = Self::detect_base_dirs();
        let bin_dir = data_dir.join("bin");
        let webview_dir = data_dir.join("webview2");
        let config_file = data_dir.join("cloudglass_config.json");
        let bridge_config_file = data_dir.join("companion_bridge.json");
        let video_cookies_file = data_dir.join("video_cookies.txt");

        #[cfg(not(target_os = "android"))]
        {
            let _ = std::fs::create_dir_all(&data_dir);
            let _ = std::fs::create_dir_all(&bin_dir);
            let _ = std::fs::create_dir_all(&temp_dir);
        }
        #[cfg(windows)]
        {
            let _ = std::fs::create_dir_all(&webview_dir);
        }

        Self {
            data_dir,
            bin_dir,
            temp_dir,
            webview_dir,
            config_file,
            bridge_config_file,
            video_cookies_file,
            release_dir,
        }
    }

    /// Android 运行时可通过 Tauri `app_local_data_dir` (对应 `filesDir`) 修正为 `filesDir/openlist`
    #[allow(unused_variables)]
    pub fn with_android_app_dir(app_data_dir: Option<PathBuf>) -> Self {
        #[cfg(target_os = "android")]
        if let Some(base) = app_data_dir {
            let data_dir = base.join("openlist");
            let bin_dir = data_dir.join("bin");
            let temp_dir = data_dir.join("temp");
            let webview_dir = data_dir.join("webview");
            let config_file = data_dir.join("cloudglass_config.json");
            let bridge_config_file = data_dir.join("companion_bridge.json");
            let video_cookies_file = data_dir.join("video_cookies.txt");
            let _ = std::fs::create_dir_all(&data_dir);
            let _ = std::fs::create_dir_all(&bin_dir);
            let _ = std::fs::create_dir_all(&temp_dir);
            return Self {
                release_dir: base,
                data_dir,
                bin_dir,
                temp_dir,
                webview_dir,
                config_file,
                bridge_config_file,
                video_cookies_file,
            };
        }

        Self::resolve_early()
    }

    fn detect_base_dirs() -> (PathBuf, PathBuf, PathBuf) {
        #[cfg(windows)]
        {
            // 1. 优先检查工作区规范路径 F:\Pure series\PureCloud：
            //    - 持久数据位于 F:\Pure series\PureCloud\Release\data
            //    - OpenList 临时目录及 Rust 流式缓冲文件严格固定在 F:\Pure series\PureCloud\data\temp（零 C 盘污染）
            let workspace_root = PathBuf::from(r"F:\Pure series\PureCloud");
            let canonical_workspace_release = workspace_root.join("Release");
            if canonical_workspace_release.exists() || workspace_root.exists() {
                let data = canonical_workspace_release.join("data");
                let temp = workspace_root.join("data").join("temp");
                return (canonical_workspace_release, data, temp);
            }

            // 2. 若拷贝到其他便携目录运行（含 Release\versions\vX.Y.Z 子目录），优先向上查找包含 openlist.exe 或 data 的目录，严禁回退 AppData / C 盘
            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(exe_dir) = exe_path.parent() {
                    let mut cur = Some(exe_dir);
                    for _ in 0..4 {
                        if let Some(dir) = cur {
                            if dir.join("openlist.exe").is_file() {
                                let release = dir.to_path_buf();
                                let data = release.join("data");
                                let temp = data.join("temp");
                                return (release, data, temp);
                            }
                            cur = dir.parent();
                        } else {
                            break;
                        }
                    }
                    let release = exe_dir.to_path_buf();
                    let data = release.join("data");
                    let temp = data.join("temp");
                    return (release, data, temp);
                }
            }

            let fallback = PathBuf::from(r".\Release");
            let data = fallback.join("data");
            let temp = data.join("temp");
            (fallback, data, temp)
        }

        #[cfg(not(windows))]
        {
            let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let data = base.join("openlist");
            let temp = data.join("temp");
            (base, data, temp)
        }
    }

    /// 在 Windows 启动 WebView2 之前注入环境变量，确保浏览器缓存与进程临时文件 100% 落入受控目录（零 C 盘污染）
    pub fn apply_portable_webview_env(&self) {
        #[cfg(windows)]
        {
            std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &self.webview_dir);
            std::env::set_var("TEMP", &self.temp_dir);
            std::env::set_var("TMP", &self.temp_dir);
        }
    }

    /// 查找内嵌/伴随的 OpenList 可执行内核
    pub fn find_openlist_binary(&self) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            let mut candidates: Vec<PathBuf> = Vec::new();

            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(exe_dir) = exe_path.parent() {
                    candidates.push(exe_dir.join("openlist.exe"));
                    candidates.push(exe_dir.join("binaries").join("openlist.exe"));
                }
            }

            candidates.push(self.release_dir.join("openlist.exe"));
            candidates.push(PathBuf::from(r"F:\Pure series\PureCloud\Release\openlist.exe"));
            candidates.push(PathBuf::from(r"F:\Pure series\PureCloud\src-tauri\binaries\openlist.exe"));

            candidates.into_iter().find(|p| p.is_file())
        }

        #[cfg(target_os = "android")]
        {
            // 1. 优先读取 Kotlin MainActivity / OpenListForegroundService 记录的 nativeLibraryDir/libopenlist.so 路径
            let hint_file = self.data_dir.join("native_bin_path.txt");
            if let Ok(raw) = std::fs::read_to_string(&hint_file) {
                let p = PathBuf::from(raw.trim());
                if p.is_file() {
                    return Some(p);
                }
            }

            // 2. 通过 /proc/self/maps 自动解析当前进程加载的 libcloudglass_lib.so 所在的 arm64 原生库目录
            if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
                for line in maps.lines() {
                    if line.contains("libcloudglass_lib.so") {
                        if let Some(slash_idx) = line.find('/') {
                            let so_path = PathBuf::from(line[slash_idx..].trim());
                            if let Some(native_dir) = so_path.parent() {
                                let candidate = native_dir.join("libopenlist.so");
                                if candidate.is_file() {
                                    return Some(candidate);
                                }
                            }
                        }
                    }
                }
            }

            let candidates = [
                self.data_dir.parent().map(|p| p.join("libopenlist.so")),
                Some(self.data_dir.join("libopenlist.so")),
            ];
            candidates.into_iter().flatten().find(|p| p.is_file())
        }

        #[cfg(all(not(windows), not(target_os = "android")))]
        {
            None
        }
    }

    /// 内嵌用户态 Tailscale (tsnet) 持久化节点密钥与状态目录（100% 零 AppData 污染）
    pub fn tsnet_state_dir(&self) -> PathBuf {
        self.data_dir.join("tsnet_state")
    }

    /// 查找内嵌的用户态 Tailscale 隧道引擎（Android: `nativeLibraryDir/libtsbridge.so`）
    pub fn find_tsbridge_binary(&self) -> Option<PathBuf> {
        #[cfg(target_os = "android")]
        {
            let hint_file = self.data_dir.join("native_tsbridge_path.txt");
            if let Ok(raw) = std::fs::read_to_string(&hint_file) {
                let p = PathBuf::from(raw.trim());
                if p.is_file() {
                    return Some(p);
                }
            }

            if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
                for line in maps.lines() {
                    if line.contains("libcloudglass_lib.so") {
                        if let Some(slash_idx) = line.find('/') {
                            let so_path = PathBuf::from(line[slash_idx..].trim());
                            if let Some(native_dir) = so_path.parent() {
                                let candidate = native_dir.join("libtsbridge.so");
                                if candidate.is_file() {
                                    return Some(candidate);
                                }
                            }
                        }
                    }
                }
            }

            if let Some(openlist_bin) = self.find_openlist_binary() {
                if let Some(parent) = openlist_bin.parent() {
                    let candidate = parent.join("libtsbridge.so");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            None
        }

        #[cfg(windows)]
        {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(exe_dir) = exe_path.parent() {
                    candidates.push(exe_dir.join("tsbridge.exe"));
                }
            }
            candidates.push(self.release_dir.join("tsbridge.exe"));
            candidates.push(self.bin_dir.join("tsbridge.exe"));
            candidates.into_iter().find(|p| p.is_file())
        }

        #[cfg(all(not(windows), not(target_os = "android")))]
        {
            None
        }
    }

    /// 校验当前配置路径是否严格遵守“零 AppData 写入”红线
    pub fn is_zero_appdata_compliant(&self) -> bool {
        let check = |p: &PathBuf| {
            let lower = p.to_string_lossy().to_lowercase();
            !lower.contains("\\appdata\\") && !lower.contains("/appdata/")
        };
        check(&self.data_dir) && check(&self.bin_dir) && check(&self.temp_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_zero_appdata_and_subdirs() {
        let p = AppPaths::resolve_early();
        assert!(p.is_zero_appdata_compliant());
        assert!(p.bin_dir.starts_with(&p.data_dir));
        let temp_lower = p.temp_dir.to_string_lossy().to_lowercase();
        assert!(!temp_lower.starts_with("c:\\users\\"));
        assert!(
            p.temp_dir.starts_with(&p.data_dir)
                || p.temp_dir == PathBuf::from(r"F:\Pure series\PureCloud\data\temp")
        );
        assert!(p.bridge_config_file.starts_with(&p.data_dir));
    }
}
