//! Session storage. Directory entries are the recovery source of truth.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};

const MARKER: &str = ".quay-man-hinh-session-v1";
const LOCK: &str = "session.lock";
const MANIFEST: &str = "manifest.txt";
const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_DELETE: u32 = 4;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const ERROR_SHARING_VIOLATION: i32 = 32;
const MOVEFILE_REPLACE_EXISTING: u32 = 1;
const MOVEFILE_WRITE_THROUGH: u32 = 8;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    fn GetDiskFreeSpaceExW(path: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Segment {
    pub number: u64,
    pub path: PathBuf,
}

#[derive(Debug)]
pub(crate) struct FinalizedSegment {
    pub segment: Segment,
    /// An error here leaves the finalized segment committed and recoverable.
    pub manifest_error: Option<io::Error>,
}

#[derive(Debug, Default)]
pub(crate) struct Recovery {
    pub finalized: Vec<Segment>,
    pub partials: Vec<PathBuf>,
    pub rejected: Vec<(Segment, io::Error)>,
}

#[derive(Debug)]
pub(crate) struct Session {
    folder: PathBuf,
    last_number: u64,
    _lock: SessionLock,
}

impl Session {
    /// Creates exactly one new directory under an existing parent.
    pub(crate) fn create(folder: &Path) -> io::Result<Self> {
        let folder = session_path(folder)?;
        fs::create_dir(&folder).map_err(|error| at_path(&folder, error))?;
        let lock = SessionLock::acquire(&folder)?;
        let marker = folder.join(MARKER);
        create_new_file(&marker)?.sync_all().map_err(|error| at_path(&marker, error))?;
        Ok(Self { folder, last_number: 0, _lock: lock })
    }

    /// Resumes an app-created directory. A stale lock requires explicit intervention.
    #[cfg(test)]
    pub(crate) fn open(folder: &Path) -> io::Result<Self> {
        let folder = existing_session(folder)?;
        let lock = SessionLock::acquire(&folder)?;
        let last_number = segment_entries(&folder)?.last().map_or(0, |entry| entry.segment.number);
        Ok(Self { folder, last_number, _lock: lock })
    }

    pub(crate) fn open_for_recovery(folder: &Path) -> io::Result<Self> {
        let folder = existing_session(folder)?;
        let lock = match SessionLock::acquire(&folder) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let path = folder.join(LOCK);
                let file = OpenOptions::new().read(true).write(true)
                    .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(&path).map_err(|error| at_path(&path, error))?;
                let metadata = file.metadata().map_err(|error| at_path(&path, error))?;
                if !regular_file(&metadata) || metadata.len() != 0 {
                    return Err(invalid_data(&path, "Lock tồn dư không hợp lệ"));
                }
                // Keep the stale marker and take exclusive ownership through the open handle.
                SessionLock { remove_path: None, _file: file }
            }
            Err(error) => return Err(error),
        };
        Ok(Self { folder, last_number: 0, _lock: lock })
    }

    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    /// The writer opens the reserved empty path, finishes the container and closes all
    /// handles before returning success. The validator opens the path read-only.
    pub(crate) fn write_segment(
        &mut self,
        write_and_close: impl FnOnce(&Path) -> io::Result<()>,
        validate: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<FinalizedSegment> {
        let number = self.last_number.checked_add(1)
            .ok_or_else(|| io::Error::other("Đã hết số thứ tự đoạn của phiên"))?;
        self.last_number = number;
        let name = format!("segment-{number:020}.mp4");
        let partial = self.folder.join(format!("{name}.partial"));
        let path = self.folder.join(name);
        write_media(&partial, &path, write_and_close, validate)?;

        Ok(FinalizedSegment {
            segment: Segment { number, path },
            manifest_error: self.update_manifest(number).err(),
        })
    }

    pub(crate) fn write_export(
        &self,
        write_and_close: impl FnOnce(&Path) -> io::Result<()>,
        validate: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        self.write_export_named("joined.mp4", write_and_close, validate)
    }

    pub(crate) fn write_recovery_export(
        &self,
        write_and_close: impl FnOnce(&Path) -> io::Result<()>,
        validate: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        for attempt in 0..1000 {
            let name = if attempt == 0 { "joined.mp4".into() } else { format!("recovered-{attempt:03}.mp4") };
            let absent = |name: &str| match fs::symlink_metadata(self.folder.join(name)) {
                Ok(_) => Ok(false),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
                Err(error) => Err(error),
            };
            if absent(&name)? && absent(&format!("{name}.partial"))? {
                return self.write_export_named(&name, write_and_close, validate);
            }
        }
        Err(invalid_data(&self.folder, "Hết tên dành cho tệp phục hồi"))
    }

    fn write_export_named(
        &self,
        name: &str,
        write_and_close: impl FnOnce(&Path) -> io::Result<()>,
        validate: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        let path = self.folder.join(name);
        write_media(&self.folder.join(format!("{name}.partial")), &path, write_and_close, validate)?;
        Ok(path)
    }

    fn update_manifest(&self, number: u64) -> io::Result<()> {
        let entries = segment_entries(&self.folder)?;
        let manifest = self.folder.join(MANIFEST);
        match fs::symlink_metadata(&manifest) {
            Ok(metadata) if !regular_file(&metadata) => {
                return Err(invalid_data(&manifest, "Manifest phải là tệp thường"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(at_path(&manifest, error)),
        }

        let temporary = self.folder.join(format!("manifest-{number:020}.tmp"));
        let file = create_new_file(&temporary)?;
        let write_manifest = || -> io::Result<()> {
            writeln!(&file, "quay-man-hinh manifest v1")?;
            for entry in entries {
                if !entry.partial && entry.check_media_file().is_ok() {
                    writeln!(&file, "{}", entry.segment.path.file_name().unwrap().to_string_lossy())?;
                }
            }
            file.sync_all()
        };
        write_manifest().map_err(|error| at_path(&temporary, error))?;
        drop(file);
        rename(&temporary, &manifest, MOVEFILE_REPLACE_EXISTING)
    }
}

pub(crate) fn require_space(folder: &Path, needed: u64) -> io::Result<()> {
    let wide: Vec<_> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut())
    };
    if ok == 0 {
        return Err(at_path(folder, io::Error::last_os_error()));
    }
    if available < needed {
        return Err(at_path(folder, io::Error::new(io::ErrorKind::StorageFull,
            format!("Thiếu dung lượng. Còn {} MiB, cần khoảng {} MiB",
                available / (1024 * 1024), needed.div_ceil(1024 * 1024)))));
    }
    Ok(())
}

pub(crate) fn pending_sessions(parent: &Path) -> io::Result<Vec<PathBuf>> {
    let mut pending = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("quay-") || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if existing_session(&path).is_err() || path.join("joined.mp4").is_file() {
            continue;
        }
        let mut segments = false;
        let mut exported = false;
        for file in fs::read_dir(&path)? {
            let name = file?.file_name();
            let name = name.to_string_lossy();
            segments |= segment_name(&name).is_some_and(|(_, partial)| !partial);
            exported |= name.starts_with("recovered-") && name.ends_with(".mp4");
        }
        if segments && !exported {
            pending.push(path);
        }
    }
    pending.sort_unstable();
    Ok(pending)
}

