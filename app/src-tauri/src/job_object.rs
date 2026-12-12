use std::process::Child;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(job_attributes: *const c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(
            job: isize,
            info_class: u32,
            info: *const c_void,
            info_len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn CloseHandle(object: isize) -> i32;
    }

    pub struct ChildJobObject {
        handle: isize,
    }

    // SAFETY: Windows Job Object handles can be safely used and closed across threads.
    unsafe impl Send for ChildJobObject {}
    unsafe impl Sync for ChildJobObject {}

    impl ChildJobObject {
        pub fn new_kill_on_close() -> Option<Self> {
            // SAFETY: Valid pointers and struct layout for Win32 Job Object creation.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle == 0 {
                    return None;
                }
                let mut info = JobObjectExtendedLimitInformation::default();
                info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&info as *const JobObjectExtendedLimitInformation) as *const c_void,
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                );
                if ok == 0 {
                    CloseHandle(handle);
                    return None;
                }
                Some(Self { handle })
            }
        }

        pub fn assign_child(&self, child: &Child) {
            let proc_handle = child.as_raw_handle() as isize;
            if proc_handle == 0 || proc_handle == -1 {
                return;
            }
            // SAFETY: Both job handle and process handle are valid open handles owned by this process.
            unsafe {
                let _ = AssignProcessToJobObject(self.handle, proc_handle);
            }
        }
    }

    impl Drop for ChildJobObject {
        fn drop(&mut self) {
            if self.handle != 0 {
                // SAFETY: Closing the owned Job Object handle on drop.
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = 0;
            }
        }
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    pub(super) fn struct_size_x64() -> usize {
        std::mem::size_of::<JobObjectExtendedLimitInformation>()
    }
}

/// Ensures spawned helper child processes are automatically terminated by the OS if the parent dies.
pub struct ChildJobObject {
    #[cfg(windows)]
    inner: Option<win::ChildJobObject>,
}

impl Default for ChildJobObject {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildJobObject {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            Self {
                inner: win::ChildJobObject::new_kill_on_close(),
            }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    pub fn assign_child(&self, child: &Child) {
        #[cfg(windows)]
        if let Some(ref inner) = self.inner {
            inner.assign_child(child);
        }
        #[cfg(not(windows))]
        {
            let _ = child;
        }
    }
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn job_object_struct_matches_win64_abi_size() {
        assert_eq!(win::struct_size_x64(), 144);
    }

    #[test]
    fn creates_kill_on_close_job_object() {
        let job = ChildJobObject::new();
        assert!(job.inner.is_some());
    }
}
