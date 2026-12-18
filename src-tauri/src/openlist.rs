use crate::config::{CloudGlassConfig, UserPreferencesDto};
use crate::job_object::WinJobObject;
use crate::paths::{AppPaths, SandboxPolicy};
use crate::proxy::{GoogleDriveProbeStatus, ResolvedProxy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
mod process_owner {
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::{io, mem, path::Path};
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetProcessIdOfThread, GetProcessTimes, OpenThread, QueryFullProcessImageNameW,
        ResumeThread, WaitForSingleObject, PROCESS_NAME_NATIVE, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SUSPEND_RESUME,
    };

    #[repr(C)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        id: u32,
        owner: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
        fn Thread32First(snapshot: HANDLE, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: HANDLE, entry: *mut ThreadEntry) -> i32;
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(
            table: *mut std::ffi::c_void,
            size: *mut u32,
            ordered: i32,
            family: u32,
            class: u32,
            reserved: u32,
        ) -> u32;
        fn GetExtendedUdpTable(
            table: *mut std::ffi::c_void,
            size: *mut u32,
            ordered: i32,
            family: u32,
            class: u32,
            reserved: u32,
        ) -> u32;
    }

    pub(super) struct Identity {
        handle: OwnedHandle,
        pid: u32,
        creation: u64,
    }

    fn creation_time(handle: HANDLE) -> io::Result<u64> {
        // SAFETY: all four output structures are writable and the caller owns the handle.
        unsafe {
            let (mut birth, mut end, mut kernel, mut user) = (
                mem::zeroed::<FILETIME>(),
                mem::zeroed::<FILETIME>(),
                mem::zeroed::<FILETIME>(),
                mem::zeroed::<FILETIME>(),
            );
            if GetProcessTimes(handle, &mut birth, &mut end, &mut kernel, &mut user) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime))
        }
    }

    impl Identity {
        pub(super) fn record(child: &Child, pinned_image: &Path) -> io::Result<Self> {
            let handle = child.as_handle().try_clone_to_owned()?;
            let mut image = vec![0u16; 32768];
            let mut length = image.len() as u32;
            // SAFETY: the live child handle and writable UTF-16 buffer outlive the call.
            if unsafe {
                QueryFullProcessImageNameW(
                    handle.as_raw_handle(),
                    PROCESS_NAME_NATIVE,
                    image.as_mut_ptr(),
                    &mut length,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            use std::os::windows::ffi::OsStringExt;
            let name = image
                .get(..length as usize)
                .ok_or_else(|| io::Error::other("invalid image length"))?;
            let actual = std::ffi::OsString::from_wide(name);
            if !crate::paths::windows_names_equal(pinned_image.as_os_str(), &actual)? {
                return Err(io::Error::other(
                    "child image differs from the pinned executable",
                ));
            }
            let creation = creation_time(handle.as_raw_handle())?;
            Ok(Self {
                handle,
                pid: child.id(),
                creation,
            })
        }

        pub(super) fn alive(&self) -> bool {
            // SAFETY: the original process object is held by the owned handle.
            let wait = unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) };
            wait == WAIT_TIMEOUT
                && creation_time(self.handle.as_raw_handle()).ok() == Some(self.creation)
        }

        pub(super) fn listening(&self, port: u16) -> io::Result<bool> {
            let mut owned = false;
            for row in tcp_rows(2, 6)?.chunks_exact(6) {
                if row[0] != 2 || port_value(row[2]) != port {
                    continue;
                }
                if row[5] != self.pid || Ipv4Addr::from(row[1].to_ne_bytes()) != Ipv4Addr::LOCALHOST
                {
                    return Err(io::Error::other(
                        "listener is foreign or bound outside IPv4 loopback",
                    ));
                }
                owned = true;
            }
            for row in tcp_rows(23, 14)?.chunks_exact(14) {
                if row[12] == 2 && port_value(row[5]) == port {
                    return Err(io::Error::other("unexpected IPv6 listener on sandbox port"));
                }
            }
            Ok(owned && self.alive())
        }

        pub(super) fn owns_connection(
            &self,
            server: SocketAddrV4,
            client: SocketAddrV4,
        ) -> io::Result<bool> {
            let rows = tcp_rows(2, 6)?;
            Ok(rows.chunks_exact(6).any(|row| {
                row[0] == 5
                    && Ipv4Addr::from(row[1].to_ne_bytes()) == *server.ip()
                    && port_value(row[2]) == server.port()
                    && Ipv4Addr::from(row[3].to_ne_bytes()) == *client.ip()
                    && port_value(row[4]) == client.port()
                    && row[5] == self.pid
            }) && self.alive())
        }
    }

    fn port_value(network: u32) -> u16 {
        u16::from_be(network as u16)
    }

    type Listener = (u32, std::net::IpAddr, u16, bool);

    pub(super) fn job_listeners(members: &[u32]) -> io::Result<Vec<Listener>> {
        use std::net::{IpAddr, Ipv6Addr};
        let mut endpoints = Vec::new();
        for row in tcp_rows(2, 6)?.chunks_exact(6) {
            if row[0] == 2 && members.contains(&row[5]) {
                endpoints.push((
                    row[5],
                    IpAddr::V4(Ipv4Addr::from(row[1].to_ne_bytes())),
                    port_value(row[2]),
                    false,
                ));
            }
        }
        for row in tcp_rows(23, 14)?.chunks_exact(14) {
            if row[12] == 2 && members.contains(&row[13]) {
                endpoints.push((row[13], IpAddr::V6(v6(row)), port_value(row[5]), false));
            }
        }
        for row in endpoint_rows(2, 3, true)?.chunks_exact(3) {
            if members.contains(&row[2]) {
                endpoints.push((
                    row[2],
                    IpAddr::V4(Ipv4Addr::from(row[0].to_ne_bytes())),
                    port_value(row[1]),
                    true,
                ));
            }
        }
        for row in endpoint_rows(23, 7, true)?.chunks_exact(7) {
            if members.contains(&row[6]) {
                endpoints.push((row[6], IpAddr::V6(v6(row)), port_value(row[5]), true));
            }
        }
        fn v6(row: &[u32]) -> Ipv6Addr {
            let mut address = [0; 16];
            for (chunk, word) in address.chunks_exact_mut(4).zip(row) {
                chunk.copy_from_slice(&word.to_ne_bytes());
            }
            Ipv6Addr::from(address)
        }
        Ok(endpoints)
    }

    fn tcp_rows(family: u32, width: usize) -> io::Result<Vec<u32>> {
        endpoint_rows(family, width, false)
    }

    fn endpoint_rows(family: u32, width: usize, udp: bool) -> io::Result<Vec<u32>> {
        let mut size = 0u32;
        for _ in 0..5 {
            let mut table = vec![0u32; (size as usize).div_ceil(4)];
            let buffer = if table.is_empty() {
                std::ptr::null_mut()
            } else {
                table.as_mut_ptr().cast()
            };
            // SAFETY: the DWORD buffer is aligned and at least size bytes long.
            let status = unsafe {
                if udp {
                    GetExtendedUdpTable(buffer, &mut size, 0, family, 1, 0)
                } else {
                    GetExtendedTcpTable(buffer, &mut size, 0, family, 5, 0)
                }
            };
            match status {
                0 => return checked_endpoint_rows(table, size as usize, width),
                122 if size <= 64 * 1024 * 1024 => continue,
                _ => return Err(io::Error::from_raw_os_error(status as i32)),
            }
        }
        Err(io::Error::other("endpoint owner table changed repeatedly"))
    }

    fn checked_endpoint_rows(
        mut table: Vec<u32>,
        bytes: usize,
        width: usize,
    ) -> io::Result<Vec<u32>> {
        const WORD: usize = std::mem::size_of::<u32>();
        let words = bytes / WORD;
        if !bytes.is_multiple_of(WORD) || words > table.len() || width == 0 {
            return Err(io::Error::other("invalid endpoint owner table length"));
        }
        let count = *table
            .first()
            .ok_or_else(|| io::Error::other("missing endpoint table header"))?
            as usize;
        if words == 0 || count > (words - 1) / width {
            return Err(io::Error::other("incomplete endpoint owner table"));
        }
        table.truncate(1 + count * width);
        table.remove(0);
        Ok(table)
    }

    #[cfg(test)]
    #[test]
    fn endpoint_table_requires_complete_returned_rows() {
        assert!(checked_endpoint_rows(vec![], 0, 3).is_err());
        assert!(checked_endpoint_rows(vec![0], 0, 3).is_err());
        assert!(checked_endpoint_rows(vec![0], 8, 3).is_err());
        assert!(checked_endpoint_rows(vec![0, 0], 5, 3).is_err());
        assert!(checked_endpoint_rows(vec![1, 0], 8, 0).is_err());
        assert!(checked_endpoint_rows(vec![1, 0, 0, 1], 12, 3).is_err());
        assert_eq!(
            checked_endpoint_rows(vec![0], 4, 3).unwrap(),
            Vec::<u32>::new()
        );
        assert_eq!(
            checked_endpoint_rows(vec![1, 0, 0, 23], 16, 3).unwrap(),
            [0, 0, 23]
        );
    }

    pub(super) fn resume_initial_thread(pid: u32) -> io::Result<()> {
        // SAFETY: use an owned, read-only snapshot and a correctly sized record.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(4, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut row: ThreadEntry = mem::zeroed();
            row.size = mem::size_of::<ThreadEntry>() as u32;
            let mut found = None;
            let mut more = Thread32First(snapshot.as_raw_handle(), &mut row);
            while more != 0 {
                if row.owner == pid && found.replace(row.id).is_some() {
                    return Err(io::Error::other("suspended child has multiple threads"));
                }
                row.size = mem::size_of::<ThreadEntry>() as u32;
                more = Thread32Next(snapshot.as_raw_handle(), &mut row);
            }
            if io::Error::last_os_error().raw_os_error() != Some(18) {
                return Err(io::Error::last_os_error());
            }
            let tid = found.ok_or_else(|| io::Error::other("suspended child has no thread"))?;
            let thread = OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                tid,
            );
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            let thread = OwnedHandle::from_raw_handle(thread);
            if GetProcessIdOfThread(thread.as_raw_handle()) != pid
                || ResumeThread(thread.as_raw_handle()) != 1
            {
                return Err(io::Error::other(
                    "cannot resume the verified initial thread",
                ));
            }
            Ok(())
        }
    }
}

