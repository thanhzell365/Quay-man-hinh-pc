use std::ffi::{OsStr, OsString, c_void};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};

const REPARSE_POINT: u32 = 0x400;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const SHARE_READ: u32 = 1;
const SHARE_DELETE: u32 = 4;

#[derive(Clone, Copy)]
#[repr(C)]
struct FileTime {
    low: u32,
    high: u32,
}

#[derive(Default)]
#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[repr(C)]
struct FileInformation {
    attributes: u32,
    created: FileTime,
    accessed: FileTime,
    modified: FileTime,
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[repr(C)]
struct BrowseInfo {
    owner: *mut c_void,
    root: *const c_void,
    display_name: *mut u16,
    title: *const u16,
    flags: u32,
    callback: Option<unsafe extern "system" fn(*mut c_void, u32, isize, isize) -> i32>,
    data: isize,
    image: i32,
}

#[repr(C)]
struct OpenFileName {
    size: u32,
    owner: *mut c_void,
    instance: *mut c_void,
    filter: *const u16,
    custom_filter: *mut u16,
    max_custom_filter: u32,
    filter_index: u32,
    file: *mut u16,
    max_file: u32,
    file_title: *mut u16,
    max_file_title: u32,
    initial_dir: *const u16,
    title: *const u16,
    flags: u32,
    file_offset: u16,
    extension_offset: u16,
    default_extension: *const u16,
    data: isize,
    hook: Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> usize>,
    template: *const u16,
    reserved: *mut c_void,
    reserved_flags: u32,
    flags_ex: u32,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHParseDisplayName(name: *const u16, context: *mut c_void, item: *mut *mut c_void,
        requested: u32, attributes: *mut u32) -> i32;
    fn SHOpenFolderAndSelectItems(folder: *const c_void, count: u32, items: *const *const c_void,
        flags: u32) -> i32;
    fn SHBrowseForFolderW(info: *mut BrowseInfo) -> *mut c_void;
    fn SHGetPathFromIDListEx(item: *const c_void, path: *mut u16, capacity: u32, flags: u32) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, model: u32) -> i32;
    fn CoUninitialize();
    fn CoTaskMemFree(buffer: *mut c_void);
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetActiveWindow() -> *mut c_void;
    fn SendMessageW(window: *mut c_void, message: u32, wparam: usize, lparam: isize) -> isize;
}

#[link(name = "comdlg32")]
unsafe extern "system" {
    fn GetSaveFileNameW(options: *mut OpenFileName) -> i32;
    fn CommDlgExtendedError() -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandle(file: *mut c_void, info: *mut FileInformation) -> i32;
    fn FileTimeToSystemTime(file: *const FileTime, time: *mut SystemTime) -> i32;
    fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const SystemTime,
        local: *mut SystemTime) -> i32;
}

struct ShellApartment;

impl ShellApartment {
    fn new() -> Result<Self, String> {
        let result = unsafe { CoInitializeEx(null_mut(), 2) }; // COINIT_APARTMENTTHREADED
        if result < 0 {
            return Err(format!("Không khởi tạo được hộp thoại Windows (mã {result:#x})."));
        }
        Ok(Self)
    }
}

