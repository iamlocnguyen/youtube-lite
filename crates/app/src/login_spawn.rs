//! Launches the isolated `ytb-login.exe` helper inside a Windows Job Object
//! (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so no `msedgewebview2.exe` processes can be orphaned.

use std::process::Command;

use ytb_shared::config::find_binary;

/// Outcome of running the one-shot Google login helper process.
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    /// Login succeeded and DPAPI-encrypted cookies were written.
    Succeeded,
    /// User closed the login window before completing authentication.
    Cancelled,
    /// Launching or running the helper failed with a descriptive error.
    Failed(String),
}

/// Spawns `ytb-login.exe`, binds it to a Windows Job Object, and blocks until it exits.
///
/// Intended to be called on a background worker thread so the `egui` UI remains responsive.
pub fn run_login_helper_blocking() -> LoginOutcome {
    let Some(login_exe) = find_binary("ytb-login.exe") else {
        return LoginOutcome::Failed(
            "Không tìm thấy ytb-login.exe cùng thư mục với ytb-lite.exe.".to_string(),
        );
    };

    let mut child = match Command::new(&login_exe).spawn() {
        Ok(c) => c,
        Err(e) => return LoginOutcome::Failed(format!("Không thể mở cửa sổ đăng nhập: {e}")),
    };

    #[cfg(target_os = "windows")]
    let _job_guard = attach_kill_on_close_job(&child);

    match child.wait() {
        Ok(status) => match status.code() {
            Some(0) => LoginOutcome::Succeeded,
            Some(2) => LoginOutcome::Cancelled,
            Some(code) => LoginOutcome::Failed(format!("Trình đăng nhập thoát với mã lỗi {code}.")),
            None => LoginOutcome::Cancelled,
        },
        Err(e) => LoginOutcome::Failed(format!("Lỗi chờ trình đăng nhập: {e}")),
    }
}

#[cfg(target_os = "windows")]
struct JobHandle(windows::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
impl Drop for JobHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Creates an anonymous Win32 Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and assigns
/// the `ytb-login.exe` child process to it so all descendant `msedgewebview2.exe` processes are
/// guaranteed to terminate when the handle drops.
#[cfg(target_os = "windows")]
fn attach_kill_on_close_job(child: &std::process::Child) -> Option<JobHandle> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    let job = unsafe { CreateJobObjectW(None, None) }.ok()?;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

    let set_ok = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set_ok.is_err() {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(job);
        }
        return None;
    }

    let proc_handle = HANDLE(child.as_raw_handle());
    let _ = unsafe { AssignProcessToJobObject(job, proc_handle) };
    Some(JobHandle(job))
}