fn write_media(
    partial: &Path,
    path: &Path,
    write_and_close: impl FnOnce(&Path) -> io::Result<()>,
    validate: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    drop(create_new_file(partial)?);
    write_and_close(partial).map_err(|error| at_path(partial, error))?;

    // Reject any writer handle still open and prevent writes during validation and commit.
    let file = OpenOptions::new().read(true).write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(partial).map_err(|error| at_path(partial, error))?;
    check_segment(partial, &file.metadata().map_err(|error| at_path(partial, error))?)?;
    validate(partial).map_err(|error| at_path(partial, error))?;
    file.sync_all().map_err(|error| at_path(partial, error))?;
    rename(partial, path, 0)
}

/// Reads the on-disk state even if a writer lock remains after a crash.
/// Manifest snapshots may lag a successful rename. Temporary files are only listed.
pub(crate) fn recover(
    folder: &Path,
    mut validate: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<Recovery> {
    let mut recovery = Recovery::default();
    for entry in segment_entries(&existing_session(folder)?)? {
        if entry.partial {
            recovery.partials.push(entry.segment.path);
            continue;
        }
        match entry.check_media_file().and_then(|()| validate(&entry.segment.path)) {
            Ok(()) => recovery.finalized.push(entry.segment),
            Err(error) => recovery.rejected.push((entry.segment, error)),
        }
    }
    Ok(recovery)
}

#[derive(Debug)]
struct SessionLock {
    remove_path: Option<PathBuf>,
    _file: File,
}

impl SessionLock {
    fn acquire(folder: &Path) -> io::Result<Self> {
        let path = folder.join(LOCK);
        loop {
            match OpenOptions::new().write(true).create_new(true)
                .share_mode(FILE_SHARE_DELETE).open(&path)
            {
                Ok(file) => return Ok(Self { remove_path: Some(path), _file: file }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(at_path(&path, error)),
            }
            match OpenOptions::new().read(true).share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&path)
            {
                Ok(_) => return Err(at_path(&path, io::Error::new(
                    io::ErrorKind::AlreadyExists, "Còn lock của phiên trước (stale lock)"))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                    return Err(at_path(&path, io::Error::new(
                        io::ErrorKind::WouldBlock, "Phiên đang có writer giữ lock")));
                }
                Err(error) => return Err(at_path(&path, error)),
            }
        }
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        // Mark for deletion while holding the handle. Process termination leaves a stale lock.
        if let Some(path) = &self.remove_path {
            let _ = fs::remove_file(path);
        }
    }
}

struct SegmentEntry {
    segment: Segment,
    partial: bool,
}

impl SegmentEntry {
    fn check_media_file(&self) -> io::Result<()> {
        let path = &self.segment.path;
        check_segment(path, &fs::symlink_metadata(path).map_err(|error| at_path(path, error))?)
    }
}

fn segment_entries(folder: &Path) -> io::Result<Vec<SegmentEntry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder).map_err(|error| at_path(folder, error))? {
        let entry = entry.map_err(|error| at_path(folder, error))?;
        if let Some((number, partial)) = entry.file_name().to_str().and_then(segment_name) {
            entries.push(SegmentEntry { segment: Segment { number, path: entry.path() }, partial });
        }
    }
    entries.sort_unstable_by_key(|entry| (entry.segment.number, entry.partial));
    Ok(entries)
}