impl Drop for ShellApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(super) fn shell_path(path: &Path) -> Vec<u16> {
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    if units.starts_with(&[92, 92, 63, 92, 85, 78, 67, 92]) { // \\?\UNC\
        units.drain(2..8);
    } else if units.starts_with(&[92, 92, 63, 92]) { // \\?\
        units.drain(..4);
    }
    units.push(0);
    units
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn chosen_path(buffer: &[u16]) -> PathBuf {
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    PathBuf::from(OsString::from_wide(&buffer[..end]))
}

pub(super) fn choose_folder(initial: &Path) -> Result<Option<PathBuf>, String> {
    const BIF_RETURNONLYFSDIRS: u32 = 1;
    const BIF_NEWDIALOGSTYLE: u32 = 0x40;
    const BIF_NONEWFOLDERBUTTON: u32 = 0x200;

    unsafe extern "system" fn initialize(window: *mut c_void, message: u32, _: isize, initial: isize) -> i32 {
        if message == 1 { // BFFM_INITIALIZED
            unsafe { SendMessageW(window, 0x467, 1, initial) }; // BFFM_SETSELECTIONW
        }
        0
    }

    let _com = ShellApartment::new()?;
    let title = wide("Chọn thư mục video");
    let initial = shell_path(initial);
    let mut display_name = [0; 260];
    let mut info = BrowseInfo {
        owner: unsafe { GetActiveWindow() }, root: null(), display_name: display_name.as_mut_ptr(),
        title: title.as_ptr(), flags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON,
        callback: Some(initialize), data: initial.as_ptr() as isize, image: 0,
    };
    let item = unsafe { SHBrowseForFolderW(&mut info) };
    if item.is_null() {
        return Ok(None);
    }
    let mut path = vec![0; 32768];
    let ok = unsafe { SHGetPathFromIDListEx(item, path.as_mut_ptr(), path.len() as u32, 0) };
    unsafe { CoTaskMemFree(item) };
    if ok == 0 {
        return Err("Thư mục đã chọn không có đường dẫn trên ổ đĩa.".into());
    }
    Ok(Some(chosen_path(&path)))
}

pub(super) fn choose_copy_path(source: &Path) -> Result<Option<PathBuf>, String> {
    const OFN_NOCHANGEDIR: u32 = 0x8;
    const OFN_PATHMUSTEXIST: u32 = 0x800;
    const OFN_NOTESTFILECREATE: u32 = 0x10000;
    const OFN_EXPLORER: u32 = 0x80000;
    const OFN_NODEREFERENCELINKS: u32 = 0x100000;

    let _com = ShellApartment::new()?;
    let filter = wide("Video MP4\0*.mp4\0");
    let extension = wide("mp4");
    let title = wide("Lưu bản sao video");
    let directory = shell_path(source.parent().unwrap_or(Path::new(".")));
    let name = source.file_stem().unwrap_or(OsStr::new("Video"));
    let name: Vec<_> = name.encode_wide().chain(" - bản sao.mp4".encode_utf16()).collect();
    let mut path = vec![0; 32768];
    path[..name.len()].copy_from_slice(&name);
    // Win32 OPENFILENAMEW treats all unused fields as zero or null.
    let mut options: OpenFileName = unsafe { std::mem::zeroed() };
    options.size = std::mem::size_of::<OpenFileName>() as u32;
    options.owner = unsafe { GetActiveWindow() };
    options.filter = filter.as_ptr();
    options.filter_index = 1;
    options.file = path.as_mut_ptr();
    options.max_file = path.len() as u32;
    options.initial_dir = directory.as_ptr();
    options.title = title.as_ptr();
    options.default_extension = extension.as_ptr();
    // Confirmation is handled after checking whether the destination aliases the source.
    options.flags = OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_NOTESTFILECREATE
        | OFN_EXPLORER | OFN_NODEREFERENCELINKS;
    if unsafe { GetSaveFileNameW(&mut options) } != 0 {
        return Ok(Some(chosen_path(&path)));
    }
    let error = unsafe { CommDlgExtendedError() };
    if error == 0 {
        Ok(None)
    } else {
        Err(format!("Không mở được hộp thoại lưu bản sao (mã {error:#x})."))
    }
}

pub(super) fn is_mp4(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str).is_some_and(crate::storage::valid_component)
        && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"))
}

fn regular_file(metadata: &Metadata) -> bool {
    metadata.is_file() && metadata.file_attributes() & REPARSE_POINT == 0
}

pub(super) fn metadata(path: &Path) -> Result<Metadata, String> {
    if !is_mp4(path) {
        return Err("Chọn một tệp video MP4 hợp lệ.".into());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if regular_file(&meta) => Ok(meta),
        Ok(_) => Err("Đường dẫn phải là tệp MP4 thường.".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err("Không tìm thấy video. Có thể tệp đã được đổi tên hoặc di chuyển.".into())
        }
        Err(error) => Err(format!("Không đọc được tệp video. {error}")),
    }
}

pub(super) fn play(path: &Path) -> Result<(), String> {
    metadata(path)?;
    let path = fs::canonicalize(path).map_err(|error| format!("Không tìm thấy video. {error}"))?;
    match super::shell_open(&path) {
        status if status > 32 => Ok(()),
        2 | 3 => Err("Không tìm thấy video. Hãy thử Mở vị trí video.".into()),
        27 | 31 => Err("Windows chưa có ứng dụng mặc định để xem MP4. Hãy chọn Mở vị trí video.".into()),
        status => Err(format!("Windows không phát được video (mã {status}). Hãy chọn Mở vị trí video.")),
    }
}

