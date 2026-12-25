use rand::Rng;
use std::ffi::OsString;
use std::fs::{self, File};
use std::net::TcpListener;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// 工作区 PureCloud 工程根候选（正式目录红线集合，沙盒模式下严禁等于、包含或隶属于其中任一路径）
pub const WORKSPACE_PURECLOUD_ROOTS: [&str; 2] = [
    r"F:\AI_Workspace\Projects\Pure series\PureCloud",
    r"F:\Pure series\PureCloud",
];

/// 沙盒隔离端口下界（所有沙盒监听端口必须 `>= 15000` 且避开生产保留端口）
pub const SANDBOX_MIN_PORT: u16 = 15000;

/// 明确禁止在沙盒模式中使用的生产保留端口清单
pub const FORBIDDEN_PRODUCTION_PORTS: &[u16] = &[5244, 5245, 5246, 5247, 5289, 45244, 52499];

static PROCESS_SANDBOX_POLICY: OnceLock<Result<SandboxPolicy, String>> = OnceLock::new();

pub const SANDBOX_LAUNCH_FLAG: &str = "--wp00a-sandbox";
const NORMAL_LAUNCH_FLAG: &str = "--wp00a-normal";
// This value is fixed when the executable is built. Removing runtime inputs
// from an experimental artifact cannot turn it into the ordinary entry point.
const EXPERIMENT_ARTIFACT: bool = option_env!("WP00A_EXPERIMENT_ENTRY").is_some();
const NO_TRUSTED_ADMISSION: &str =
    "SANDBOX_ADMISSION_UNAVAILABLE: no independent OS-A authority is provisioned";
const SANDBOX_SETTINGS: &[&str] = &[
    "PURECLOUD_SANDBOX_DIR",
    "PURECLOUD_SANDBOX_BIN_DIR",
    "PURECLOUD_SINGLE_INSTANCE_PORT",
    "PURECLOUD_SANDBOX_OPENLIST_PORT",
    "PURECLOUD_SANDBOX_BRIDGE_PORT",
    "PURECLOUD_SANDBOX_TS_CONTROL_PORT",
    "PURECLOUD_SANDBOX_TS_PROXY_PORT",
    "PURECLOUD_SANDBOX_SYNC_VAULT_PORT",
    "PURECLOUD_SANDBOX_FORMAL_PROFILE",
    "CURRENT_WINDOWS_PROFILE",
    "WP00A_ADMISSION_SHA256",
    "WP00A_EXPERIMENT_ENTRY",
];

/// 统一、不可变、可测试的沙盒运行配置（由 [`SandboxPolicy`] 校验通过后生成，供各子系统消费）
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub root_dir: PathBuf,
    pub bin_dir_override: Option<PathBuf>,
    /// 单实例锁端口：`0` 表示在沙盒中显式禁用单实例锁；否则必须 `>= 15000` 且避开生产保留端口
    pub single_instance_port: u16,
    /// OpenList 监听端口：`0` 表示在 `127.0.0.1:0` 动态分配非保留高位端口；否则固定绑定该端口且禁止回退
    pub openlist_port: u16,
    /// CompanionBridge / SyncHub 监听端口：`0` 表示动态分配；否则固定绑定且禁止 `5245..=5289` 回退
    pub bridge_port: u16,
    /// 内置 Tailscale (tsbridge) 控制端口（沙盒中拉起 tsbridge 前必须成对显式提供 `>= 15000`）
    pub ts_control_port: Option<u16>,
    /// 内置 Tailscale (tsbridge) 代理端口（沙盒中拉起 tsbridge 前必须成对显式提供 `>= 15000` 且不等于控制端口）
    pub ts_proxy_port: Option<u16>,
    /// SyncVault 局域网配对监听端口：`0` 表示在 `127.0.0.1:0` 动态分配非保留高位端口
    pub sync_vault_port: u16,
    _directories: Arc<Vec<File>>,
    #[cfg(windows)]
    directory_ids: Arc<Vec<(PathBuf, local_files::Identity)>>,
    protected_names: Arc<Vec<PathBuf>>,
}

/// 进程级沙盒策略：非沙盒模式下保持 100% 正式行为不变；沙盒模式下严格 Fail-Closed。
#[derive(Debug, Clone)]
pub enum SandboxPolicy {
    Disabled,
    Enabled(SandboxConfig),
}

/// 判断端口是否命中生产保留端口段（OpenList `5244`、回退段 `5245..=5299`、SyncVault `45244`、单实例锁 `52499`）
pub fn is_forbidden_production_port(port: u16) -> bool {
    (5244..=5299).contains(&port) || FORBIDDEN_PRODUCTION_PORTS.contains(&port)
}

/// 校验单个沙盒端口配置；违反立即返回 `SANDBOX_VIOLATION`
pub fn validate_sandbox_port(var_name: &str, port: u16, allow_zero: bool) -> Result<u16, String> {
    if port == 0 {
        if allow_zero {
            return Ok(0);
        }
        return Err(format!(
            "SANDBOX_VIOLATION: {var_name} cannot be 0 in sandbox mode (must be >= {SANDBOX_MIN_PORT})"
        ));
    }
    if is_forbidden_production_port(port) {
        return Err(format!(
            "SANDBOX_VIOLATION: {var_name}={port} collides with a reserved production port"
        ));
    }
    if port < SANDBOX_MIN_PORT {
        return Err(format!(
            "SANDBOX_VIOLATION: {var_name}={port} is below minimum sandbox port {SANDBOX_MIN_PORT}"
        ));
    }
    Ok(port)
}

/// Bind an approved address. Explicit candidates avoid using a reserved port
/// even briefly on systems with a custom dynamic port range.
fn bind_sandbox_loopback_listener(
    name: &str,
    configured_port: u16,
) -> Result<(TcpListener, u16), String> {
    validate_sandbox_port(name, configured_port, true)?;
    if configured_port != 0 {
        return bind_exclusive_loopback(configured_port)
            .map(|listener| (listener, configured_port))
            .map_err(|error| {
                format!("SANDBOX_PORT_UNAVAILABLE: {name} 127.0.0.1:{configured_port}: {error}")
            });
    }
    let mut random = rand::thread_rng();
    for _ in 0..64 {
        let port = random.gen_range(SANDBOX_MIN_PORT..=u16::MAX);
        if is_forbidden_production_port(port) {
            continue;
        }
        if let Ok(listener) = bind_exclusive_loopback(port) {
            return Ok((listener, port));
        }
    }
    Err(format!(
        "SANDBOX_PORT_UNAVAILABLE: no approved loopback port for {name}"
    ))
}

#[cfg(not(windows))]
fn bind_exclusive_loopback(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
}

#[cfg(windows)]
fn bind_exclusive_loopback(port: u16) -> std::io::Result<TcpListener> {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket, RawSocket};

    #[repr(C)]
    struct SockaddrIn {
        family: u16,
        port: u16,
        address: [u8; 4],
        zero: [u8; 8],
    }

    #[repr(C, align(8))]
    struct StartupBuffer([u8; 512]);

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAStartup(version: u16, data: *mut StartupBuffer) -> i32;
        fn WSAGetLastError() -> i32;
        fn WSASocketW(
            family: i32,
            kind: i32,
            protocol: i32,
            info: *const c_void,
            group: u32,
            flags: u32,
        ) -> usize;
        fn setsockopt(
            socket: usize,
            level: i32,
            option: i32,
            value: *const i32,
            length: i32,
        ) -> i32;
        #[link_name = "bind"]
        fn socket_bind(socket: usize, address: *const SockaddrIn, length: i32) -> i32;
        #[link_name = "listen"]
        fn socket_listen(socket: usize, backlog: i32) -> i32;
    }

    static WSA: OnceLock<i32> = OnceLock::new();
    let status = *WSA.get_or_init(|| {
        let mut buffer = StartupBuffer([0; 512]);
        // SAFETY: this buffer is aligned and larger than WSADATA on both Windows ABIs.
        unsafe { WSAStartup(0x0202, &mut buffer) }
    });
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }

    // SAFETY: WSASocketW is initialized above. The returned socket is immediately owned.
    unsafe {
        let socket = WSASocketW(2, 1, 6, std::ptr::null(), 0, 0x80);
        if socket == usize::MAX {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        let owned = OwnedSocket::from_raw_socket(socket as RawSocket);
        let socket = owned.as_raw_socket() as usize;
        let enabled = 1;
        let address = SockaddrIn {
            family: 2,
            port: port.to_be(),
            address: [127, 0, 0, 1],
            zero: [0; 8],
        };
        if setsockopt(socket, 0xffff, -5, &enabled, 4) != 0
            || socket_bind(socket, &address, std::mem::size_of::<SockaddrIn>() as i32) != 0
            || socket_listen(socket, 128) != 0
        {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        Ok(TcpListener::from(owned))
    }
}

fn into_tokio_listener(listener: TcpListener) -> Result<tokio::net::TcpListener, String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    tokio::net::TcpListener::from_std(listener).map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) fn bind_test_loopback_listener(name: &str) -> Result<(tokio::net::TcpListener, u16), String> {
    let (listener, port) = bind_sandbox_loopback_listener(name, 0)?;
    Ok((into_tokio_listener(listener)?, port))
}

