use super::*;
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().canonicalize().unwrap();
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("quay-storage-test-{}-{timestamp}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{}: {error}", path.display()),
            }
        }
    }

    fn session(&self) -> PathBuf {
        self.0.join("Phiên thử")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn validate(path: &Path) -> io::Result<()> {
    if fs::read(path)? == b"test media" {
        return Ok(());
    }
    Err(invalid_data(path, "Dữ liệu thử không hợp lệ"))
}

fn write_segment(session: &mut Session) -> FinalizedSegment {
    session.write_segment(|path| fs::write(path, b"test media"), validate).unwrap()
}

#[test]
fn publishes_only_after_close_and_validation_and_replaces_manifest() {
    let temp = TestDir::new();
    let folder = temp.session();
    let mut session = Session::create(&folder).unwrap();
    let first = write_segment(&mut session);
    assert!(first.manifest_error.is_none());

    let manifest = folder.join(MANIFEST);
    let previous_manifest = fs::read(&manifest).unwrap();
    let final_path = folder.join("segment-00000000000000000002.mp4");
    let partial_path = folder.join("segment-00000000000000000002.mp4.partial");
    let result = session.write_segment(
        |path| {
            assert_eq!(path, partial_path);
            assert!(!final_path.exists());
            assert_eq!(fs::read(&manifest)?, previous_manifest);
            fs::write(path, b"test media")
        },
        |path| {
            assert!(!final_path.exists());
            assert_eq!(fs::read(&manifest)?, previous_manifest);
            validate(path)
        },
    ).unwrap();

    assert_eq!(result.segment, Segment { number: 2, path: final_path });
    assert!(result.manifest_error.is_none());
    assert!(!partial_path.exists());
    validate(&result.segment.path).unwrap();
    assert_eq!(fs::read_to_string(&manifest).unwrap(), concat!(
        "quay-man-hinh manifest v1\n",
        "segment-00000000000000000001.mp4\n",
        "segment-00000000000000000002.mp4\n",
    ));
    assert!(!folder.join("manifest-00000000000000000002.tmp").exists());
}

#[test]
fn failed_or_unclosed_writes_and_invalid_media_remain_partial() {
    let temp = TestDir::new();
    let folder = temp.session();
    let mut session = Session::create(&folder).unwrap();
    assert!(session.write_segment(|path| {
        fs::write(path, b"unfinished")?;
        Err(io::Error::other("writer close failed"))
    }, |_| panic!("validator after failed writer")).is_err());

    let open_writer = RefCell::new(None);
    assert!(session.write_segment(|path| {
        let mut file = OpenOptions::new().write(true).open(path)?;
        file.write_all(b"test media")?;
        open_writer.replace(Some(file));
        Ok(())
    }, |_| panic!("validator while writer is open")).is_err());
    drop(open_writer);

    assert!(session.write_segment(|path| fs::write(path, b"invalid"), validate).is_err());
    let recovery = recover(&folder, |_| panic!("validator for partial file")).unwrap();
    assert!(recovery.finalized.is_empty());
    assert!(recovery.rejected.is_empty());
    assert_eq!(recovery.partials.len(), 3);
    assert_eq!(fs::read(&recovery.partials[0]).unwrap(), b"unfinished");
    assert_eq!(fs::read(&recovery.partials[1]).unwrap(), b"test media");
    assert_eq!(fs::read(&recovery.partials[2]).unwrap(), b"invalid");
    assert!(!folder.join(MANIFEST).exists());
}

#[test]
fn manifest_failure_after_rename_preserves_committed_segments() {
    let temp = TestDir::new();
    let folder = temp.session();
    let mut session = Session::create(&folder).unwrap();
    let first = write_segment(&mut session);
    assert!(first.manifest_error.is_none());
    let manifest = folder.join(MANIFEST);
    let old_manifest = fs::read(&manifest).unwrap();
    let read_handle = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&manifest).unwrap();
    let second = write_segment(&mut session);
    assert!(second.manifest_error.is_some());
    assert_eq!(fs::read(&manifest).unwrap(), old_manifest);
    assert_eq!(recover(&folder, validate).unwrap().finalized, vec![first.segment, second.segment]);
    drop(read_handle);

    let third = write_segment(&mut session);
    assert!(third.manifest_error.is_none());
    assert_eq!(third.segment.number, 3);
    assert_eq!(fs::read_to_string(&manifest).unwrap().lines().count(), 4);
}