pub(super) fn reveal(path: &Path) -> Result<Option<String>, String> {
    if metadata(path).is_err() {
        let parent = path.parent().filter(|folder| folder.is_dir())
            .ok_or_else(|| "Không tìm thấy video hoặc thư mục chứa video.".to_owned())?;
        super::open_path(parent)?;
        return Ok(Some("Không chọn được tệp MP4. Đã mở thư mục chứa video.".into()));
    }
    let path = fs::canonicalize(path).map_err(|error| format!("Không tìm thấy video. {error}"))?;
    let _com = ShellApartment::new()?;
    let name = shell_path(&path);
    let mut item = null_mut();
    let parsed = unsafe { SHParseDisplayName(name.as_ptr(), null_mut(), &mut item, 0, null_mut()) };
    if parsed < 0 || item.is_null() {
        return Err(format!("Windows không tìm thấy vị trí video (mã {parsed:#x})."));
    }
    let selected = unsafe { SHOpenFolderAndSelectItems(item, 0, null(), 0) };
    unsafe { CoTaskMemFree(item) };
    if selected < 0 {
        return Err(format!("Không mở được vị trí video trong Explorer (mã {selected:#x})."));
    }
    Ok(None)
}

pub(super) fn local_date(file_time: u64) -> Option<String> {
    let file = FileTime { low: file_time as u32, high: (file_time >> 32) as u32 };
    let mut utc = SystemTime::default();
    let mut local = SystemTime::default();
    if unsafe { FileTimeToSystemTime(&file, &mut utc) } == 0
        || unsafe { SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) } == 0 {
        return None;
    }
    Some(format!("{:02}/{:02}/{:04} · {:02}:{:02}",
        local.day, local.month, local.year, local.hour, local.minute))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileId(u32, u32, u32);

fn file_id(file: &File) -> io::Result<FileId> {
    let mut info = std::mem::MaybeUninit::<FileInformation>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(FileId(info.volume, info.index_high, info.index_low))
}

fn destination_id(path: &Path) -> Result<Option<FileId>, String> {
    // Request attributes only so a read-only destination can still be identified.
    let file = match OpenOptions::new().access_mode(0).share_mode(SHARE_READ | SHARE_DELETE)
        .custom_flags(OPEN_REPARSE_POINT).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Không kiểm tra được tệp đích. {error}")),
    };
    if !file.metadata().is_ok_and(|meta| regular_file(&meta)) {
        return Err("Tệp đích phải là tệp MP4 thường.".into());
    }
    file_id(&file).map(Some).map_err(|error| format!("Không nhận diện được tệp đích. {error}"))
}

fn open_source(path: &Path) -> Result<File, String> {
    metadata(path)?;
    // Keep the source open without share-write or share-delete until the copy is published.
    let source = OpenOptions::new().read(true).share_mode(SHARE_READ)
        .custom_flags(OPEN_REPARSE_POINT).open(path)
        .map_err(|error| format!("Không đọc được video gốc. {error}"))?;
    if !source.metadata().is_ok_and(|meta| regular_file(&meta)) {
        return Err("Video gốc phải là tệp MP4 thường.".into());
    }
    Ok(source)
}

pub(super) struct CopyTarget {
    pub(super) path: PathBuf,
    existing: Option<FileId>,
}

impl CopyTarget {
    pub(super) fn from_selection(source: &Path, selection: Option<PathBuf>) -> Result<Option<Self>, String> {
        selection.map(|path| Self::prepare(source, path)).transpose()
    }

    fn prepare(source: &Path, path: PathBuf) -> Result<Self, String> {
        if !path.is_absolute() || !is_mp4(&path) {
            return Err("Chọn đường dẫn lưu có tên tệp kết thúc bằng .mp4.".into());
        }
        let parent = fs::canonicalize(path.parent().unwrap_or(Path::new("")))
            .map_err(|error| format!("Không tìm thấy thư mục đích. {error}"))?;
        let path = parent.join(path.file_name().unwrap_or_default());
        let source = open_source(source)?;
        let existing = destination_id(&path)?;
        Self::check_source(&source, existing)?;
        Ok(Self { path, existing })
    }

    pub(super) fn needs_confirmation(&self) -> bool {
        self.existing.is_some()
    }

    fn check_source(source: &File, existing: Option<FileId>) -> Result<(), String> {
        if let Some(existing) = existing
            && file_id(source).map_err(|error| format!("Không nhận diện được video gốc. {error}"))? == existing {
            return Err("Đây là video gốc. Hãy chọn tên hoặc thư mục khác.".into());
        }
        Ok(())
    }
}

