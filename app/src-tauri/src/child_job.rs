//! Windows Job Object（kill-on-close）：把使驾自己 spawn 的子进程挂进一个 Job，
//! 使驾进程无论正常退出还是被强杀（taskkill /F、更新重启），句柄关闭的瞬间
//! 整个 Job 内所有进程（含适配器再拉起的孙进程，如 codex/cloudflared）一并终止，
//! 杜绝托盘退出/强更后残留 node/cloudflared/codex 孤儿进程。
//!
//! 注意：Job 不设置 BREAKAWAY——所有经本程序派生的子树都应随宿主消亡；
//! 需要跨越宿主生命周期的外部进程（如更新脚本）必须由任务计划程序等
//! 本进程之外的执行器拉起，不能由本进程直接 spawn。

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lpJobAttributes: *mut core::ffi::c_void, lpName: *const u16) -> *mut core::ffi::c_void;
        fn SetInformationJobObject(
            hJob: *mut core::ffi::c_void,
            job_object_information_class: u32,
            lpJobObjectInformation: *mut core::ffi::c_void,
            cbJobObjectInformationLength: u32,
        ) -> i32;
        #[cfg(test)]
        fn QueryInformationJobObject(
            hJob: *mut core::ffi::c_void,
            job_object_information_class: u32,
            lpJobObjectInformation: *mut core::ffi::c_void,
            cbJobObjectInformationLength: u32,
            lpReturnLength: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(
            hJob: *mut core::ffi::c_void,
            hProcess: *mut core::ffi::c_void,
        ) -> i32;
        fn TerminateJobObject(hJob: *mut core::ffi::c_void, uExitCode: u32) -> i32;
        fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> *mut core::ffi::c_void;
        fn Process32FirstW(hSnapshot: *mut core::ffi::c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(hSnapshot: *mut core::ffi::c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut core::ffi::c_void;
        fn TerminateProcess(hProcess: *mut core::ffi::c_void, uExitCode: u32) -> i32;
        fn CloseHandle(hObject: *mut core::ffi::c_void) -> i32;
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_TERMINATE: u32 = 0x0001;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: u64,
        per_job_user_time_limit: u64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    fn job() -> Option<*mut core::ffi::c_void> {
        static JOB: OnceLock<Option<usize>> = OnceLock::new();
        let v = *JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if h.is_null() {
                return None;
            }
            let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
            info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                let _ = CloseHandle(h);
                return None;
            }
            Some(h as usize)
        });
        v.map(|x| x as *mut core::ffi::c_void)
    }

    #[cfg(test)]
    pub(super) fn query_limit_flags() -> Option<u32> {
        let h = job()?;
        unsafe {
            let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
            let mut ret: u32 = 0;
            let ok = QueryInformationJobObject(
                h,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                &mut ret,
            );
            if ok == 0 { None } else { Some(info.basic.limit_flags) }
        }
    }

    /// 显式终结 Job 内全部进程（幂等，可重复调用）。
    pub fn terminate_all() {
        let Some(h) = job() else { return };
        unsafe {
            TerminateJobObject(h, 0);
        }
    }

    /// 把刚 spawn 的子进程挂进宿主 Job（失败静默：仅失去强杀回收保障，不影响功能）。
    pub fn attach(child: &impl AsRawHandle) {
        let Some(h) = job() else { return };
        let raw = child.as_raw_handle();
        if raw == 0 || raw == -1 {
            return;
        }
        unsafe {
            let _ = AssignProcessToJobObject(h, raw as *mut core::ffi::c_void);
        }
    }

    /// 原生 Win32 终止进程树（先孙后子再根），**不拉起 `taskkill.exe`**。
    /// Windows 关机/注销阶段 `csrss` 已停用新控制台进程初始化，拉起 `taskkill.exe`
    /// 会偶发弹出 `0xc0000142 (STATUS_DLL_INIT_FAILED)` 应用程序错误；改用 Toolhelp32 +
    /// `TerminateProcess` 直接内核终结，零子进程创建、关机安全且速度更快。
    pub fn kill_process_tree(root_pid: u32) {
        let self_pid = std::process::id();
        if root_pid == 0 || root_pid == self_pid {
            return;
        }
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            let invalid = -1isize as *mut core::ffi::c_void;
            if !snap.is_null() && snap != invalid {
                let mut pe: ProcessEntry32W = std::mem::zeroed();
                pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
                if Process32FirstW(snap, &mut pe) != 0 {
                    loop {
                        pairs.push((pe.th32_process_id, pe.th32_parent_process_id));
                        if Process32NextW(snap, &mut pe) == 0 {
                            break;
                        }
                    }
                }
                let _ = CloseHandle(snap);
            }
        }
        // BFS 收集整棵子树（跳过自身，防止误杀宿主）
        let mut order = vec![root_pid];
        let mut head = 0;
        while head < order.len() {
            let cur = order[head];
            head += 1;
            for &(pid, ppid) in &pairs {
                if ppid == cur && pid != 0 && pid != self_pid && !order.contains(&pid) {
                    order.push(pid);
                }
            }
        }
        // 自底向上终结，防止父进程先死后子进程孤儿化
        for pid in order.into_iter().rev() {
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !h.is_null() {
                    let _ = TerminateProcess(h, 1);
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    pub trait AsRawHandle {
        fn as_raw_handle(&self) -> isize;
    }

    impl AsRawHandle for std::process::Child {
        fn as_raw_handle(&self) -> isize {
            std::os::windows::io::AsRawHandle::as_raw_handle(self) as isize
        }
    }

    impl AsRawHandle for tokio::process::Child {
        fn as_raw_handle(&self) -> isize {
            // tokio Child 暴露 raw_handle()（Windows）；None 时（已回收）返回 0，attach 静默跳过
            self.raw_handle().map(|h| h as isize).unwrap_or(0)
        }
    }
}

#[cfg(windows)]
pub fn attach(child: &impl imp::AsRawHandle) {
    imp::attach(child);
}

#[cfg(windows)]
pub fn terminate_all() {
    imp::terminate_all();
}

#[cfg(windows)]
pub fn kill_process_tree(pid: u32) {
    imp::kill_process_tree(pid);
}

#[cfg(not(windows))]
pub fn attach<T>(_: &T) {}

#[cfg(not(windows))]
pub fn terminate_all() {}

#[cfg(not(windows))]
pub fn kill_process_tree(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_process_tree_ignores_zero_and_self_pid() {
        kill_process_tree(0);
        kill_process_tree(std::process::id());
    }

    #[cfg(windows)]
    #[test]
    fn kill_on_job_close_flag_persists_in_job_object() {
        let flags = imp::query_limit_flags().expect("QueryInformationJobObject failed");
        assert_ne!(flags & 0x0000_2000, 0, "JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE must be set, got {flags:#x}");
    }
}
