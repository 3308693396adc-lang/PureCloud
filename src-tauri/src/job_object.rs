/// Win32 Job Object 强生命周期绑定器
/// 开启 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 后，一旦 CloudGlass 主进程退出或被强杀，
/// Windows 内核会同步终止被绑定的 `openlist.exe` 子进程，确保 100% 零后台孤儿进程残留。
#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct WinJobObject {
        handle: HANDLE,
    }

    // Win32 Job Object HANDLE 可跨线程安全引用与赋值子进程
    unsafe impl Send for WinJobObject {}
    unsafe impl Sync for WinJobObject {}

    impl WinJobObject {
        pub fn new() -> Result<Self, String> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(format!(
                        "CreateJobObjectW 失败: OS Error {}",
                        std::io::Error::last_os_error()
                    ));
                }

                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

                let ok = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );

                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(format!("SetInformationJobObject 失败: OS Error {err}"));
                }

                Ok(Self { handle: job })
            }
        }

        pub fn assign_child(&self, child: &Child) -> Result<(), String> {
            // SAFETY: `child` is a live `std::process::Child`, so its raw handle is a valid Windows process handle.
            unsafe { self.assign_raw_handle(child.as_raw_handle() as HANDLE) }
        }

        /// 将原始 Windows 进程句柄绑定到当前 Job Object。
        ///
        /// # Safety
        /// 调用方必须保证 `proc_handle` 是有效且尚未关闭的 Windows 进程句柄。
        pub unsafe fn assign_raw_handle(&self, proc_handle: HANDLE) -> Result<(), String> {
            let ok = AssignProcessToJobObject(self.handle, proc_handle);
            if ok == 0 {
                return Err(format!(
                    "AssignProcessToJobObject 失败: OS Error {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }

        pub(crate) fn process_ids(&self) -> std::io::Result<Vec<u32>> {
            use std::{io, mem, ptr, slice};

            let offset = mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
            let mut capacity = 32usize;
            for _ in 0..10 {
                let bytes = offset + capacity * mem::size_of::<usize>();
                let mut storage = vec![0usize; bytes.div_ceil(mem::size_of::<usize>())];
                let info = storage
                    .as_mut_ptr()
                    .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
                // SAFETY: storage is aligned for the header, and bytes includes the PID array.
                let ok = unsafe {
                    QueryInformationJobObject(
                        self.handle,
                        JobObjectBasicProcessIdList,
                        info.cast(),
                        bytes as u32,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    let error = io::Error::last_os_error();
                    if matches!(error.raw_os_error(), Some(122 | 234)) {
                        capacity *= 2;
                        continue;
                    }
                    return Err(error);
                }
                // SAFETY: a successful query initialized the header.
                let (assigned, returned) = unsafe {
                    (
                        (*info).NumberOfAssignedProcesses as usize,
                        (*info).NumberOfProcessIdsInList as usize,
                    )
                };
                if assigned != returned || returned > capacity {
                    capacity *= 2;
                    continue;
                }
                // SAFETY: offset and count locate a validated part of the allocation.
                let ids = unsafe {
                    slice::from_raw_parts(
                        storage.as_ptr().cast::<u8>().add(offset).cast::<usize>(),
                        returned,
                    )
                };
                return ids
                    .iter()
                    .map(|&id| {
                        let pid = u32::try_from(id).map_err(io::Error::other)?;
                        if pid == 0 {
                            return Err(io::Error::other("invalid Job process identifier"));
                        }
                        Ok(pid)
                    })
                    .collect();
            }
            Err(io::Error::other(
                "could not enumerate a complete Job process list",
            ))
        }

        pub(crate) fn terminate_all(&self) -> std::io::Result<()> {
            // SAFETY: this is the owned Job, not a handle looked up by name or PID.
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn is_supported() -> bool {
            true
        }
    }

    impl Drop for WinJobObject {
        fn drop(&mut self) {
            unsafe {
                if !self.handle.is_null() {
                    CloseHandle(self.handle);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::process::Child;

    pub struct WinJobObject;

    impl WinJobObject {
        pub fn new() -> Result<Self, String> {
            Ok(Self)
        }

        pub fn assign_child(&self, _child: &Child) -> Result<(), String> {
            Ok(())
        }

        pub fn is_supported() -> bool {
            false
        }
    }
}

pub use imp::WinJobObject;