pub(crate) fn segment_name(name: &str) -> Option<(u64, bool)> {
    let name = name.strip_prefix("segment-")?;
    let partial = name.ends_with(".partial");
    let name = name.strip_suffix(".partial").unwrap_or(name).strip_suffix(".mp4")?;
    if name.len() != 20 || !name.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = name.parse().ok()?;
    (number != 0).then_some((number, partial))
}

fn session_path(folder: &Path) -> io::Result<PathBuf> {
    let invalid = || at_path(folder, io::Error::new(io::ErrorKind::InvalidInput,
        "Đường dẫn thư mục phiên không hợp lệ"));
    for component in folder.components() {
        match component {
            Component::Prefix(prefix) if folder.is_absolute() => match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share)
                    if server.to_str().is_some_and(valid_component)
                        && share.to_str().is_some_and(valid_component) => {}
                _ => return Err(invalid()),
            },
            Component::RootDir if folder.is_absolute() => {}
            Component::CurDir => {}
            Component::Normal(name) if name.to_str().is_some_and(valid_component) => {}
            _ => return Err(invalid()),
        }
    }
    let name = folder.file_name().ok_or_else(invalid)?;
    let parent = folder.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent).map_err(|error| at_path(parent, error))?;
    Ok(parent.join(name))
}

pub(crate) fn valid_component(name: &str) -> bool {
    if name.is_empty() || name.ends_with(['.', ' '])
        || name.chars().any(|ch| ch < ' ' || "<>:\"/\\|?*".contains(ch))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|prefix| {
            matches!(stem.strip_prefix(prefix), Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
        })
}

fn existing_session(folder: &Path) -> io::Result<PathBuf> {
    let folder = session_path(folder)?;
    let metadata = fs::symlink_metadata(&folder).map_err(|error| at_path(&folder, error))?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(invalid_data(&folder, "Phiên phải là thư mục thường"));
    }
    let marker = folder.join(MARKER);
    let metadata = fs::symlink_metadata(&marker).map_err(|error| at_path(&marker, error))?;
    if !regular_file(&metadata) || metadata.len() != 0 {
        return Err(invalid_data(&marker, "Dấu nhận diện phiên không hợp lệ"));
    }
    Ok(folder)
}

fn check_segment(path: &Path, metadata: &Metadata) -> io::Result<()> {
    if !regular_file(metadata) || metadata.len() == 0 {
        return Err(invalid_data(path, "Đoạn phải là tệp thường có dữ liệu"));
    }
    Ok(())
}

fn regular_file(metadata: &Metadata) -> bool {
    metadata.is_file() && !is_reparse_point(metadata)
}

fn is_reparse_point(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn create_new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path).map_err(|error| at_path(path, error))
}

fn rename(source: &Path, destination: &Path, flags: u32) -> io::Result<()> {
    let source_wide: Vec<_> = source.as_os_str().encode_wide().chain([0]).collect();
    let destination_wide: Vec<_> = destination.as_os_str().encode_wide().chain([0]).collect();
    // Paths are absolute, NUL-free and in the same directory. The flags disallow copying.
    if unsafe { MoveFileExW(source_wide.as_ptr(), destination_wide.as_ptr(), flags | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(at_path(destination, io::Error::last_os_error()));
    }
    Ok(())
}

pub(crate) fn publish_copy(temporary: &Path, destination: &Path, replace: bool) -> io::Result<()> {
    rename(temporary, destination, if replace { MOVEFILE_REPLACE_EXISTING } else { 0 })
}

fn invalid_data(path: &Path, message: &str) -> io::Error {
    at_path(path, io::Error::new(io::ErrorKind::InvalidData, message))
}

fn at_path(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

#[cfg(test)]
#[path = "storage/tests.rs"]
mod tests;