#[test]
fn recovery_is_sorted_and_idempotent_with_missing_or_corrupt_manifest() {
    let temp = TestDir::new();
    let folder = temp.session();
    let session = Session::create(&folder).unwrap();
    for (name, contents) in [
        ("segment-00000000000000000009.mp4", &b"test media"[..]),
        ("segment-00000000000000000002.mp4", &b"test media"[..]),
        ("segment-00000000000000000003.mp4", &b"bad media"[..]),
        ("segment-00000000000000000012.mp4.partial", &b"test media"[..]),
        ("segment-00000000000000000004.mp4.extra", &b"test media"[..]),
        ("segment-4.mp4", &b"test media"[..]),
    ] {
        fs::write(folder.join(name), contents).unwrap();
    }
    let manifest = folder.join(MANIFEST);
    for corrupt in [false, true, true] {
        if corrupt && !manifest.exists() {
            fs::write(&manifest, [0xff, 0xfe, 0x01]).unwrap();
        }
        let found = recover(&folder, validate).unwrap();
        assert_eq!(found.finalized.iter().map(|segment| segment.number).collect::<Vec<_>>(), [2, 9]);
        assert_eq!(found.rejected.len(), 1);
        assert_eq!(found.rejected[0].0.number, 3);
        assert_eq!(found.partials, vec![folder.join("segment-00000000000000000012.mp4.partial")]);
        assert_eq!(fs::read(&found.partials[0]).unwrap(), b"test media");
        if corrupt {
            assert_eq!(fs::read(&manifest).unwrap(), [0xff, 0xfe, 0x01]);
        } else {
            assert!(!manifest.exists());
        }
    }
    drop(session);
    let mut session = Session::open(&folder).unwrap();
    assert_eq!(write_segment(&mut session).segment.number, 13);
}

#[test]
fn refuses_to_claim_an_existing_folder_or_overwrite_media() {
    let temp = TestDir::new();
    let folder = temp.session();
    let existing = temp.0.join("existing");
    fs::create_dir(&existing).unwrap();
    let old_video = existing.join("video.mp4");
    fs::write(&old_video, b"existing video").unwrap();
    assert_eq!(Session::create(&existing).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert!(Session::open(&existing).is_err());
    assert!(!existing.join(LOCK).exists());
    assert_eq!(fs::read(&old_video).unwrap(), b"existing video");

    let mut session = Session::create(&folder).unwrap();
    let old_partial = folder.join("segment-00000000000000000001.mp4.partial");
    fs::write(&old_partial, b"old partial").unwrap();
    let error = session.write_segment(|_| panic!("occupied staging path"), validate).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&old_partial).unwrap(), b"old partial");

    let old_final = folder.join("segment-00000000000000000002.mp4");
    fs::write(&old_final, b"old final").unwrap();
    assert!(session.write_segment(|path| fs::write(path, b"test media"), validate).is_err());
    assert_eq!(fs::read(&old_final).unwrap(), b"old final");
    assert_eq!(fs::read(folder.join("segment-00000000000000000002.mp4.partial")).unwrap(), b"test media");
}

#[test]
fn excludes_competing_writers_and_reports_stale_lock_without_removing_it() {
    let temp = TestDir::new();
    let folder = temp.session();
    let mut first = Session::create(&folder).unwrap();
    let written = write_segment(&mut first);
    let lock = folder.join(LOCK);
    assert_eq!(Session::open(&folder).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert!(lock.exists());
    drop(first);
    assert!(!lock.exists());
    drop(Session::open(&folder).unwrap());

    fs::write(&lock, b"stale lock").unwrap();
    let error = Session::open(&folder).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(error.to_string().contains("stale lock"));
    assert_eq!(recover(&folder, validate).unwrap().finalized, vec![written.segment]);
    assert_eq!(fs::read(&lock).unwrap(), b"stale lock");
}

#[test]
fn rejects_traversal_and_windows_path_aliases() {
    let temp = TestDir::new();
    fs::create_dir(temp.0.join("child")).unwrap();
    // PathBuf::join normalizes `..` when the base has a verbatim Windows prefix.
    let raw_path = |suffix| {
        let mut path = temp.0.clone().into_os_string();
        path.push(suffix);
        PathBuf::from(path)
    };
    for path in [
        PathBuf::new(),
        PathBuf::from(r"C:drive-relative"),
        PathBuf::from(r"\root-relative"),
        PathBuf::from(r"\\.\C:\device"),
        raw_path(r"\child\..\outside"),
        raw_path(r"\child\.. \outside"),
        temp.0.join("folder:ads"),
        temp.0.join("trailing."),
        temp.0.join("NUL.mp4"),
        temp.0.join("COM¹"),
    ] {
        assert_eq!(Session::create(&path).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{path:?}");
        assert_eq!(Session::open(&path).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{path:?}");
        assert_eq!(recover(&path, validate).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{path:?}");
    }
    assert!(!temp.0.join("outside").exists());
    assert!(Session::create(&temp.session()).is_ok());
}