struct SandboxSpawnError {
    reason: String,
    unverified_cleanup: Option<String>,
}

impl From<String> for SandboxSpawnError {
    fn from(reason: String) -> Self {
        Self {
            reason,
            unverified_cleanup: None,
        }
    }
}

pub(crate) struct SandboxDaemon {
    child: Child,
    #[cfg(windows)]
    identity: std::sync::Arc<process_owner::Identity>,
    job: WinJobObject,
    _image_pins: Vec<std::fs::File>,
    shutdown_verified: bool,
}

impl SandboxDaemon {
    fn spawn(
        command: &mut Command,
        policy: &SandboxPolicy,
        executable: &std::path::Path,
        data: &std::path::Path,
        data_flag: &str,
    ) -> Result<Self, SandboxSpawnError> {
        policy.require_runtime_admission()?;
        #[cfg(not(windows))]
        {
            let _ = (command, policy, executable, data, data_flag);
            Err(
                "SANDBOX_VIOLATION: tracked sandbox children require Windows"
                    .to_string()
                    .into(),
            )
        }
        #[cfg(windows)]
        {
            let args: Vec<_> = command.get_args().collect();
            let matches: Vec<_> = args
                .windows(2)
                .filter(|pair| pair[0] == data_flag)
                .collect();
            if command.get_program() != executable.as_os_str()
                || command.get_current_dir() != Some(data)
                || matches.len() != 1
                || matches[0][1] != data.as_os_str()
            {
                return Err(
                    "SANDBOX_VIOLATION: child data directory could not be established"
                        .to_string()
                        .into(),
                );
            }
            policy.verify_runtime_directory(data)?;
            let pins = policy.pin_sandbox_binary(executable)?;
            let expected = SandboxPolicy::opened_sandbox_image(&pins)?;
            let job = WinJobObject::new()?;
            // The child cannot start listeners or descendants before Job assignment and image verification.
            command.env_clear();
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", system_root);
            }
            command
                .env("TEMP", data)
                .env("TMP", data)
                .env("TMPDIR", data)
                .env("USERPROFILE", data)
                .env("HOME", data)
                .creation_flags(
                    CREATE_NO_WINDOW | windows_sys::Win32::System::Threading::CREATE_SUSPENDED,
                );
            let mut child = command.spawn().map_err(|error| error.to_string())?;
            let started = (|| {
                job.assign_child(&child)?;
                let identity = process_owner::Identity::record(&child, &expected)
                    .map_err(|e| e.to_string())?;
                process_owner::resume_initial_thread(child.id()).map_err(|e| e.to_string())?;
                Ok::<_, String>(identity)
            })();
            match started {
                Ok(identity) => Ok(Self {
                    child,
                    identity: std::sync::Arc::new(identity),
                    job,
                    _image_pins: pins,
                    shutdown_verified: false,
                }),
                Err(error) => Err(SandboxSpawnError {
                    reason: format!("SANDBOX_PROCESS_REJECTED: {error}"),
                    unverified_cleanup: stop_sandbox_job(&job, &mut child).err(),
                }),
            }
        }
    }

    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn listening(&self, port: u16) -> Result<bool, String> {
        crate::paths::validate_sandbox_port("owned listener", port, false)?;
        #[cfg(windows)]
        {
            self.identity
                .listening(port)
                .map_err(|e| format!("SANDBOX_LISTENER_UNVERIFIED: {e}"))
        }
        #[cfg(not(windows))]
        {
            Err("SANDBOX_LISTENER_UNVERIFIED: platform unsupported".to_string())
        }
    }

    pub(crate) async fn wait_for_listener(&self, port: u16) -> Result<(), String> {
        for _ in 0..100 {
            if self.listening(port)? {
                return Ok(());
            }
            #[cfg(windows)]
            if !self.identity.alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        Err("SANDBOX_LISTENER_UNVERIFIED: owned listener did not become ready".to_string())
    }

    pub(crate) fn stop(mut self) -> Result<(), String> {
        #[cfg(windows)]
        {
            stop_sandbox_job(&self.job, &mut self.child)?;
            self.shutdown_verified = true;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = &self.job;
            stop_owned_child(&mut self.child).map_err(|e| format!("SANDBOX_CHILD_CLEANUP: {e}"))?;
            self.shutdown_verified = true;
            Ok(())
        }
    }

    fn verify_job_listeners(&self, port: u16) -> Result<(), String> {
        #[cfg(windows)]
        {
            let mut before = self
                .job
                .process_ids()
                .map_err(|error| format!("SANDBOX_JOB_ENUMERATION: {error}"))?;
            let listeners = process_owner::job_listeners(&before)
                .map_err(|error| format!("SANDBOX_LISTENER_ENUMERATION: {error}"))?;
            let mut after = self
                .job
                .process_ids()
                .map_err(|error| format!("SANDBOX_JOB_ENUMERATION: {error}"))?;
            before.sort_unstable();
            after.sort_unstable();
            if before != after
                || !self.listening(port)?
                || listeners.as_slice()
                    != [(
                        self.child.id(),
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                        port,
                        false,
                    )]
            {
                return Err(
                    "SANDBOX_LISTENER_UNVERIFIED: Job has missing or unexpected TCP/UDP listeners"
                        .to_string(),
                );
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = port;
            Err("SANDBOX_LISTENER_UNVERIFIED: Windows Job inventory unavailable".to_string())
        }
    }
}

impl Drop for SandboxDaemon {
    fn drop(&mut self) {
        if self.shutdown_verified {
            return;
        }
        #[cfg(windows)]
        if let Err(error) = self.job.terminate_all() {
            log::error!("Unconfirmed WP-00A Job termination: {error}");
        }
        if let Err(error) = stop_owned_child(&mut self.child) {
            log::error!("Unconfirmed WP-00A child cleanup: {error}");
        }
    }
}

#[cfg(windows)]
fn stop_sandbox_job(job: &WinJobObject, child: &mut Child) -> Result<(), String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let members = job.process_ids();
    let terminated = job.terminate_all();
    // A failed Job assignment can leave the suspended root outside the Job.
    // Always clean up the exact root handle and keep either failure visible.
    let exited = stop_owned_child(child);
    if terminated.is_err() || exited.is_err() {
        return Err(format!(
            "SANDBOX_CHILD_CLEANUP: Job {terminated:?}, root {exited:?}"
        ));
    }
    let mut members = members.map_err(|error| format!("SANDBOX_JOB_ENUMERATION: {error}"))?;
    members.push(child.id());
    loop {
        let active = job
            .process_ids()
            .map_err(|error| format!("SANDBOX_JOB_ENUMERATION: {error}"))?;
        members.extend_from_slice(&active);
        members.sort_unstable();
        members.dedup();
        if active.is_empty()
            && process_owner::job_listeners(&members)
                .map_err(|error| format!("SANDBOX_LISTENER_ENUMERATION: {error}"))?
                .is_empty()
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(
                "SANDBOX_CHILD_CLEANUP: Job members or listeners did not disappear".to_string(),
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop_owned_child(child: &mut Child) -> std::io::Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    if let Err(error) = child.kill() {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        return Err(error);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while child.try_wait()?.is_none() {
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::other("owned child exit timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

pub(crate) struct SandboxRelay {
    port: u16,
    client: reqwest::Client,
    accept_task: tokio::task::JoinHandle<()>,
}

impl SandboxRelay {
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn start(child: &SandboxDaemon, port: u16, policy: &SandboxPolicy) -> Result<Self, String> {
        policy.require_runtime_admission()?;
        if !child.listening(port)? {
            return Err(
                "SANDBOX_LISTENER_UNVERIFIED: relay target has no owned listener".to_string(),
            );
        }
        #[cfg(not(windows))]
        {
            Err("SANDBOX_LISTENER_UNVERIFIED: platform unsupported".to_string())
        }
        #[cfg(windows)]
        {
            struct LoopbackOnly {
                // Client clones retain the exclusive listener after shutdown, preventing port reuse.
                _lease: TcpListener,
            }
            impl reqwest::dns::Resolve for LoopbackOnly {
                fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
                    Box::pin(async { Err(std::io::Error::other("sandbox DNS is disabled").into()) })
                }
            }

            let identity = child.identity.clone();
            let (listener, relay_port) = policy.bind_loopback_listener("owned TCP relay", 0)?;
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            let lease = listener.try_clone().map_err(|e| e.to_string())?;
            let listener =
                tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
            let client = reqwest::Client::builder()
                .no_proxy()
                .dns_resolver(std::sync::Arc::new(LoopbackOnly { _lease: lease }))
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(12))
                .build()
                .map_err(|e| e.to_string())?;
            let accept_task = tokio::spawn(async move {
                use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
                let upstream = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _ = connections.join_next(), if !connections.is_empty() => {}
                        accepted = listener.accept() => {
                            let Ok((mut downstream, _)) = accepted else { break; };
                            let owner = identity.clone();
                            connections.spawn(async move {
                                if !matches!(owner.listening(upstream.port()), Ok(true)) { return; }
                                let Ok(Ok(mut socket)) = tokio::time::timeout(
                                    Duration::from_secs(2), tokio::net::TcpStream::connect(upstream)
                                ).await else { return; };
                                let Ok(SocketAddr::V4(client_side)) = socket.local_addr() else { return; };
                                // Match the exact established server connection before sending any bytes.
                                if matches!(owner.owns_connection(upstream, client_side), Ok(true)) {
                                    let _ = tokio::io::copy_bidirectional(&mut downstream, &mut socket).await;
                                }
                            });
                        }
                    }
                }
            });
            Ok(Self {
                port: relay_port,
                client,
                accept_task,
            })
        }
    }
}

impl Drop for SandboxRelay {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

fn sandbox_storage_count(status: reqwest::StatusCode, body: &Value) -> Result<usize, String> {
    if status != reqwest::StatusCode::OK || body.get("code").and_then(Value::as_i64) != Some(200) {
        return Err(format!(
            "SANDBOX_AUTH_FAILED: storage request was not authorized (HTTP {status})"
        ));
    }
    body.pointer("/data/content")
        .and_then(Value::as_array)
        .map(Vec::len)
        .ok_or_else(|| {
            "SANDBOX_AUTH_FAILED: storage response did not contain a result list".to_string()
        })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineRunState {
    Starting,
    Running,
    Stopped,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStatusSnapshot {
    pub state: EngineRunState,
    pub pid: Option<u32>,
    pub port: u16,
    pub base_url: String,
    pub app_version: String,
    pub version: String,
    pub binary_path: String,
    pub data_dir: String,
    pub bin_dir: String,
    pub temp_dir: String,
    pub webview_dir: String,
    pub job_object_bound: bool,
    pub zero_appdata_compliant: bool,
    pub admin_authenticated: bool,
    pub mounted_storages_count: usize,
    pub proxy: ResolvedProxy,
    pub google_drive: GoogleDriveProbeStatus,
    pub standby_drives: Vec<String>,
    pub ink_color: String,
    pub theme_mode: String,
    pub frontend_sync_prefs: std::collections::BTreeMap<String, String>,
    pub close_to_tray: bool,
    pub keep_alive_background: bool,
    pub preferences: UserPreferencesDto,
    pub last_error: Option<String>,
}

pub struct OpenListManager {
    pub paths: AppPaths,
    pub config: CloudGlassConfig,
    sandbox_policy: SandboxPolicy,
    job_object: Option<WinJobObject>,
    child: Option<Child>,
    sandbox_child: Option<SandboxDaemon>,
    sandbox_relay: Option<SandboxRelay>,
    sandbox_cleanup_error: Option<String>,
    external_daemon_alive: bool,
    active_port: u16,
    version: String,
    job_bound: bool,
    admin_token: Option<String>,
    mounted_storages_count: usize,
    pub applied_proxy_url: Option<String>,
    pub resolved_proxy: ResolvedProxy,
    pub gdrive_status: GoogleDriveProbeStatus,
    last_error: Option<String>,
    local_http: reqwest::Client,
}

impl OpenListManager {
    pub fn new(paths: AppPaths, config: CloudGlassConfig, resolved_proxy: ResolvedProxy) -> Self {
        Self::new_with_policy(
            paths,
            config,
            resolved_proxy,
            SandboxPolicy::current_or_disabled(),
        )
    }

    pub fn new_with_policy(
        paths: AppPaths,
        config: CloudGlassConfig,
        resolved_proxy: ResolvedProxy,
        sandbox_policy: SandboxPolicy,
    ) -> Self {
        let job_object = if sandbox_policy.is_enabled() {
            None // Each sandbox child has its own lifecycle-bound Job.
        } else {
            match WinJobObject::new() {
                Ok(j) => Some(j),
                Err(e) => {
                    log::error!("初始化 Win32 Job Object 失败: {e}");
                    None
                }
            }
        };

        let local_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()
            .unwrap_or_default();

        let active_port = match &sandbox_policy {
            SandboxPolicy::Enabled(_) => 0,
            SandboxPolicy::Disabled => config.preferred_port,
        };

        Self {
            paths,
            config,
            sandbox_policy,
            job_object,
            child: None,
            sandbox_child: None,
            sandbox_relay: None,
            sandbox_cleanup_error: None,
            external_daemon_alive: false,
            active_port,
            version: "v4.2.9-lite".to_string(),
            job_bound: false,
            admin_token: None,
            mounted_storages_count: 0,
            applied_proxy_url: None,
            resolved_proxy,
            gdrive_status: GoogleDriveProbeStatus::default(),
            last_error: None,
            local_http,
        }
    }

    /// 查找空闲本地端口（优先 `preferred_port` 5244，若被外部程序占用则自动顺延 5245..=5299）
    fn select_available_port(preferred: u16) -> u16 {
        if TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
            return preferred;
        }
        for port in 5245..=5299 {
            if TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
        preferred
    }

    /// 根据 [`SandboxPolicy`] 选择 OpenList 监听端口：
    /// - 沙盒模式：仅允许 `>= 15000` 非保留端口或 `0` 动态分配 `127.0.0.1` 端口，
    ///   **彻底禁用 `5245..=5299` 回退循环**；主端口被占满时直接报错中止。
    /// - 非沙盒模式：保持原有 `select_available_port` 行为不变。
    pub fn select_port_for_policy(preferred: u16, policy: &SandboxPolicy) -> Result<u16, String> {
        if let Some(sb) = policy.config() {
            let (listener, port) =
                policy.bind_loopback_listener("PURECLOUD_SANDBOX_OPENLIST_PORT", sb.openlist_port)?;
            drop(listener);
            return Ok(port);
        }
        Ok(Self::select_available_port(preferred))
    }

    pub fn active_port(&self) -> u16 {
        self.active_port
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.sandbox_child
            .as_ref()
            .map(SandboxDaemon::id)
            .or_else(|| self.child.as_ref().map(Child::id))
    }

    /// 调用 `openlist admin token --data <dir>` 提取永久管理 API Token (`openlist-...`)
    fn fetch_admin_token_via_cli(&self, bin_path: &PathBuf) -> Result<String, String> {
        let mut cmd = Command::new(bin_path);
        cmd.args([
            "admin",
            "token",
            "--data",
            &self.paths.data_dir.to_string_lossy(),
        ])
        .current_dir(&self.paths.data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let output = cmd
            .output()
            .map_err(|e| format!("执行 openlist admin token 失败: {e}"))?;

        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        for line in combined.lines() {
            if let Some(rest) = line.split("Admin token:").nth(1) {
                let token = rest.trim();
                if !token.is_empty() {
                    return Ok(token.to_string());
                }
            }
        }

        Err(format!("未能从 CLI 输出解析到 Admin token: {combined}"))
    }

    /// 确保 OpenList 数据目录与 `config.json` 安全参数（本地回环 127.0.0.1、端口与临时目录）就绪
    fn prepare_data_and_config(&self, _bin_path: &PathBuf, port: u16) -> Result<(), String> {
        std::fs::create_dir_all(&self.paths.data_dir)
            .map_err(|e| format!("创建数据目录失败: {e}"))?;
        std::fs::create_dir_all(&self.paths.temp_dir)
            .map_err(|e| format!("创建临时缓冲目录失败: {e}"))?;

        let ol_config_path = self.paths.data_dir.join("config.json");
        let mut root: Value = if ol_config_path.exists() {
            let content = std::fs::read_to_string(&ol_config_path)
                .map_err(|e| format!("读取 OpenList config.json 失败: {e}"))?;
            serde_json::from_str(&content).unwrap_or_else(|_| json!({}))
        } else {
            json!({})
        };

        if let Some(obj) = root.as_object_mut() {
            obj.insert(
                "temp_dir".to_string(),
                json!(self.paths.temp_dir.to_string_lossy().to_string()),
            );
            obj.insert(
                "bleve_dir".to_string(),
                json!(self.paths.data_dir.join("bleve").to_string_lossy().to_string()),
            );

            if let Some(db_obj) = obj.get_mut("database").and_then(|v| v.as_object_mut()) {
                let db_type = db_obj
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("sqlite3");
                if db_type.eq_ignore_ascii_case("sqlite3") || db_type.is_empty() {
                    db_obj.insert(
                        "db_file".to_string(),
                        json!(self.paths.data_dir.join("data.db").to_string_lossy().to_string()),
                    );
                }
            }

            if let Some(log_obj) = obj.get_mut("log").and_then(|v| v.as_object_mut()) {
                log_obj.insert(
                    "name".to_string(),
                    json!(
                        self.paths
                            .data_dir
                            .join("log")
                            .join("log.log")
                            .to_string_lossy()
                            .to_string()
                    ),
                );
            }

            #[cfg(target_os = "android")]
            let listen_addr = "127.0.0.1".to_string();
            #[cfg(not(target_os = "android"))]
            let listen_addr = if self.sandbox_policy.is_enabled() {
                // 沙盒模式下强制锁定回环地址 127.0.0.1，忽略 allow_remote_access 配置
                "127.0.0.1".to_string()
            } else if self.config.desktop_tailscale_share.allow_remote_access {
                let pref = self
                    .config
                    .desktop_tailscale_share
                    .preferred_listen_ip
                    .trim();
                if !pref.is_empty() && pref.parse::<std::net::IpAddr>().is_ok() {
                    pref.to_string()
                } else {
                    "0.0.0.0".to_string()
                }
            } else {
                "127.0.0.1".to_string()
            };

            let scheme = obj.entry("scheme").or_insert_with(|| json!({}));
            if let Some(scheme_obj) = scheme.as_object_mut() {
                scheme_obj.insert("address".to_string(), json!(listen_addr));
                scheme_obj.insert("http_port".to_string(), json!(port));
            }
        }

        let updated = serde_json::to_string_pretty(&root)
            .map_err(|e| format!("序列化 OpenList config.json 失败: {e}"))?;
        std::fs::write(&ol_config_path, updated)
            .map_err(|e| format!("写入 OpenList config.json 失败: {e}"))?;

        Ok(())
    }

    fn require_openlist_native_storage(&self) -> Result<(), String> {
        self.sandbox_policy.require_runtime_admission()?;
        // OpenList opens config.json, SQLite, WAL/SHM and logs by pathname and
        // does not accept a validated Rust file handle. Directory preflight does
        // not authorize those later opens or prove their OS access boundary.
        Err("SANDBOX_NATIVE_STORAGE_UNVERIFIED: OpenList requires an independently confined data directory".to_string())
    }

    async fn start_sandbox(&mut self) -> Result<(), String> {
        self.require_openlist_native_storage()?;
        self.sandbox_policy.verify_paths(&self.paths)?;
        let executable = self
            .paths
            .find_openlist_binary_with_policy(&self.sandbox_policy)
            .ok_or("SANDBOX_BINARY_MISSING: approved OpenList executable is missing")?;
        let port = Self::select_port_for_policy(self.config.preferred_port, &self.sandbox_policy)?;

        let mut command = Command::new(&executable);
        command
            .arg("server")
            .arg("--data")
            .arg(&self.paths.data_dir)
            .current_dir(&self.paths.data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match SandboxDaemon::spawn(
            &mut command,
            &self.sandbox_policy,
            &executable,
            &self.paths.data_dir,
            "--data",
        ) {
            Ok(child) => self.sandbox_child = Some(child),
            Err(error) => {
                self.sandbox_cleanup_error = error.unverified_cleanup;
                return Err(error.reason);
            }
        }
        let child = self.sandbox_child.as_ref().ok_or("SANDBOX_CHILD_MISSING")?;
        child.wait_for_listener(port).await?;
        child.verify_job_listeners(port)?;
        let relay = SandboxRelay::start(child, port, &self.sandbox_policy)?;
        self.sandbox_relay = Some(relay);
        self.active_port = port;
        self.job_bound = true;

        if !self.wait_for_http_ready(port, 45).await {
            return Err(
                "SANDBOX_LISTENER_UNVERIFIED: owned OpenList did not return valid settings"
                    .to_string(),
            );
        }
        self.ensure_authenticated(None).await?;
        Ok(())
    }

    pub(crate) fn stop_sandbox(&mut self) -> Result<(), String> {
        self.active_port = 0;
        self.external_daemon_alive = false;
        self.job_bound = false;
        self.admin_token = None;
        self.mounted_storages_count = 0;
        self.applied_proxy_url = None;
        self.sandbox_relay = None;
        if let Some(child) = self.sandbox_child.take() {
            if let Err(error) = child.stop() {
                // A later call with no child handle cannot clear an unverified cleanup.
                self.sandbox_cleanup_error = Some(error);
            }
        }
        match &self.sandbox_cleanup_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    pub(crate) fn stop_after_service_error(&mut self, error: String) -> String {
        let error = match self.stop_sandbox() {
            Err(cleanup) if cleanup != error && !error.ends_with(cleanup.as_str()) => {
                format!("{error}. {cleanup}")
            }
            _ => error,
        };
        self.last_error = Some(error.clone());
        error
    }

    /// 启动（或重启）OpenList 守护子进程
    pub async fn start_or_restart(&mut self) -> Result<(), String> {
        if self.sandbox_policy.is_enabled() {
            if let Err(error) = self.stop_sandbox() {
                self.last_error = Some(error.clone());
                return Err(error);
            }
            self.last_error = None;
            if let Err(error) = self.start_sandbox().await {
                return Err(self.stop_after_service_error(error));
            }
            return Ok(());
        }
        self.stop();

        #[cfg(target_os = "android")]
        if !self.sandbox_policy.is_enabled() {
            // Android 端内核优先由 OpenListForegroundService 启动并监听本地 5244（留足首次 SQLite 初始化时间）
            if self.wait_for_http_ready(self.config.preferred_port, 35).await {
                self.active_port = self.config.preferred_port;
                self.external_daemon_alive = true;
                self.applied_proxy_url = self.resolved_proxy.effective_proxy.clone();
                self.last_error = None;
                let _ = self.authenticate_admin().await;
                return Ok(());
            }
        }

        let bin_path = match self
            .paths
            .find_openlist_binary_with_policy(&self.sandbox_policy)
        {
            Some(p) => p,
            None => {
                let err = if self.sandbox_policy.is_enabled() {
                    "SANDBOX_BINARY_MISSING: 沙盒 bin_dir 中未找到 openlist.exe（已禁用正式目录回退扫描）".to_string()
                } else {
                    "未找到 OpenList 内核文件，请运行 scripts/build-openlist-slim.ps1 -Deploy".to_string()
                };
                self.last_error = Some(err.clone());
                return Err(err);
            }
        };

        let port = match Self::select_port_for_policy(self.config.preferred_port, &self.sandbox_policy) {
            Ok(p) => p,
            Err(e) => {
                self.last_error = Some(e.clone());
                return Err(e);
            }
        };
        self.active_port = port;

        if let Err(e) = self.prepare_data_and_config(&bin_path, port) {
            self.last_error = Some(e.clone());
            return Err(e);
        }

        let data_dir = self.paths.data_dir.clone();
        let db_check = tokio::task::spawn_blocking(move || {
            crate::db_guard::heal_db_before_openlist_spawn(&data_dir)
        })
        .await
        .map_err(|err| format!("检查挂载数据库失败: {err}"))?;
        if let crate::db_guard::DbHealOutcome::Deferred(reason) = db_check {
            let err = format!("挂载数据库暂不可启动: {reason}");
            self.last_error = Some(err.clone());
            return Err(err);
        }

        // 拉起内核前根据当前 VPN/Google 可达性对 SQLite 执行无损待机保护或自动恢复，彻底杜绝无 VPN 时 GoogleDrive 卡死 30s 阻塞阿里/夸克
        crate::vpn_guard::prepare_sqlite_before_openlist_spawn(
            &self.paths.data_dir,
            self.gdrive_status.reachable,
        );

        let mut cmd = Command::new(&bin_path);
        cmd.args([
            "server",
            "--data",
            &self.paths.data_dir.to_string_lossy(),
        ])
        .current_dir(&self.paths.data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        // 注入代理与强制国内网盘直连分流环境变量
        if let Some(ref px) = self.resolved_proxy.effective_proxy {
            cmd.env("HTTP_PROXY", px)
                .env("HTTPS_PROXY", px)
                .env("http_proxy", px)
                .env("https_proxy", px);
        } else {
            cmd.env_remove("HTTP_PROXY")
                .env_remove("HTTPS_PROXY")
                .env_remove("http_proxy")
                .env_remove("https_proxy");
        }
        cmd.env("NO_PROXY", &self.resolved_proxy.no_proxy)
            .env("no_proxy", &self.resolved_proxy.no_proxy)
            .env("TEMP", &self.paths.temp_dir)
            .env("TMP", &self.paths.temp_dir)
            .env("TMPDIR", &self.paths.temp_dir)
            .env_remove("WEBVIEW2_USER_DATA_FOLDER");

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("拉起 OpenList 守护进程失败: {e}"))?;

        let mut bound = false;
        if let Some(ref job) = self.job_object {
            match job.assign_child(&child) {
                Ok(()) => {
                    bound = WinJobObject::is_supported();
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let msg = format!("绑定 Win32 Job Object 失败: {err}");
                    self.last_error = Some(msg.clone());
                    return Err(msg);
                }
            }
        }

        self.applied_proxy_url = self.resolved_proxy.effective_proxy.clone();
        self.job_bound = bound;
        self.child = Some(child);
        self.last_error = None;

        // 等待本地 HTTP 服务就绪（自动完成首次 SQLite 建表与静态 Admin Token 生成）
        if !self.wait_for_http_ready(port, 45).await {
            let err = format!("OpenList 启动后未能在 127.0.0.1:{port} 响应 HTTP 就绪探针");
            self.last_error = Some(err.clone());
            return Err(err);
        }

        // 自动校验并缓存 Admin Token
        if let Err(err) = self.ensure_authenticated(Some(&bin_path)).await {
            self.last_error = Some(err.clone());
            return Err(err);
        }

        Ok(())
    }

    async fn wait_for_http_ready(&mut self, port: u16, max_attempts: usize) -> bool {
        let root = if self.sandbox_policy.is_enabled() {
            if self.sandbox_relay.is_none() {
                return false;
            }
            self.base_url()
        } else {
            format!("http://127.0.0.1:{port}")
        };
        let url = format!("{root}/api/public/settings");
        let Ok(http) = self.active_http() else {
            return false;
        };
        let http = http.clone();
        for _ in 0..max_attempts {
            if let Ok(resp) = http.get(&url).send().await {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        if let Some(ver) = body
                            .pointer("/data/version")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            self.version = ver.to_string();
                            return true;
                        }
                    }
                    if !self.sandbox_policy.is_enabled() {
                        return true;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
        false
    }

    pub async fn authenticate_admin(&mut self) -> Result<String, String> {
        self.sandbox_policy.require_runtime_admission()?;
        let bin_opt = self
            .paths
            .find_openlist_binary_with_policy(&self.sandbox_policy);
        self.ensure_authenticated(bin_opt.as_ref()).await
    }

    async fn ensure_authenticated(&mut self, bin_path: Option<&PathBuf>) -> Result<String, String> {
        if self.sandbox_policy.is_enabled() && !self.check_process_alive() {
            return Err(
                "SANDBOX_LISTENER_UNVERIFIED: OpenList is unavailable for authentication"
                    .to_string(),
            );
        }
        let base_url = self.base_url();
        let http = self.active_http()?.clone();
        // 1. 检查 OpenList v4 是否处于首次未初始化状态 (/api/public/init_status)
        let init_status_url = format!("{base_url}/api/public/init_status");
        if let Ok(resp) = http.get(&init_status_url).send().await {
            if let Ok(body) = resp.json::<Value>().await {
                let initialized = body
                    .pointer("/data/initialized")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                if !initialized {
                    let setup_url = format!("{base_url}/api/public/init/setup");
                    let setup_resp = http
                        .post(&setup_url)
                        .json(&json!({
                            "username": "admin",
                            "password": self.config.openlist_admin_password
                        }))
                        .send()
                        .await
                        .map_err(|e| format!("请求 /api/public/init/setup 失败: {e}"))?;
                    let setup_body: Value = setup_resp
                        .json()
                        .await
                        .map_err(|e| format!("解析首次初始化响应失败: {e}"))?;
                    let code = setup_body
                        .get("code")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(500);
                    if code != 200 {
                        let msg = setup_body
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("未知错误");
                        return Err(format!("首次自动初始化管理员失败 ({code}): {msg}"));
                    }
                }
            }
        }

        // 2. 若本地配置已有缓存 Token，先直接调用 /api/admin/storage/list 快速验证
        if !self.config.cached_admin_token.trim().is_empty() {
            let candidate = self.config.cached_admin_token.trim().to_string();
            if let Ok(count) = self.verify_token_with_storage_list(&candidate).await {
                self.admin_token = Some(candidate.clone());
                self.mounted_storages_count = count;
                if count > 0 {
                    let _ = crate::db_guard::backup_healthy_db(&self.paths.data_dir);
                }
                return Ok(candidate);
            }
        }

        // 3. 标准 HTTP 登录获取 JWT Token (/api/auth/login)
        let login_url = format!("{base_url}/api/auth/login");
        if let Ok(resp) = http
            .post(&login_url)
            .json(&json!({
                "username": "admin",
                "password": self.config.openlist_admin_password
            }))
            .send()
            .await
        {
            if let Ok(body) = resp.json::<Value>().await {
                if body.get("code").and_then(|v| v.as_i64()) == Some(200) {
                    if let Some(jwt) = body.pointer("/data/token").and_then(|v| v.as_str()) {
                        let jwt_str = jwt.to_string();
                        if let Ok(count) = self.verify_token_with_storage_list(&jwt_str).await {
                            self.config.cached_admin_token = jwt_str.clone();
                            if !self.sandbox_policy.is_enabled() {
                                let _ = self.config.save(&self.paths.config_file);
                            }
                            self.admin_token = Some(jwt_str.clone());
                            self.mounted_storages_count = count;
                            if count > 0 {
                                let _ = crate::db_guard::backup_healthy_db(&self.paths.data_dir);
                            }
                            return Ok(jwt_str);
                        }
                    }
                }
            }
        }

        if self.sandbox_policy.is_enabled() {
            return Err(
                "SANDBOX_AUTH_FAILED: the owned OpenList rejected authentication".to_string(),
            );
        }
        // 4. 兜底：若用户曾使用自定义密码初始化，通过 `openlist admin token` 获取静态管理令牌
        let Some(bin) = bin_path else {
            return Err("无法通过 HTTP 登录 OpenList 管理端，且未找到本地内核二进制路径".to_string());
        };
        let fresh_token = self.fetch_admin_token_via_cli(bin)?;
        let count = self.verify_token_with_storage_list(&fresh_token).await?;

        self.config.cached_admin_token = fresh_token.clone();
        let _ = self.config.save(&self.paths.config_file);
        self.admin_token = Some(fresh_token.clone());
        self.mounted_storages_count = count;
        if count > 0 {
            let _ = crate::db_guard::backup_healthy_db(&self.paths.data_dir);
        }
        Ok(fresh_token)
    }

    async fn verify_token_with_storage_list(&self, token: &str) -> Result<usize, String> {
        if self.sandbox_policy.is_enabled() && self.sandbox_relay.is_none() {
            return Err(
                "SANDBOX_LISTENER_UNVERIFIED: no authenticated OpenList channel".to_string(),
            );
        }
        let url = format!("{}/api/admin/storage/list", self.base_url());
        let resp = self
            .active_http()?
            .get(&url)
            .header("Authorization", token)
            .send()
            .await
            .map_err(|e| format!("请求 /api/admin/storage/list 失败: {e}"))?;

        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析存储列表 JSON 失败: {e}"))?;

        if self.sandbox_policy.is_enabled() {
            return sandbox_storage_count(status, &body);
        }
        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code != 200 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("未知错误");
            return Err(format!("管理 Token 校验未通过 ({code}): {msg}"));
        }

        Ok(body
            .pointer("/data/content")
            .and_then(Value::as_array)
            .map_or(0, Vec::len))
    }

    pub async fn refresh_storage_summary(&mut self) -> Result<usize, String> {
        let token = match &self.admin_token {
            Some(t) => t.clone(),
            None => self.authenticate_admin().await?,
        };
        let count = self.verify_token_with_storage_list(&token).await?;
        self.mounted_storages_count = count;
        if count > 0 {
            let _ = crate::db_guard::backup_healthy_db(&self.paths.data_dir);
        }
        Ok(count)
    }

    /// 检查子进程是否存活（兼容 Windows 受控子进程与 Android ForegroundService 守护进程）
    pub fn check_process_alive(&mut self) -> bool {
        if self.sandbox_policy.is_enabled() {
            let Some(child) = &self.sandbox_child else {
                return false;
            };
            let proof = if self.sandbox_relay.is_some() {
                child.verify_job_listeners(self.active_port)
            } else {
                Err("SANDBOX_LISTENER_UNVERIFIED: missing OpenList relay".to_string())
            };
            if let Err(error) = proof {
                self.stop_after_service_error(error);
                return false;
            }
            return true;
        }
        if let Some(ref mut child) = self.child {
            match child.try_wait() {
                Ok(Some(_exit_status)) => {
                    self.child = None;
                    self.job_bound = false;
                    self.admin_token = None;
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        } else {
            self.external_daemon_alive
        }
    }

    /// 异步探活：在 Android ForegroundService 托管模式下通过本地 HTTP 探针实时同步存活与管理鉴权状态
    pub async fn probe_and_sync_health(&mut self) -> bool {
        if self.sandbox_policy.is_enabled() || self.child.is_some() {
            return self.check_process_alive();
        }
        if self.wait_for_http_ready(self.active_port, 2).await {
            self.external_daemon_alive = true;
            self.last_error = None;
            if self.admin_token.is_none() {
                let _ = self.authenticate_admin().await;
            }
            return true;
        }
        self.external_daemon_alive = false;
        false
    }

    /// 判断生效代理是否发生变化（用于系统 VPN 开关自动热重载）
    pub fn has_proxy_changed(&self, latest: &ResolvedProxy) -> bool {
        self.applied_proxy_url != latest.effective_proxy
    }

    /// 优雅终止 OpenList 子进程（停机前先做一次非空健康库在线快照备份）
    pub fn stop(&mut self) {
        if self.sandbox_policy.is_enabled() {
            if let Err(error) = self.stop_sandbox() {
                self.last_error = Some(error);
            }
            return;
        }
        if self.child.is_some() {
            let _ = crate::db_guard::backup_healthy_db(&self.paths.data_dir);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.external_daemon_alive = false;
        self.job_bound = false;
        self.admin_token = None;
    }

    fn active_http(&self) -> Result<&reqwest::Client, String> {
        if self.sandbox_policy.is_enabled() {
            return self
                .sandbox_relay
                .as_ref()
                .map(SandboxRelay::client)
                .ok_or_else(|| "SANDBOX_LISTENER_UNVERIFIED: no owned HTTP channel".to_string());
        }
        Ok(&self.local_http)
    }

    pub fn base_url(&self) -> String {
        if self.sandbox_policy.is_enabled() {
            return self
                .sandbox_relay
                .as_ref()
                .map(SandboxRelay::base_url)
                .unwrap_or_default();
        }
        format!("http://127.0.0.1:{}", self.active_port)
    }

    pub(crate) fn sandbox_policy(&self) -> &SandboxPolicy {
        &self.sandbox_policy
    }

    /// 获取本地免代理 HTTP 客户端、Base URL 与有效管理令牌（若尚未鉴权则自动触发鉴权）
    pub async fn client_and_credentials(&mut self) -> Result<(reqwest::Client, String, String), String> {
        if !self.check_process_alive() {
            if self.sandbox_policy.is_enabled() {
                return Err("SANDBOX_LISTENER_UNVERIFIED: OpenList is stopped".to_string());
            }
            self.start_or_restart().await?;
        }
        let token = match &self.admin_token {
            Some(t) => t.clone(),
            None => self.authenticate_admin().await?,
        };
        Ok((self.active_http()?.clone(), self.base_url(), token))
    }

    pub fn snapshot(&mut self) -> EngineStatusSnapshot {
        let alive = self.check_process_alive();
        let state = if alive {
            EngineRunState::Running
        } else if self.last_error.is_some() {
            EngineRunState::Error
        } else {
            EngineRunState::Stopped
        };

        let pid = self.child_pid();
        let binary_path = if self.sandbox_policy.require_runtime_admission().is_err() {
            String::new()
        } else {
            self.paths
                .find_openlist_binary_with_policy(&self.sandbox_policy)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "未找到内核".to_string())
        };

        EngineStatusSnapshot {
            state,
            pid,
            port: if self.sandbox_policy.is_enabled() {
                self.sandbox_relay.as_ref().map_or(0, SandboxRelay::port)
            } else {
                self.active_port
            },
            base_url: self.base_url(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            version: self.version.clone(),
            binary_path,
            data_dir: self.paths.data_dir.to_string_lossy().to_string(),
            bin_dir: self.paths.bin_dir.to_string_lossy().to_string(),
            temp_dir: self.paths.temp_dir.to_string_lossy().to_string(),
            webview_dir: self.paths.webview_dir.to_string_lossy().to_string(),
            job_object_bound: self.job_bound,
            zero_appdata_compliant: self.paths.is_zero_appdata_compliant(),
            admin_authenticated: self.admin_token.is_some(),
            mounted_storages_count: self.mounted_storages_count,
            proxy: self.resolved_proxy.clone(),
            google_drive: self.gdrive_status.clone(),
            standby_drives: if self.sandbox_policy.is_enabled() {
                Vec::new()
            } else {
                crate::vpn_guard::read_standby_mounts(&self.paths.data_dir)
            },
            ink_color: self.config.ink_color.clone(),
            theme_mode: self.config.theme_mode.clone(),
            frontend_sync_prefs: self.config.frontend_sync_prefs.clone(),
            close_to_tray: self.config.close_to_tray,
            keep_alive_background: self.config.keep_alive_background,
            preferences: self.config.preferences_dto(),
            last_error: self.last_error.clone(),
        }
    }
}

impl Drop for OpenListManager {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod sandbox_auth_tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn sandbox_storage_auth_requires_http_ok_code_200_and_a_result_list() {
        let list = json!({"code": 200, "data": {"content": [{"id": 1}]}});
        assert_eq!(sandbox_storage_count(StatusCode::OK, &list).unwrap(), 1);
        assert_eq!(
            sandbox_storage_count(
                StatusCode::OK,
                &json!({"code": 200, "data": {"content": []}})
            )
            .unwrap(),
            0
        );
        for status in [
            StatusCode::CREATED,
            StatusCode::FOUND,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert!(sandbox_storage_count(status, &list).is_err(), "{status}");
        }
        for bad in [
            json!({"code": 401, "data": {"content": []}}),
            json!({"code": 403, "data": {"content": []}}),
            json!({"code": 200}),
            json!({"code": 200, "data": {"content": {}}}),
        ] {
            assert!(
                sandbox_storage_count(StatusCode::OK, &bad).is_err(),
                "{bad}"
            );
        }
    }
}
