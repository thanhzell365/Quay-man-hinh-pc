use super::Object;
use std::collections::HashMap;
use std::io;
use std::mem::size_of;
use std::ptr::null;

const MIN_BUILD: u32 = 20348;
const ERROR_NO_MORE_FILES: i32 = 18;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;

#[repr(C)]
struct OsVersionInfo {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}

#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    default_heap: usize,
    module_id: u32,
    threads: u32,
    parent_pid: u32,
    priority: i32,
    flags: u32,
    exe_file: [u16; 260],
}

#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OsVersionInfo) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CloseHandle(handle: Object) -> i32;
    fn CreateEventW(attributes: Object, manual_reset: i32, initial_state: i32, name: *const u16) -> Object;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Object;
    fn Process32FirstW(snapshot: Object, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snapshot: Object, entry: *mut ProcessEntry) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Object;
    fn QueryFullProcessImageNameW(process: Object, flags: u32, name: *mut u16, len: *mut u32) -> i32;
    fn GetProcessTimes(process: Object, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn WaitForSingleObject(handle: Object, millis: u32) -> u32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessSupport {
    Available,
    UnsupportedBuild(u32),
    UnknownBuild,
}

impl ProcessSupport {
    pub fn detect() -> Self {
        let mut version: OsVersionInfo = unsafe { std::mem::zeroed() };
        version.size = size_of::<OsVersionInfo>() as u32;
        if unsafe { RtlGetVersion(&mut version) } != 0 {
            return Self::UnknownBuild;
        }
        Self::from_version(version.major, version.build)
    }

    fn from_version(major: u32, build: u32) -> Self {
        if major >= 10 && build >= MIN_BUILD {
            Self::Available
        } else {
            Self::UnsupportedBuild(build)
        }
    }

    pub fn blocker(self) -> Option<String> {
        match self {
            Self::Available => None,
            Self::UnsupportedBuild(build) => Some(format!(
                "Windows build {build} chưa hỗ trợ thu theo ứng dụng. Yêu cầu build {MIN_BUILD} trở lên."
            )),
            Self::UnknownBuild => Some("Không xác định được build Windows để bật thu theo ứng dụng.".into()),
        }
    }
}

pub(super) struct Handle(Object);

impl Handle {
    pub(super) fn raw(&self) -> Object {
        self.0
    }

    pub(super) fn event() -> io::Result<Self> {
        let handle = unsafe { CreateEventW(std::ptr::null_mut(), 0, 0, null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    pub(super) fn wait(&self, millis: u32) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(self.0, millis) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcessApp {
    Zoom,
    Chrome,
    Edge,
}

impl ProcessApp {
    fn from_image(name: &[u16]) -> Option<Self> {
        let end = name.iter().position(|&unit| unit == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..end]);
        if name.eq_ignore_ascii_case("Zoom.exe") {
            Some(Self::Zoom)
        } else if name.eq_ignore_ascii_case("chrome.exe") {
            Some(Self::Chrome)
        } else if name.eq_ignore_ascii_case("msedge.exe") {
            Some(Self::Edge)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessTarget {
    pub app: ProcessApp,
    pub(super) pid: u32,
    created: u64,
}

impl ProcessTarget {
    pub fn label(&self) -> String {
        let name = match self.app {
            ProcessApp::Zoom => "Zoom desktop",
            ProcessApp::Chrome => "Google Chrome",
            ProcessApp::Edge => "Microsoft Edge",
        };
        format!("{name} · PID {}", self.pid)
    }

    pub(super) fn open(&self) -> io::Result<Handle> {
        let handle = open_process(self.pid)
            .map_err(|error| io::Error::other(format!("Không mở được {} ({error})", self.label())))?;
        if process_identity(&handle, self.pid)? != *self {
            return Err(io::Error::other(format!("{} đã đổi tiến trình. Hãy chọn PID hiện tại.", self.label())));
        }
        self.require_running(&handle)?;
        Ok(handle)
    }

    pub(super) fn require_running(&self, handle: &Handle) -> io::Result<()> {
        if handle.wait(0)? {
            return Err(io::Error::other(format!("{} đã thoát. Hãy chọn PID hiện tại nếu ứng dụng mở lại.", self.label())));
        }
        Ok(())
    }
}

fn open_process(pid: u32) -> io::Result<Handle> {
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let handle = unsafe { OpenProcess(SYNCHRONIZE | QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

fn process_identity(handle: &Handle, pid: u32) -> io::Result<ProcessTarget> {
    let mut path = [0_u16; 32768];
    let mut len = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, path.as_mut_ptr(), &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let file = path[..len as usize].rsplit(|&unit| unit == u16::from(b'\\')).next().unwrap_or_default();
    let app = ProcessApp::from_image(file).ok_or_else(|| io::Error::other("Tiến trình đích đã thay đổi ứng dụng"))?;
    let (mut creation, mut exit, mut kernel, mut user) = Default::default();
    if unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let created = u64::from(creation.high) << 32 | u64::from(creation.low);
    Ok(ProcessTarget { app, pid, created })
}

fn session_id(pid: u32) -> io::Result<u32> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

pub fn enumerate_processes() -> io::Result<Vec<ProcessTarget>> {
    const SNAP_PROCESS: u32 = 2;
    let session = session_id(unsafe { GetCurrentProcessId() })?;
    let snapshot = unsafe { CreateToolhelp32Snapshot(SNAP_PROCESS, 0) };
    if snapshot == (-1_isize) as Object {
        return Err(io::Error::last_os_error());
    }
    let snapshot = Handle(snapshot);
    let mut entry: ProcessEntry = unsafe { std::mem::zeroed() };
    entry.size = size_of::<ProcessEntry>() as u32;
    let mut candidates = HashMap::new();
    let mut found = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while found != 0 {
        if let Some(app) = ProcessApp::from_image(&entry.exe_file)
            && session_id(entry.pid).ok() == Some(session)
            && let Ok(handle) = open_process(entry.pid)
            && let Ok(target) = process_identity(&handle, entry.pid)
            && target.app == app
            && target.require_running(&handle).is_ok()
        {
            candidates.insert(entry.pid, (entry.parent_pid, target));
        }
        found = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES) {
        return Err(error);
    }
    // Giữ gốc ứng dụng/trình duyệt. PID cha tái sử dụng có thời điểm tạo mới hơn PID con.
    let mut targets: Vec<_> = candidates.values().filter(|(parent_pid, target)| {
        !candidates.get(parent_pid).is_some_and(|(_, parent)| {
            parent.app == target.app && parent.created <= target.created
        })
    }).map(|(_, target)| target.clone()).collect();
    targets.sort_by_key(|target| (target.app, target.pid));
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_gate_includes_the_minimum_supported_build() {
        assert_eq!(ProcessSupport::from_version(10, 19045), ProcessSupport::UnsupportedBuild(19045));
        assert_eq!(ProcessSupport::from_version(10, 20347), ProcessSupport::UnsupportedBuild(20347));
        assert_eq!(ProcessSupport::from_version(10, 20348), ProcessSupport::Available);
        assert_eq!(ProcessSupport::from_version(10, 26100), ProcessSupport::Available);
        assert!(ProcessSupport::from_version(6, 20348).blocker().is_some());
        assert!(ProcessSupport::UnknownBuild.blocker().is_some());
    }

    #[test]
    fn only_supported_executable_names_are_candidates() {
        let app = |name: &str| ProcessApp::from_image(&name.encode_utf16().collect::<Vec<_>>());
        assert_eq!(app("ZOOM.EXE"), Some(ProcessApp::Zoom));
        assert_eq!(app("chrome.exe"), Some(ProcessApp::Chrome));
        assert_eq!(app("msedge.exe"), Some(ProcessApp::Edge));
        assert_eq!(app("ZoomInstaller.exe"), None);
        assert_eq!(app("msedgewebview2.exe"), None);
    }
}