pub(crate) fn sandbox_loopback_url(value: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| "SANDBOX_VIOLATION: malformed loopback URL".to_string())?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("SANDBOX_VIOLATION: only numeric IPv4 loopback HTTP is allowed".to_string());
    }
    validate_sandbox_port("loopback destination", url.port().unwrap_or(0), false)?;
    Ok(url)
}

pub(crate) fn require_regular_network(operation: &str) -> Result<(), String> {
    if SandboxPolicy::resolve_current_process()?.is_enabled() {
        return Err(format!(
            "SANDBOX_VIOLATION: {operation} is unavailable in WP-00A"
        ));
    }
    Ok(())
}

fn parse_optional_port<F>(
    lookup: &F,
    var_name: &str,
    default_if_missing: Option<u16>,
    allow_zero: bool,
) -> Result<Option<u16>, String>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(var_name) {
        None => Ok(default_if_missing),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(format!(
                    "SANDBOX_VIOLATION: {var_name} is set but empty in sandbox mode"
                ));
            }
            let parsed = trimmed.parse::<u16>().map_err(|_| {
                format!("SANDBOX_VIOLATION: {var_name}='{trimmed}' is not a valid u16 port")
            })?;
            let validated = validate_sandbox_port(var_name, parsed, allow_zero)?;
            Ok(Some(validated))
        }
    }
}

fn path_parts(path: &Path) -> Vec<String> {
    let path = path.to_string_lossy();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    path.split(['\\', '/'])
        .filter(|part| !part.is_empty() && *part != ".")
        .map(|part| part.to_lowercase())
        .collect()
}

fn overlaps(first: &Path, second: &Path) -> bool {
    let first = path_parts(first);
    let second = path_parts(second);
    first.starts_with(&second) || second.starts_with(&first)
}

#[cfg(windows)]
fn reserved_windows_component(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "AUX" | "NUL" | "CON" | "PRN" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
fn validate_path_syntax(path: &Path) -> Result<(), String> {
    let raw = path
        .as_os_str()
        .to_str()
        .ok_or_else(|| "SANDBOX_VIOLATION: path is not Unicode".to_string())?;
    let local = path.is_absolute();
    #[cfg(windows)]
    let local = local
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))
        );
    if !local
        || raw.split(['\\', '/']).any(|segment| segment == "..")
        || path.components().any(|component| match component {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                #[cfg(windows)]
                if reserved_windows_component(&name) {
                    return true;
                }
                name.ends_with(['.', ' ']) || name.contains([':', '\0'])
            }
            _ => false,
        })
    {
        return Err("SANDBOX_VIOLATION: expected an unambiguous absolute local path".to_string());
    }
    Ok(())
}

fn protected_paths<F: Fn(&str) -> Option<String>>(lookup: &F) -> Vec<PathBuf> {
    let mut protected = WORKSPACE_PURECLOUD_ROOTS
        .iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    protected.extend([
        PathBuf::from(r"F:\Pure series\Release"),
        PathBuf::from(r"F:\AI_Workspace\Projects\Pure series\Release"),
    ]);
    for key in [
        "USERPROFILE",
        "HOME",
        "CURRENT_WINDOWS_PROFILE",
        "PURECLOUD_SANDBOX_FORMAL_PROFILE",
    ] {
        if let Some(profile) = lookup(key).filter(|value| !value.is_empty()) {
            protected.push(PathBuf::from(profile).join(".purecloud-release"));
        }
    }
    for key in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(directory) = lookup(key).filter(|value| !value.is_empty()) {
            protected.push(PathBuf::from(directory));
        }
    }
    protected
}

fn ensure_unprotected(path: &Path, protected: &[PathBuf]) -> Result<(), String> {
    if path_parts(path)
        .iter()
        .any(|part| part == "appdata" || part == ".purecloud-release")
        || protected.iter().any(|protected| overlaps(path, protected))
    {
        return Err(
            "SANDBOX_VIOLATION: path overlaps a protected workspace or profile".to_string(),
        );
    }
    Ok(())
}

#[cfg(windows)]
mod local_files {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    };
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::HANDLE;

    const READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_READ: u32 = 1;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        creation_time: [u32; 2],
        last_access_time: [u32; 2],
        last_write_time: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct Identity {
        pub(super) volume: u64,
        file_id: [u8; 16],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(file: HANDLE, info: *mut FileInformation) -> i32;
        fn GetFileInformationByHandleEx(
            file: HANDLE,
            class: i32,
            info: *mut std::ffi::c_void,
            size: u32,
        ) -> i32;
        fn GetFinalPathNameByHandleW(file: HANDLE, name: *mut u16, length: u32, flags: u32) -> u32;
        fn CompareStringOrdinal(
            first: *const u16,
            first_len: i32,
            second: *const u16,
            second_len: i32,
            ignore_case: i32,
        ) -> i32;
        fn QueryDosDeviceW(device: *const u16, target: *mut u16, size: u32) -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }


    pub(super) fn identity(file: &File) -> io::Result<Identity> {
        let mut identity = std::mem::MaybeUninit::<Identity>::uninit();
        // SAFETY: FileIdInfo writes FILE_ID_INFO to this writable, aligned buffer.
        unsafe {
            if GetFileInformationByHandleEx(
                file.as_raw_handle(),
                18,
                identity.as_mut_ptr().cast(),
                std::mem::size_of::<Identity>() as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(identity.assume_init())
        }
    }

    pub(super) fn opened_name(file: &File) -> io::Result<PathBuf> {
        let mut name = vec![0u16; 32768];
        // SAFETY: the live file handle and writable UTF-16 buffer outlive the call.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                name.as_mut_ptr(),
                name.len() as u32,
                2,
            )
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len as usize >= name.len() {
            return Err(io::Error::other("opened NT path is too long to verify"));
        }
        Ok(PathBuf::from(OsString::from_wide(&name[..len as usize])))
    }

    // Mappings are queried at the drive-letter level. We never open a protected
    // profile, signing directory, or data file to discover its physical path.
    pub(super) fn mapped_name(path: &Path, require_fixed: bool) -> io::Result<Option<PathBuf>> {
        let root = path
            .ancestors()
            .last()
            .ok_or_else(|| io::Error::other("missing drive root"))?;
        let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
        if wide.len() != 3 || wide[1] != b':' as u16 {
            return Err(io::Error::other("expected a local drive path"));
        }
        wide.push(0);
        let letter = [wide[0], wide[1], 0];
        let mut mapping = [0u16; 1024];
        // SAFETY: the drive names are NUL-terminated and mapping is writable.
        let len =
            unsafe { QueryDosDeviceW(letter.as_ptr(), mapping.as_mut_ptr(), mapping.len() as u32) };
        if len == 0 {
            let error = io::Error::last_os_error();
            return if !require_fixed && error.raw_os_error() == Some(2) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let first = mapping.split(|part| *part == 0).next().unwrap_or_default();
        let name = String::from_utf16(first).map_err(io::Error::other)?;
        // SAFETY: wide contains the NUL-terminated root name.
        if !name.starts_with(r"\Device\HarddiskVolume")
            || (require_fixed && unsafe { GetDriveTypeW(wide.as_ptr()) } != 3)
        {
            return Err(io::Error::other("expected a directly mapped local volume"));
        }
        let tail = path.strip_prefix(root).map_err(io::Error::other)?;
        Ok(Some(PathBuf::from(name).join(tail)))
    }

    pub(super) fn names_equal(
        first: &std::ffi::OsStr,
        second: &std::ffi::OsStr,
    ) -> io::Result<bool> {
        let a: Vec<_> = first.encode_wide().collect();
        let b: Vec<_> = second.encode_wide().collect();
        // SAFETY: the vectors remain readable for their exact lengths.
        match unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
        } {
            0 => Err(io::Error::last_os_error()),
            2 => Ok(true),
            _ => Ok(false),
        }
    }

    pub(super) fn covers(ancestor: &Path, child: &Path) -> io::Result<bool> {
        let mut child = child.components();
        for component in ancestor.components() {
            let Some(candidate) = child.next() else {
                return Ok(false);
            };
            if !names_equal(component.as_os_str(), candidate.as_os_str())? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn open(path: &Path, directory: bool, pin: bool) -> io::Result<File> {
        let expected =
            mapped_name(path, true)?.ok_or_else(|| io::Error::other("missing volume mapping"))?;
        let mut options = OpenOptions::new();
        options
            .access_mode(READ_ATTRIBUTES)
            .share_mode(if pin { SHARE_READ } else { 7 })
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT);
        let file = options.open(path)?;
        let mut info = std::mem::MaybeUninit::<FileInformation>::uninit();
        // SAFETY: file owns the live handle and info points to writable FileInformation.
        let info = unsafe {
            if GetFileInformationByHandle(file.as_raw_handle() as HANDLE, info.as_mut_ptr()) == 0 {
                return Err(io::Error::last_os_error());
            }
            info.assume_init()
        };
        if info.attributes & ATTRIBUTE_REPARSE_POINT != 0
            || (info.attributes & ATTRIBUTE_DIRECTORY != 0) != directory
            || (!directory && info.links != 1)
        {
            return Err(io::Error::other(
                "reparse point, unexpected file type, or multiply linked file",
            ));
        }

        let actual = opened_name(&file)?;
        // A differently spelled alias (including a short name) is refused when it
        // does not resolve to the exact expected NT path.
        if !covers(&expected, &actual)? || !covers(&actual, &expected)? {
            return Err(io::Error::other(
                "opened object differs from the verified NT path",
            ));
        }
        Ok(file)
    }
}