pub(super) fn save_copy(source: &Path, target: CopyTarget, confirmed: bool) -> Result<Option<PathBuf>, String> {
    if target.needs_confirmation() && !confirmed {
        return Ok(None);
    }
    let mut source = open_source(source)?;
    let existing = destination_id(&target.path)?;
    CopyTarget::check_source(&source, existing)?;
    if existing != target.existing {
        return Err("Tệp đích đã thay đổi. Hãy chọn lại nơi lưu bản sao.".into());
    }

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let (temporary, mut output) = loop {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temporary = target.path.with_file_name(format!(".phong-quay-copy-{}-{serial}.partial", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Ok(output) => break (temporary, output),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Không tạo được bản sao trong thư mục đích. {error}")),
        }
    };
    let copied = io::copy(&mut source, &mut output).and_then(|_| output.sync_all());
    drop(output);
    let result = copied.map_err(|error| format!("Không ghi được bản sao. {error}")).and_then(|()| {
        if destination_id(&target.path)? != existing {
            return Err("Tệp đích đã thay đổi. Hãy chọn lại nơi lưu bản sao.".into());
        }
        crate::storage::publish_copy(&temporary, &target.path, target.needs_confirmation())
            .map_err(|error| format!("Không lưu được bản sao. {error}"))
    });
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map(|()| Some(target.path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_test_folder(name: &str, test: impl FnOnce(&Path)) {
        let root = std::env::temp_dir().join(format!("studio-video-files-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        test(&root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn action_paths_reject_missing_directories_non_mp4_and_stream_names() {
        in_test_folder("paths", |root| {
            let missing = root.join("mất.mp4");
            assert!(play(&missing).unwrap_err().contains("Không tìm thấy video"));
            let directory = root.join("thư mục.mp4");
            fs::create_dir(&directory).unwrap();
            assert!(metadata(&directory).is_err());
            assert!(metadata(&root.join("video.txt")).is_err());
            assert!(!is_mp4(&root.join("file.mp4:stream.mp4")));
            assert!(!is_mp4(&root.join("NUL.mp4")));
        });
    }

    #[test]
    fn copies_only_to_new_or_explicitly_confirmed_files_and_preserves_source() {
        in_test_folder("copy", |root| {
            let source = root.join("Video gốc.MP4");
            let destination = root.join("Bản sao.mp4");
            fs::write(&source, b"source fixture").unwrap();
            assert!(CopyTarget::from_selection(&source, None).unwrap().is_none());
            assert_eq!(fs::read_dir(root).unwrap().count(), 1);

            let new_target = CopyTarget::prepare(&source, destination.clone()).unwrap();
            assert!(!new_target.needs_confirmation());
            let saved = save_copy(&source, new_target, false).unwrap().unwrap();
            assert_eq!(fs::read(saved).unwrap(), b"source fixture");
            fs::write(&destination, b"old destination").unwrap();
            let collision = CopyTarget::prepare(&source, destination.clone()).unwrap();
            assert!(collision.needs_confirmation());
            assert!(save_copy(&source, collision, false).unwrap().is_none());
            assert_eq!(fs::read(&destination).unwrap(), b"old destination");

            let confirmed = CopyTarget::prepare(&source, destination.clone()).unwrap();
            save_copy(&source, confirmed, true).unwrap().unwrap();
            assert_eq!(fs::read(&destination).unwrap(), b"source fixture");
            assert_eq!(fs::read(&source).unwrap(), b"source fixture");
            assert_eq!(fs::read_dir(root).unwrap().count(), 2);
        });
    }

    #[test]
    fn rejects_source_aliases_and_destinations_that_appear_after_selection() {
        in_test_folder("collision", |root| {
            let source = root.join("Video.mp4");
            let link = root.join("hardlink.mp4");
            fs::write(&source, b"original").unwrap();
            fs::hard_link(&source, &link).unwrap();
            assert!(CopyTarget::prepare(&source, root.join("VIDEO.MP4")).is_err());
            assert!(CopyTarget::prepare(&source, link.clone()).is_err());
            let destination = root.join("new.mp4");
            let target = CopyTarget::prepare(&source, destination.clone()).unwrap();
            fs::write(&destination, b"late arrival").unwrap();
            assert!(save_copy(&source, target, false).is_err());
            assert_eq!(fs::read(&destination).unwrap(), b"late arrival");
            let confirmed = CopyTarget::prepare(&source, destination.clone()).unwrap();
            fs::rename(&destination, root.join("old.mp4")).unwrap();
            fs::write(&destination, b"different file").unwrap();
            assert!(save_copy(&source, confirmed, true).is_err());
            assert_eq!(fs::read(&destination).unwrap(), b"different file");
            assert_eq!(fs::read(&link).unwrap(), b"original");
            assert_eq!(fs::read(&source).unwrap(), b"original");
        });
    }
}