#[cfg(windows)]
pub(crate) fn windows_names_equal(
    first: &std::ffi::OsStr,
    second: &std::ffi::OsStr,
) -> std::io::Result<bool> {
    local_files::names_equal(first, second)
}

#[cfg(not(windows))]
mod local_files {
    use std::fs::{self, File};
    use std::io;
    use std::path::Path;
    pub(super) fn open(path: &Path, directory: bool, _pin: bool) -> io::Result<File> {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink()
            || (directory && !meta.is_dir())
            || (!directory && !meta.is_file())
        {
            return Err(io::Error::other("symlink or unexpected file type"));
        }
        File::open(path)
    }
}

fn proof_error(path: &Path, error: std::io::Error) -> String {
    format!(
        "SANDBOX_VIOLATION: cannot verify {}: {error}",
        path.display()
    )
}

fn pin_directory(path: &Path, protected: &[PathBuf], pinned: &mut Vec<File>) -> Result<(), String> {
    validate_path_syntax(path)?;
    ensure_unprotected(path, protected)?;
    #[cfg(windows)]
    {
        let actual = local_files::mapped_name(path, true)
            .map_err(|error| proof_error(path, error))?
            .ok_or("SANDBOX_VIOLATION: missing mapped volume")?;
        for forbidden in protected {
            let Some(name) = local_files::mapped_name(forbidden, false)
                .map_err(|error| proof_error(forbidden, error))?
            else {
                continue;
            };
            if local_files::covers(&name, &actual).map_err(|error| proof_error(path, error))?
                || local_files::covers(&actual, &name).map_err(|error| proof_error(path, error))?
            {
                return Err(
                    "SANDBOX_VIOLATION: path overlaps a protected NT volume path".to_string(),
                );
            }
        }
        ensure_unprotected(&actual, &[])?;
    }
    let ancestors: Vec<_> = path.ancestors().collect();
    for directory in ancestors.into_iter().rev() {
        pinned.push(
            local_files::open(directory, true, true)
                .map_err(|error| proof_error(directory, error))?,
        );
    }
    Ok(())
}

fn check_tree(path: &Path) -> Result<(), String> {
    let _pin = local_files::open(path, true, true).map_err(|error| proof_error(path, error))?;
    let entries = fs::read_dir(path).map_err(|error| proof_error(path, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| proof_error(path, error))?;
        let child = entry.path();
        let kind = entry
            .file_type()
            .map_err(|error| proof_error(&child, error))?;
        if kind.is_dir() {
            check_tree(&child)?;
        } else {
            local_files::open(&child, false, false).map_err(|error| proof_error(&child, error))?;
        }
    }
    Ok(())
}

fn sandbox_directories(root: &Path) -> [PathBuf; 5] {
    let data = root.join("data");
    [
        data.clone(),
        data.join("bin"),
        data.join("temp"),
        data.join("webview2"),
        data.join("tsnet_state"),
    ]
}

fn launch_intent<F: Fn(&str) -> Option<String>>(
    experiment_entry: bool,
    normal_entry: bool,
    lookup: &F,
) -> Result<bool, String> {
    let mode = lookup("PURECLOUD_SANDBOX_MODE");
    let experimental_input =
        mode.is_some() || SANDBOX_SETTINGS.iter().any(|key| lookup(key).is_some());
    if normal_entry && (experiment_entry || experimental_input) {
        return Err("SANDBOX_VIOLATION: normal entry conflicts with WP-00A inputs".to_string());
    }
    if !experiment_entry && !experimental_input {
        return Ok(false);
    }
    if !experiment_entry {
        return Err("SANDBOX_VIOLATION: WP-00A inputs require the experimental entry".to_string());
    }
    if mode.as_deref() != Some("1") {
        return Err(
            "SANDBOX_VIOLATION: experimental entry requires PURECLOUD_SANDBOX_MODE=1".to_string(),
        );
    }
    Ok(true)
}

fn process_launch_policy(
    args: impl IntoIterator<Item = OsString>,
    environment: impl IntoIterator<Item = (OsString, OsString)>,
    experiment_artifact: bool,
) -> Result<SandboxPolicy, String> {
    let mut experiment_flag = false;
    let mut normal_flag = false;
    for arg in args {
        match arg.to_str() {
            Some(SANDBOX_LAUNCH_FLAG) if !experiment_flag => experiment_flag = true,
            Some(NORMAL_LAUNCH_FLAG) if !normal_flag => normal_flag = true,
            _ if arg
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("--wp00a") =>
            {
                return Err("SANDBOX_VIOLATION: invalid or repeated WP-00A entry flag".to_string());
            }
            _ => {}
        }
    }

    let mut inputs = std::collections::HashMap::new();
    for (key, value) in environment {
        let name = key.to_string_lossy().to_ascii_uppercase();
        let known = name == "PURECLOUD_SANDBOX_MODE" || SANDBOX_SETTINGS.contains(&name.as_str());
        if known {
            let value = value
                .into_string()
                .map_err(|_| format!("SANDBOX_VIOLATION: {name} is not valid Unicode"))?;
            if inputs.insert(name, value).is_some() {
                return Err("SANDBOX_VIOLATION: duplicate WP-00A setting".to_string());
            }
        } else if name.starts_with("PURECLOUD_SANDBOX_") || name.starts_with("WP00A_") {
            return Err("SANDBOX_VIOLATION: unknown WP-00A setting".to_string());
        }
    }
    if launch_intent(
        experiment_artifact || experiment_flag,
        normal_flag,
        &|key| inputs.get(key).cloned(),
    )? {
        // Establish authority before opening any candidate directory, receipt, or socket.
        // No trusted host verifier or launch-bound authorization material ships with V1.2.
        return Err(NO_TRUSTED_ADMISSION.to_string());
    }
    Ok(SandboxPolicy::Disabled)
}

impl SandboxPolicy {
    /// 从任意键值查找器构建并检查目录布局 [`SandboxPolicy`]。此接口无法授权实验运行。
    pub fn from_lookup<F>(lookup: F) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        // Explicit fixture/layout inspection cannot grant runtime authorization.
        let inspect_sandbox = lookup("PURECLOUD_SANDBOX_MODE").as_deref() == Some("1");
        Self::from_launch_lookup(inspect_sandbox, lookup)
    }

    pub fn from_launch_lookup<F: Fn(&str) -> Option<String>>(
        required: bool,
        lookup: F,
    ) -> Result<Self, String> {
        if !launch_intent(required, false, &lookup)? {
            return Ok(Self::Disabled);
        }
        if cfg!(target_os = "android") {
            return Err(
                "SANDBOX_VIOLATION: WP-00A experiment is unavailable on Android".to_string(),
            );
        }
        let root_dir = PathBuf::from(
            lookup("PURECLOUD_SANDBOX_DIR")
                .ok_or("SANDBOX_VIOLATION: PURECLOUD_SANDBOX_DIR is required")?,
        );
        let protected = protected_paths(&lookup);
        validate_path_syntax(&root_dir)?;
        ensure_unprotected(&root_dir, &protected)?;
        let bin_dir_override = lookup("PURECLOUD_SANDBOX_BIN_DIR").map(PathBuf::from);
        if let Some(bin) = &bin_dir_override {
            validate_path_syntax(bin)?;
            if bin == &root_dir || !bin.starts_with(&root_dir) {
                return Err(
                    "SANDBOX_VIOLATION: the binary directory must be under the experiment root"
                        .to_string(),
                );
            }
        }

        let single_instance_port = match lookup("PURECLOUD_SINGLE_INSTANCE_PORT") {
            None => {
                return Err(
                    "SANDBOX_VIOLATION: PURECLOUD_SINGLE_INSTANCE_PORT must be explicitly set (0 or >= 15000) when PURECLOUD_SANDBOX_MODE=1"
                        .to_string(),
                );
            }
            Some(raw) => {
                let trimmed = raw.trim();
                let parsed = trimmed.parse::<u16>().map_err(|_| {
                    format!(
                        "SANDBOX_VIOLATION: PURECLOUD_SINGLE_INSTANCE_PORT='{trimmed}' is not a valid u16 port"
                    )
                })?;
                validate_sandbox_port("PURECLOUD_SINGLE_INSTANCE_PORT", parsed, true)?
            }
        };

        let openlist_port =
            parse_optional_port(&lookup, "PURECLOUD_SANDBOX_OPENLIST_PORT", Some(0), true)?
                .unwrap_or(0);
        let bridge_port =
            parse_optional_port(&lookup, "PURECLOUD_SANDBOX_BRIDGE_PORT", Some(0), true)?
                .unwrap_or(0);
        let ts_control_port =
            parse_optional_port(&lookup, "PURECLOUD_SANDBOX_TS_CONTROL_PORT", None, false)?;
        let ts_proxy_port =
            parse_optional_port(&lookup, "PURECLOUD_SANDBOX_TS_PROXY_PORT", None, false)?;

        match (ts_control_port, ts_proxy_port) {
            (None, None) => {}
            (Some(control), Some(proxy)) if control != proxy => {}
            _ => {
                return Err(
                    "SANDBOX_VIOLATION: tsbridge requires two different approved ports".to_string(),
                )
            }
        }
        let sync_vault_port =
            parse_optional_port(&lookup, "PURECLOUD_SANDBOX_SYNC_VAULT_PORT", Some(0), true)?
                .unwrap_or(0);

        let fixed_ports = [
            single_instance_port,
            openlist_port,
            bridge_port,
            sync_vault_port,
            ts_control_port.unwrap_or(0),
            ts_proxy_port.unwrap_or(0),
        ];
        for (index, port) in fixed_ports.iter().enumerate() {
            if *port != 0 && fixed_ports[..index].contains(port) {
                return Err("SANDBOX_VIOLATION: fixed sandbox ports must be distinct".to_string());
            }
        }

        let mut pinned = Vec::new();
        #[cfg(windows)]
        let mut directory_ids = Vec::new();
        let required = std::iter::once(root_dir.clone())
            .chain(sandbox_directories(&root_dir))
            .chain(bin_dir_override.iter().cloned());
        for directory in required {
            pin_directory(&directory, &protected, &mut pinned)?;
            #[cfg(windows)]
            {
                let handle = pinned
                    .last()
                    .ok_or("SANDBOX_VIOLATION: missing directory handle")?;
                let id = local_files::identity(handle)
                    .map_err(|error| proof_error(&directory, error))?;
                directory_ids.push((directory, id));
            }
        }
        check_tree(&root_dir)?;

        Ok(Self::Enabled(SandboxConfig {
            root_dir,
            bin_dir_override,
            single_instance_port,
            openlist_port,
            bridge_port,
            ts_control_port,
            ts_proxy_port,
            sync_vault_port,
            _directories: Arc::new(pinned),
            #[cfg(windows)]
            directory_ids: Arc::new(directory_ids),
            protected_names: Arc::new(protected),
        }))
    }

    pub fn from_process_env() -> Result<Self, String> {
        process_launch_policy(
            std::env::args_os().skip(1),
            std::env::vars_os(),
            EXPERIMENT_ARTIFACT,
        )
    }

    /// The public layout constructor is for static/fixture inspection. It cannot
    /// authorize a service, even when passed directly to a manager constructor.
    pub(crate) fn require_runtime_admission(&self) -> Result<(), String> {
        match self {
            Self::Disabled => Ok(()),
            Self::Enabled(_) => Err(NO_TRUSTED_ADMISSION.to_string()),
        }
    }

    /// Owns the admission check for every experimental TCP listener.
    pub(crate) fn bind_loopback_listener(
        &self,
        name: &str,
        configured_port: u16,
    ) -> Result<(TcpListener, u16), String> {
        if !self.is_enabled() {
            return Err(
                "SANDBOX_VIOLATION: an experimental listener requires a sandbox policy".to_string(),
            );
        }
        self.require_runtime_admission()?;
        bind_sandbox_loopback_listener(name, configured_port)
    }

    pub(crate) fn bind_tokio_loopback_listener(
        &self,
        name: &str,
        configured_port: u16,
    ) -> Result<(tokio::net::TcpListener, u16), String> {
        let (listener, port) = self.bind_loopback_listener(name, configured_port)?;
        Ok((into_tokio_listener(listener)?, port))
    }

    pub fn init_process_guard() -> Result<Self, String> {
        PROCESS_SANDBOX_POLICY
            .get_or_init(Self::from_process_env)
            .clone()
    }

    pub fn active() -> Option<Self> {
        PROCESS_SANDBOX_POLICY
            .get()
            .and_then(|result| result.as_ref().ok())
            .cloned()
    }

    /// 读取当前生效策略；若未提前调用 [`Self::init_process_guard`] 则即时读取进程环境并严格 Fail-Closed。
    pub fn resolve_current_process() -> Result<Self, String> {
        if let Some(existing) = PROCESS_SANDBOX_POLICY.get() {
            return existing.clone();
        }
        Self::from_process_env()
    }

    /// 供保留旧签名的子系统构造函数调用：非沙盒模式下返回 `Disabled`，沙盒非法配置时立即 panic（绝不 Fail-Open）。
    pub fn current_or_disabled() -> Self {
        Self::resolve_current_process().unwrap_or_else(|err| panic!("{err}"))
    }

    pub fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled(_))
    }

    pub fn config(&self) -> Option<&SandboxConfig> {
        match self {
            Self::Disabled => None,
            Self::Enabled(cfg) => Some(cfg),
        }
    }

    pub fn validate_sandbox_binary_path(&self, candidate: &Path) -> bool {
        !self.is_enabled() || self.pin_sandbox_binary(candidate).is_ok()
    }

    pub(crate) fn pin_sandbox_binary(&self, candidate: &Path) -> Result<Vec<File>, String> {
        let cfg = self
            .config()
            .ok_or("SANDBOX_VIOLATION: no sandbox policy")?;
        if !candidate.starts_with(&cfg.root_dir) {
            return Err("SANDBOX_VIOLATION: binary is outside the experiment".to_string());
        }
        validate_path_syntax(candidate)?;
        let parent = candidate
            .parent()
            .ok_or("SANDBOX_VIOLATION: missing binary parent")?;
        let mut pins = Vec::new();
        pin_directory(parent, &cfg.protected_names, &mut pins)?;
        self.verify_pinned_directories(cfg)?;
        let executable =
            local_files::open(candidate, false, true).map_err(|e| proof_error(candidate, e))?;
        #[cfg(windows)]
        {
            let identity = local_files::identity(&executable)
                .map_err(|error| proof_error(candidate, error))?;
            if !cfg
                .directory_ids
                .iter()
                .any(|(path, id)| path == &cfg.root_dir && id.volume == identity.volume)
            {
                return Err("SANDBOX_VIOLATION: executable changed volume".to_string());
            }
        }
        pins.push(executable);
        Ok(pins)
    }

    pub(crate) fn verify_runtime_directory(&self, directory: &Path) -> Result<(), String> {
        if let Some(cfg) = self.config() {
            if !directory.starts_with(&cfg.root_dir) {
                return Err(
                    "SANDBOX_VIOLATION: runtime directory is outside the experiment".to_string(),
                );
            }
            let mut pins = Vec::new();
            pin_directory(directory, &cfg.protected_names, &mut pins)?;
            self.verify_pinned_directories(cfg)?;
            // This scan only rejects surprising existing entries. An external
            // engine using file names still needs a trusted OS storage boundary.
            check_tree(directory)?;
        }
        Ok(())
    }

    fn verify_pinned_directories(&self, config: &SandboxConfig) -> Result<(), String> {
        #[cfg(not(windows))]
        let _ = config;
        #[cfg(windows)]
        for (path, expected) in config.directory_ids.iter() {
            let directory =
                local_files::open(path, true, true).map_err(|error| proof_error(path, error))?;
            let actual =
                local_files::identity(&directory).map_err(|error| proof_error(path, error))?;
            if actual != *expected {
                return Err("SANDBOX_VIOLATION: a pinned directory changed identity".to_string());
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn opened_sandbox_image(pins: &[File]) -> Result<PathBuf, String> {
        let image = pins
            .last()
            .ok_or("SANDBOX_VIOLATION: missing executable handle")?;
        local_files::opened_name(image).map_err(|error| error.to_string())
    }

    pub(crate) fn verify_paths(&self, paths: &AppPaths) -> Result<(), String> {
        if let Some(cfg) = self.config() {
            let [data, bin, temp, webview, _] = sandbox_directories(&cfg.root_dir);
            if paths.release_dir != cfg.root_dir
                || paths.data_dir != data
                || paths.bin_dir != bin
                || paths.temp_dir != temp
                || paths.webview_dir != webview
                || paths.config_file != data.join("cloudglass_config.json")
                || paths.bridge_config_file != data.join("companion_bridge.json")
                || paths.video_cookies_file != data.join("video_cookies.txt")
            {
                return Err(
                    "SANDBOX_VIOLATION: runtime paths do not match the preflight".to_string(),
                );
            }
            self.verify_runtime_directory(&data)?;
        }
        Ok(())
    }
}

/// 跨平台便携路径管理器
/// Windows 严格锁定在 `F:\AI_Workspace\Projects\Pure series\PureCloud\Release\data`（或便携版同级 `data` 目录），绝不触碰 `C:\Users\...\AppData`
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
    /// 若已启用 `PURECLOUD_SANDBOX_MODE=1` 且沙盒校验不通过，将在创建任何目录前立即 panic 中止。
    pub fn resolve_early() -> Self {
        let policy = SandboxPolicy::resolve_current_process()
            .unwrap_or_else(|err| panic!("{err}"));
        Self::resolve_with_policy(&policy).unwrap_or_else(|err| panic!("{err}"))
    }

    /// 基于显式 [`SandboxPolicy`] 解析并初始化目录（先完整校验再落盘，避免并行测试环境变量竞态）
    pub fn resolve_with_policy(policy: &SandboxPolicy) -> Result<Self, String> {
        let (release_dir, data_dir, temp_dir) = match policy {
            SandboxPolicy::Enabled(cfg) => {
                let sb = cfg.root_dir.clone();
                let data = sb.join("data");
                let temp = data.join("temp");
                (sb, data, temp)
            }
            SandboxPolicy::Disabled => Self::detect_base_dirs(),
        };

        let bin_dir = data_dir.join("bin");
        let webview_dir = data_dir.join("webview2");
        let config_file = data_dir.join("cloudglass_config.json");
        let bridge_config_file = data_dir.join("companion_bridge.json");
        let video_cookies_file = data_dir.join("video_cookies.txt");

        if !policy.is_enabled() {
            #[cfg(not(target_os = "android"))]
            {
                std::fs::create_dir_all(&data_dir)
                    .map_err(|e| format!("创建 data_dir 失败 ({}): {e}", data_dir.display()))?;
                std::fs::create_dir_all(&bin_dir)
                    .map_err(|e| format!("创建 bin_dir 失败 ({}): {e}", bin_dir.display()))?;
                std::fs::create_dir_all(&temp_dir)
                    .map_err(|e| format!("创建 temp_dir 失败 ({}): {e}", temp_dir.display()))?;
            }
            #[cfg(any(windows, target_os = "linux"))]
            {
                std::fs::create_dir_all(&webview_dir).map_err(|e| {
                    format!("创建 webview_dir 失败 ({}): {e}", webview_dir.display())
                })?;
            }
        }

        let paths = Self {
            data_dir,
            bin_dir,
            temp_dir,
            webview_dir,
            config_file,
            bridge_config_file,
            video_cookies_file,
            release_dir,
        };
        policy.verify_paths(&paths)?;
        Ok(paths)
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
            // 0. 支持受控测试/实机验收隔离沙盒目录（严禁指向 AppData，互不干扰正在运行的正式版实例）
            if let Ok(raw_sandbox) = std::env::var("PURECLOUD_SANDBOX_DIR") {
                let trimmed = raw_sandbox.trim();
                let lower = trimmed.to_lowercase();
                if !trimmed.is_empty()
                    && !lower.contains("\\appdata\\")
                    && !lower.contains("/appdata/")
                {
                    let sb = PathBuf::from(trimmed);
                    let data = sb.join("data");
                    let temp = data.join("temp");
                    return (sb, data, temp);
                }
            }

            // 1. 优先检查工作区规范路径（2026-12 迁移至 F:\AI_Workspace\Projects\Pure series\PureCloud，旧 F:\Pure series 仅作兼容回退）：
            //    - 持久数据位于 <PureCloud>\Release\data
            //    - OpenList 临时目录及 Rust 流式缓冲文件严格固定在 <PureCloud>\data\temp（零 C 盘污染）
            for root in WORKSPACE_PURECLOUD_ROOTS {
                let workspace_root = PathBuf::from(root);
                let canonical_workspace_release = workspace_root.join("Release");
                if canonical_workspace_release.exists() || workspace_root.exists() {
                    let data = canonical_workspace_release.join("data");
                    let temp = workspace_root.join("data").join("temp");
                    return (canonical_workspace_release, data, temp);
                }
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

        #[cfg(target_os = "linux")]
        {
            let exe_path = std::env::current_exe().ok();
            let data_override = std::env::var("PURECLOUD_DATA_ROOT").ok();
            let xdg_data_home = std::env::var("XDG_DATA_HOME").ok();
            let home = std::env::var("HOME").ok();
            let fallback_tmp = std::env::temp_dir();
            resolve_linux_base_dirs_from(
                exe_path.as_deref(),
                data_override.as_deref(),
                xdg_data_home.as_deref(),
                home.as_deref(),
                &fallback_tmp,
            )
        }

        #[cfg(all(not(windows), not(target_os = "linux")))]
        {
            let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let data = base.join("openlist");
            let temp = data.join("temp");
            (base, data, temp)
        }
    }

    /// 汇总全仓所有桌面端 `WebviewWindowBuilder::data_directory` 所用的 profile 目录清单（纯函数，便于审计与测试）
    pub fn webview_profile_dirs(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("main", self.webview_dir.clone()),
            (
                "cg-video-login-overseas",
                self.webview_dir.join("video_auth_overseas"),
            ),
            (
                "cg-video-login-direct_and_douyin_probe",
                self.webview_dir.join("video_auth_direct"),
            ),
            (
                "cg-baidu-login",
                self.webview_dir.join("baidu_auth_direct"),
            ),
        ]
    }

    /// 在 Windows 启动 WebView2 之前需要注入/清除的进程环境变量计划（纯函数，便于回归测试）：
    /// - 设置 `TEMP` / `TMP` 指向受控 `temp_dir`（零 C 盘污染）；
    /// - 清除 `WEBVIEW2_USER_DATA_FOLDER`，确保各窗口显式 `data_directory(profile_dir)` 独立隔离不被覆盖。
    pub fn portable_webview_env_plan(&self) -> (Vec<(&'static str, PathBuf)>, Vec<&'static str>) {
        let sets = vec![("TEMP", self.temp_dir.clone()), ("TMP", self.temp_dir.clone())];
        let removes = vec!["WEBVIEW2_USER_DATA_FOLDER"];
        (sets, removes)
    }

    /// 设置常规启动使用的临时目录提示。WebView2 的有效配置仍受系统策略控制。
    pub fn apply_portable_webview_env(&self) {
        #[cfg(windows)]
        {
            let (sets, removes) = self.portable_webview_env_plan();
            for key in removes {
                std::env::remove_var(key);
            }
            for (key, val) in sets {
                std::env::set_var(key, val);
            }
        }
    }

    /// 查找内嵌/伴随的 OpenList 可执行内核（受当前生效 [`SandboxPolicy`] 约束）
    pub fn find_openlist_binary(&self) -> Option<PathBuf> {
        let policy = SandboxPolicy::current_or_disabled();
        self.find_openlist_binary_with_policy(&policy)
    }

    /// 基于显式 [`SandboxPolicy`] 查找 OpenList 二进制：
    /// 沙盒模式下彻底禁用 `current_exe()` 外部目录及 `WORKSPACE_PURECLOUD_ROOTS` 回退扫描。
    pub fn find_openlist_binary_with_policy(&self, policy: &SandboxPolicy) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            if let Some(cfg) = policy.config() {
                let mut candidates: Vec<PathBuf> = vec![
                    self.bin_dir.join("openlist.exe"),
                    self.release_dir.join("openlist.exe"),
                ];
                if let Some(ref custom_bin) = cfg.bin_dir_override {
                    candidates.push(custom_bin.join("openlist.exe"));
                }
                return candidates
                    .into_iter()
                    .find(|p| policy.validate_sandbox_binary_path(p));
            }

            let mut candidates: Vec<PathBuf> = Vec::new();

            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(exe_dir) = exe_path.parent() {
                    candidates.push(exe_dir.join("openlist.exe"));
                    candidates.push(exe_dir.join("binaries").join("openlist.exe"));
                }
            }

            candidates.push(self.release_dir.join("openlist.exe"));
            for root in WORKSPACE_PURECLOUD_ROOTS {
                let base = PathBuf::from(root);
                candidates.push(base.join("Release").join("openlist.exe"));
                candidates.push(base.join("src-tauri").join("binaries").join("openlist.exe"));
            }

            candidates.into_iter().find(|p| p.is_file())
        }

        #[cfg(target_os = "android")]
        {
            let _ = policy;
            // 1. 优先读取 Kotlin MainActivity / OpenListForegroundService 记录的 nativeLibraryDir/libopenlist.so 路径
            let hint_file = self.data_dir.join("native_bin_path.txt");
            if let Ok(raw) = std::fs::read_to_string(&hint_file) {
                let p = PathBuf::from(raw.trim());
                if p.is_file() {
                    return Some(p);
                }
            }

            // 2. 通过 /proc/self/maps 自动解析当前进程加载的 libpurecloud_lib.so 所在的 arm64 原生库目录
            if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
                for line in maps.lines() {
                    if line.contains("libpurecloud_lib.so") || line.contains("libcloudglass_lib.so") {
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

        #[cfg(target_os = "linux")]
        {
            if let Some(cfg) = policy.config() {
                let mut candidates: Vec<PathBuf> = vec![
                    self.bin_dir.join("openlist"),
                    self.release_dir.join("openlist"),
                ];
                if let Some(ref custom_bin) = cfg.bin_dir_override {
                    candidates.push(custom_bin.join("openlist"));
                }
                return candidates
                    .into_iter()
                    .find(|p| policy.validate_sandbox_binary_path(p));
            }

            let exe_path = std::env::current_exe().ok();
            resolve_linux_companion_binary(
                "openlist",
                exe_path.as_deref(),
                &self.bin_dir,
                &self.release_dir,
            )
        }

        #[cfg(all(not(windows), not(target_os = "android"), not(target_os = "linux")))]
        {
            let _ = policy;
            None
        }
    }

    /// 内嵌用户态 Tailscale (tsnet) 持久化节点密钥与状态目录（100% 零 AppData 污染）
    pub fn tsnet_state_dir(&self) -> PathBuf {
        self.data_dir.join("tsnet_state")
    }

    /// 查找内嵌的用户态 Tailscale 隧道引擎（Android: `nativeLibraryDir/libtsbridge.so`）
    pub fn find_tsbridge_binary(&self) -> Option<PathBuf> {
        let policy = SandboxPolicy::current_or_disabled();
        self.find_tsbridge_binary_with_policy(&policy)
    }

    /// 基于显式 [`SandboxPolicy`] 查找 tsbridge 二进制：
    /// 沙盒模式下彻底禁用 `current_exe()` 外部目录回退，仅允许沙盒专属目录加载。
    pub fn find_tsbridge_binary_with_policy(&self, policy: &SandboxPolicy) -> Option<PathBuf> {
        #[cfg(target_os = "android")]
        {
            if policy.is_enabled() {
                return None;
            }
            let hint_file = self.data_dir.join("native_tsbridge_path.txt");
            if let Ok(raw) = std::fs::read_to_string(&hint_file) {
                let p = PathBuf::from(raw.trim());
                if p.is_file() {
                    return Some(p);
                }
            }

            if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
                for line in maps.lines() {
                    if line.contains("libpurecloud_lib.so") || line.contains("libcloudglass_lib.so") {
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

            if let Some(openlist_bin) = self.find_openlist_binary_with_policy(policy) {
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
            if let Some(cfg) = policy.config() {
                let mut candidates: Vec<PathBuf> = vec![
                    self.bin_dir.join("tsbridge.exe"),
                    self.release_dir.join("tsbridge.exe"),
                ];
                if let Some(ref custom_bin) = cfg.bin_dir_override {
                    candidates.push(custom_bin.join("tsbridge.exe"));
                }
                return candidates
                    .into_iter()
                    .find(|p| policy.validate_sandbox_binary_path(p));
            }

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

        #[cfg(target_os = "linux")]
        {
            if let Some(cfg) = policy.config() {
                let mut candidates: Vec<PathBuf> = vec![
                    self.bin_dir.join("tsbridge"),
                    self.release_dir.join("tsbridge"),
                ];
                if let Some(ref custom_bin) = cfg.bin_dir_override {
                    candidates.push(custom_bin.join("tsbridge"));
                }
                return candidates
                    .into_iter()
                    .find(|p| policy.validate_sandbox_binary_path(p));
            }

            let exe_path = std::env::current_exe().ok();
            resolve_linux_companion_binary(
                "tsbridge",
                exe_path.as_deref(),
                &self.bin_dir,
                &self.release_dir,
            )
        }

        #[cfg(all(not(windows), not(target_os = "android"), not(target_os = "linux")))]
        {
            let _ = policy;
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

    /// PC-BUG-009：收集 Android 侧 Rust (`<dataDir>/openlist`) 与 Kotlin (`<filesDir>/openlist`)
    /// 共享桥接/代理/VPN 标记文件的所有候选目录（按优先级去重），杜绝因 Tauri `app_local_data_dir`
    /// 与 `Context.filesDir` 层级差异导致找不到 `android_yt_solver_bridge.json` 等文件。
    pub fn android_shared_marker_dirs(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !p.as_os_str().is_empty() && !out.iter().any(|existing| existing == &p) {
                out.push(p);
            }
        };
        push_unique(self.data_dir.clone());
        push_unique(self.release_dir.join("files").join("openlist"));
        if let Some(parent) = self.data_dir.parent() {
            push_unique(parent.join("files").join("openlist"));
            if let Some(grand) = parent.parent() {
                push_unique(grand.join("openlist"));
            }
        }
        out
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_linux_readonly_system_prefix(dir: &Path) -> bool {
    let raw = dir.to_string_lossy();
    [
        "/usr",
        "/opt",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/snap",
        "/nix",
        "/etc",
        "/var",
        "/tmp/.mount_",
    ]
    .iter()
    .any(|prefix| {
        if prefix.ends_with('_') {
            raw.starts_with(prefix)
        } else {
            raw == *prefix || raw.starts_with(&format!("{prefix}/"))
        }
    })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn resolve_linux_base_dirs_from(
    exe_path: Option<&Path>,
    data_override: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
    fallback_temp: &Path,
) -> (PathBuf, PathBuf, PathBuf) {
    if let Some(raw) = data_override.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        if !lower.contains("\\appdata\\") && !lower.contains("/appdata/") {
            let root = PathBuf::from(raw);
            let data = root.join("data");
            let temp = data.join("temp");
            return (root, data, temp);
        }
    }

    if let Some(exe_dir) = exe_path.and_then(Path::parent) {
        if !is_linux_readonly_system_prefix(exe_dir)
            && (exe_dir.join(".portable").is_file() || exe_dir.join("data").is_dir())
        {
            let base = exe_dir.to_path_buf();
            let data = base.join("data");
            let temp = data.join("temp");
            return (base, data, temp);
        }
    }

    if let Some(xdg) = xdg_data_home
        .map(str::trim)
        .filter(|s| s.starts_with('/') && s.len() > 1)
    {
        let base = PathBuf::from(xdg).join("purecloud");
        let data = base.join("data");
        let temp = data.join("temp");
        return (base, data, temp);
    }

    if let Some(h) = home
        .map(str::trim)
        .filter(|s| s.starts_with('/') && s.len() > 1)
    {
        let base = PathBuf::from(h).join(".local").join("share").join("purecloud");
        let data = base.join("data");
        let temp = data.join("temp");
        return (base, data, temp);
    }

    let base = fallback_temp.join("purecloud");
    let data = base.join("data");
    let temp = data.join("temp");
    (base, data, temp)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn resolve_linux_companion_binary(
    binary_name: &str,
    exe_path: Option<&Path>,
    bin_dir: &Path,
    release_dir: &Path,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = exe_path.and_then(Path::parent) {
        candidates.push(exe_dir.join(binary_name));
        candidates.push(exe_dir.join("binaries").join(binary_name));
    }
    candidates.push(bin_dir.join(binary_name));
    candidates.push(release_dir.join(binary_name));
    candidates.push(PathBuf::from("/opt/purecloud").join(binary_name));
    candidates.push(PathBuf::from("/usr/lib/purecloud").join(binary_name));
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn unique_test_sandbox_root(tag: &str) -> (PathBuf, Vec<File>) {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        #[cfg(windows)]
        let base = PathBuf::from(
            std::env::var_os("PURE_SERIES_TEST_FIXTURE_ROOT")
                .expect("provide a preprovisioned synthetic fixture root in the isolated guest"),
        );
        #[cfg(not(windows))]
        let base = std::env::temp_dir();
        let protected = protected_paths(&|key| std::env::var(key).ok());
        let mut pins = Vec::new();
        pin_directory(&base, &protected, &mut pins)
            .expect("verify fixture base before creating files");
        (
            base.join(format!("{tag}_{}_{}", std::process::id(), nonce)),
            pins,
        )
    }

    fn launch(
        args: &[&str],
        environment: &[(&str, &str)],
        fixed: bool,
    ) -> Result<SandboxPolicy, String> {
        process_launch_policy(
            args.iter().map(|arg| OsString::from(*arg)),
            environment
                .iter()
                .map(|(key, value)| (OsString::from(*key), OsString::from(*value))),
            fixed,
        )
    }

    #[test]
    fn test_fixture_location_does_not_change_the_launch_mode() {
        let fixture = ("PURE_SERIES_TEST_FIXTURE_ROOT", "fixture");
        assert!(matches!(
            launch(&[], &[fixture], false).unwrap(),
            SandboxPolicy::Disabled
        ));
        assert!(launch(&[], &[fixture, ("WP00A_ADMISSION_SHA256", "")], false).is_err());
        assert!(launch(&[], &[("WP00A_FIXTURE_ROOT", "fixture")], false).is_err());
    }

    #[test]
    fn normal_launch_is_separate_from_experiment_intent() {
        for args in [&[][..], &[NORMAL_LAUNCH_FLAG][..]] {
            assert!(matches!(
                launch(args, &[], false).unwrap(),
                SandboxPolicy::Disabled
            ));
        }
        for args in [
            &[][..],
            &[NORMAL_LAUNCH_FLAG][..],
            &[SANDBOX_LAUNCH_FLAG][..],
        ] {
            assert!(launch(args, &[], true)
                .unwrap_err()
                .contains("SANDBOX_VIOLATION"));
        }
        for mode in ["", " ", "0", "true", "1 "] {
            assert!(launch(
                &[SANDBOX_LAUNCH_FLAG],
                &[("PURECLOUD_SANDBOX_MODE", mode)],
                false
            )
            .unwrap_err()
            .contains("SANDBOX_VIOLATION"));
        }
        for key in SANDBOX_SETTINGS {
            for value in ["", "fixture"] {
                assert!(
                    launch(&[], &[(key, value)], false)
                        .unwrap_err()
                        .contains("SANDBOX_VIOLATION"),
                    "{key}"
                );
            }
        }
        for args in [
            vec![NORMAL_LAUNCH_FLAG, SANDBOX_LAUNCH_FLAG],
            vec![SANDBOX_LAUNCH_FLAG, SANDBOX_LAUNCH_FLAG],
            vec!["--WP00A-SANDBOX"],
        ] {
            assert!(launch(&args, &[], false)
                .unwrap_err()
                .contains("SANDBOX_VIOLATION"));
        }
        assert!(launch(
            &[NORMAL_LAUNCH_FLAG],
            &[("wp00a_admission_sha256", "fixture")],
            false
        )
        .is_err());
        assert!(launch(&[], &[("wp00a_undefined_input", "fixture")], false).is_err());
        assert!(launch(
            &[SANDBOX_LAUNCH_FLAG],
            &[
                ("PURECLOUD_SANDBOX_MODE", "1"),
                ("purecloud_sandbox_mode", "0")
            ],
            false
        )
        .unwrap_err()
        .contains("duplicate"));
    }

    #[test]
    fn experimental_layout_and_launcher_hash_cannot_supply_admission() {
        let inputs = [
            ("PURECLOUD_SANDBOX_MODE", "1"),
            ("PURECLOUD_SANDBOX_DIR", r"C:\unused-synthetic-fixture"),
            ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
            (
                "WP00A_ADMISSION_SHA256",
                "1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef",
            ),
        ];
        for (args, fixed) in [(&[SANDBOX_LAUNCH_FLAG][..], false), (&[][..], true)] {
            assert_eq!(
                launch(args, &inputs, fixed).unwrap_err(),
                NO_TRUSTED_ADMISSION
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_experiment_input_cannot_disappear() {
        use std::os::windows::ffi::OsStringExt;
        for key in [
            "PURECLOUD_SANDBOX_MODE",
            "WP00A_ADMISSION_SHA256",
            "PURECLOUD_SANDBOX_DIR",
        ] {
            let result = process_launch_policy(
                [],
                [(OsString::from(key), OsString::from_wide(&[0xD800]))],
                false,
            );
            assert!(result.unwrap_err().contains("not valid Unicode"));
        }
    }

    #[test]
    fn occupied_fixed_port_never_falls_back_to_another_listener() {
        let (occupied, port) = bind_sandbox_loopback_listener("fixture", 0).unwrap();
        let name = "PURECLOUD_SANDBOX_OPENLIST_PORT";
        let error = bind_sandbox_loopback_listener(name, port)
            .expect_err("a fixed port must not fall back to another port");
        assert!(error.starts_with(&format!("SANDBOX_PORT_UNAVAILABLE: {name} 127.0.0.1:{port}:")));
        assert_eq!(occupied.local_addr().unwrap().port(), port);
    }

    #[test]
    fn a_regular_policy_cannot_bind_an_experimental_listener() {
        let error = SandboxPolicy::Disabled
            .bind_loopback_listener("regular policy", 5244)
            .unwrap_err();
        assert_eq!(
            error,
            "SANDBOX_VIOLATION: an experimental listener requires a sandbox policy"
        );
    }

    #[test]
    fn test_paths_zero_appdata_and_subdirs() {
        let (sb_root, _fixture_pins) = unique_test_sandbox_root("subdirs");
        fs::create_dir(&sb_root).expect("create fresh fixture");
        for directory in sandbox_directories(&sb_root) {
            fs::create_dir_all(directory).expect("provision isolated directory fixture");
        }
        let mut env_map: HashMap<&str, String> = HashMap::new();
        env_map.insert("PURECLOUD_SANDBOX_MODE", "1".to_string());
        env_map.insert(
            "PURECLOUD_SANDBOX_DIR",
            sb_root.to_string_lossy().into_owned(),
        );
        env_map.insert("PURECLOUD_SINGLE_INSTANCE_PORT", "0".to_string());

        let policy = SandboxPolicy::from_lookup(|k| env_map.get(k).cloned())
            .expect("valid isolated sandbox policy");
        let p = AppPaths::resolve_with_policy(&policy).expect("resolve sandbox paths");

        assert!(p.is_zero_appdata_compliant());
        assert!(p.bin_dir.starts_with(&p.data_dir));
        let temp_lower = p.temp_dir.to_string_lossy().to_lowercase();
        assert!(!temp_lower.starts_with("c:\\users\\"));
        assert!(
            p.temp_dir.starts_with(&p.data_dir)
                || p.temp_dir
                    == PathBuf::from(r"F:\AI_Workspace\Projects\Pure series\PureCloud\data\temp")
                || p.temp_dir == PathBuf::from(r"F:\Pure series\PureCloud\data\temp")
        );
        assert_eq!(p.release_dir, sb_root);
        assert_eq!(
            policy
                .bind_loopback_listener("layout-only policy", 0)
                .unwrap_err(),
            NO_TRUSTED_ADMISSION
        );
        #[cfg(windows)]
        {
            let first = local_files::open(&p.data_dir, true, true).unwrap();
            let second = local_files::open(&p.data_dir, true, true).unwrap();
            let bin = local_files::open(&p.bin_dir, true, true).unwrap();
            let first_id = local_files::identity(&first).unwrap();
            let bin_id = local_files::identity(&bin).unwrap();
            assert_eq!(first_id, local_files::identity(&second).unwrap());
            assert_eq!(first_id.volume, bin_id.volume);
            assert_ne!(first_id, bin_id);
        }
        assert!(p.data_dir.starts_with(&sb_root));
        assert!(p.bin_dir.starts_with(&p.data_dir));
        assert!(p.temp_dir.starts_with(&p.data_dir));
        assert!(p.webview_dir.starts_with(&p.data_dir));
        assert!(p.config_file.starts_with(&p.data_dir));
        assert!(p.bridge_config_file.starts_with(&p.data_dir));
        assert!(p.video_cookies_file.starts_with(&p.data_dir));
        assert!(p.tsnet_state_dir().starts_with(&p.data_dir));

        let (sets, removes) = p.portable_webview_env_plan();
        assert!(removes.contains(&"WEBVIEW2_USER_DATA_FOLDER"));
        assert!(sets.iter().any(|(k, v)| *k == "TEMP" && v == &p.temp_dir));
        assert!(sets.iter().any(|(k, v)| *k == "TMP" && v == &p.temp_dir));

        for (_label, profile_dir) in p.webview_profile_dirs() {
            assert!(profile_dir.starts_with(&p.webview_dir));
        }

        drop(policy);
        std::fs::remove_dir_all(&sb_root).expect("remove owned directory fixture");
    }

    #[test]
    fn test_sandbox_policy_disabled_when_unset() {
        let empty: HashMap<&str, String> = HashMap::new();
        let policy = SandboxPolicy::from_lookup(|k| empty.get(k).cloned())
            .expect("non-sandbox mode should succeed");
        assert!(matches!(policy, SandboxPolicy::Disabled));
    }

    #[test]
    fn test_linux_xdg_and_portable_base_dirs_resolution() {
        let tmp_root = std::env::temp_dir().join(format!(
            "pc_linux_paths_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&tmp_root).unwrap();

        // 1. /opt/purecloud 系统只读目录安装时，优先落入 XDG_DATA_HOME/purecloud/data
        let opt_exe = PathBuf::from("/opt/purecloud/purecloud");
        let (rel1, data1, temp1) = resolve_linux_base_dirs_from(
            Some(&opt_exe),
            None,
            Some("/home/alice/.local/share-custom"),
            Some("/home/alice"),
            &tmp_root,
        );
        assert_eq!(rel1, PathBuf::from("/home/alice/.local/share-custom/purecloud"));
        assert_eq!(data1, PathBuf::from("/home/alice/.local/share-custom/purecloud/data"));
        assert_eq!(temp1, PathBuf::from("/home/alice/.local/share-custom/purecloud/data/temp"));

        // 2. 未设置 XDG_DATA_HOME 时，回退至 HOME/.local/share/purecloud/data
        let (rel2, data2, temp2) = resolve_linux_base_dirs_from(
            Some(&opt_exe),
            None,
            None,
            Some("/home/alice"),
            &tmp_root,
        );
        assert_eq!(rel2, PathBuf::from("/home/alice/.local/share/purecloud"));
        assert_eq!(data2, PathBuf::from("/home/alice/.local/share/purecloud/data"));
        assert_eq!(temp2, PathBuf::from("/home/alice/.local/share/purecloud/data/temp"));

        // 3. 用户目录下的便携解压包（含 .portable 标记或同级 data 目录）启用便携模式
        let portable_dir = tmp_root.join("PureCloud-Portable");
        std::fs::create_dir_all(portable_dir.join("data")).unwrap();
        let portable_exe = portable_dir.join("purecloud");
        if !is_linux_readonly_system_prefix(&portable_dir) {
            let (rel3, data3, temp3) = resolve_linux_base_dirs_from(
                Some(&portable_exe),
                None,
                Some("/home/alice/.local/share"),
                Some("/home/alice"),
                &tmp_root,
            );
            assert_eq!(rel3, portable_dir);
            assert_eq!(data3, portable_dir.join("data"));
            assert_eq!(temp3, portable_dir.join("data").join("temp"));
        }

        // 4. 伴随内核二进制查找优先级：exe 同级目录优先
        let companion_dir = tmp_root.join("bundle");
        std::fs::create_dir_all(&companion_dir).unwrap();
        let fake_openlist = companion_dir.join("openlist");
        std::fs::write(&fake_openlist, b"\x7fELF").unwrap();
        let found = resolve_linux_companion_binary(
            "openlist",
            Some(&companion_dir.join("purecloud")),
            &tmp_root.join("empty_bin"),
            &tmp_root.join("empty_rel"),
        );
        assert_eq!(found, Some(fake_openlist));

        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
