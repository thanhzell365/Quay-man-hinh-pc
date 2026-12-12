use super::{ComPtr, Guid, HResult, IID_AUDIO_CLIENT, Object, Unknown, check};
use std::ffi::c_char;
use std::io;
use std::mem::size_of;
use std::ptr::{addr_of, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

const IID_IUNKNOWN: Guid = Guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_IAGILE_OBJECT: Guid =
    Guid(0x94ea2b94, 0xe9cc, 0x49e0, [0xc0, 0xff, 0xee, 0x64, 0xca, 0x8f, 0x5b, 0x90]);
const IID_COMPLETION_HANDLER: Guid =
    Guid(0x41d949ab, 0x9862, 0x444a, [0x80, 0xf6, 0xc2, 0x61, 0x33, 0x4d, 0xa5, 0xeb]);
const E_POINTER: HResult = 0x8000_4003_u32 as i32;
const E_NOINTERFACE: HResult = 0x8000_4002_u32 as i32;
const VT_BLOB: u16 = 65;
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);
const CANCELLATION_INTERVAL: Duration = Duration::from_millis(25);

const DEVICE_PATH: &[u8] = b"VAD\\Process_Loopback\0";
const VIRTUAL_DEVICE: [u16; DEVICE_PATH.len()] = {
    let mut wide = [0; DEVICE_PATH.len()];
    let mut index = 0;
    while index < DEVICE_PATH.len() {
        wide[index] = DEVICE_PATH[index] as u16;
        index += 1;
    }
    wide
};

// AUDIOCLIENT_ACTIVATION_PARAMS với union ProcessLoopbackParams đang hoạt động.
#[repr(C)]
struct ActivationParams {
    activation_type: i32,
    target_pid: u32,
    process_loopback_mode: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Blob {
    size: u32,
    data: *const u8,
}

#[repr(C)]
union VariantValue {
    blob: Blob,
    // Giữ kích thước và alignment của union PROPVARIANT trên Win32 lẫn Win64.
    pair: [usize; 2],
    align: u64,
}

#[repr(C)]
struct PropVariant {
    kind: u16,
    reserved: [u16; 3],
    value: VariantValue,
}

const _: () = {
    assert!(size_of::<ActivationParams>() == 12);
    assert!(std::mem::offset_of!(PropVariant, value) == 8);
    assert!(size_of::<PropVariant>() == 8 + 2 * size_of::<usize>());
};

#[repr(C)]
struct OperationTable {
    unknown: Unknown,
    get_activate_result: unsafe extern "system" fn(Object, *mut HResult, *mut Object) -> HResult,
}

#[repr(C)]
struct CompletionTable {
    unknown: Unknown,
    activate_completed: unsafe extern "system" fn(Object, Object) -> HResult,
}

#[repr(C)]
struct Completion {
    table: &'static CompletionTable,
    refs: AtomicU32,
    completed: SyncSender<()>,
    params: ActivationParams,
    variant: PropVariant,
}

static COMPLETION_TABLE: CompletionTable = CompletionTable {
    unknown: Unknown { query_interface, add_ref, release },
    activate_completed,
};

impl Completion {
    fn allocate(pid: u32, completed: SyncSender<()>) -> ComPtr {
        const ACTIVATION_TYPE_PROCESS_LOOPBACK: i32 = 1;
        const INCLUDE_TARGET_PROCESS_TREE: i32 = 0;
        let callback = Box::into_raw(Box::new(Self {
            table: &COMPLETION_TABLE,
            refs: AtomicU32::new(1),
            completed,
            params: ActivationParams {
                activation_type: ACTIVATION_TYPE_PROCESS_LOOPBACK,
                target_pid: pid,
                process_loopback_mode: INCLUDE_TARGET_PROCESS_TREE,
            },
            variant: PropVariant { kind: VT_BLOB, reserved: [0; 3], value: VariantValue { align: 0 } },
        }));
        // Blob trỏ vào cùng allocation. COM giữ ref callback khi activation còn chạy.
        unsafe {
            (*callback).variant.value = VariantValue {
                blob: Blob { size: size_of::<ActivationParams>() as u32, data: addr_of!((*callback).params).cast() },
            };
        }
        ComPtr(callback.cast())
    }
}

unsafe extern "system" fn query_interface(this: Object, iid: *const Guid, out: *mut Object) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    let Some(iid) = (unsafe { iid.as_ref() }) else {
        return E_POINTER;
    };
    // IAgileObject là marker. Trạng thái chia sẻ chỉ gồm refcount và kênh thread-safe.
    if !matches!(*iid, IID_IUNKNOWN | IID_IAGILE_OBJECT | IID_COMPLETION_HANDLER) {
        return E_NOINTERFACE;
    }
    unsafe {
        add_ref(this);
        *out = this;
    }
    0
}

unsafe extern "system" fn add_ref(this: Object) -> u32 {
    let refs = unsafe { &(*this.cast::<Completion>()).refs };
    refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn release(this: Object) -> u32 {
    let callback = this.cast::<Completion>();
    let remaining = unsafe { (*callback).refs.fetch_sub(1, Ordering::Release) } - 1;
    if remaining == 0 {
        fence(Ordering::Acquire);
        unsafe { drop(Box::from_raw(callback)) };
    }
    remaining
}

unsafe extern "system" fn activate_completed(this: Object, _operation: Object) -> HResult {
    let completed = unsafe { &(*this.cast::<Completion>()).completed };
    // Callback chỉ báo hiệu. Operation và IAudioClient được đọc trên worker MTA đã gọi activation.
    let _ = completed.try_send(());
    0
}

type ActivateAsync = unsafe extern "system" fn(
    *const u16, *const Guid, *const PropVariant, Object, *mut Object,
) -> HResult;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: Object, flags: u32) -> Object;
    fn GetProcAddress(module: Object, name: *const c_char) -> Object;
    fn FreeLibrary(module: Object) -> i32;
}

fn activation_api() -> io::Result<ActivateAsync> {
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0800;
    static API: OnceLock<Option<ActivateAsync>> = OnceLock::new();
    (*API.get_or_init(|| unsafe {
        let name: Vec<u16> = "mmdevapi.dll\0".encode_utf16().collect();
        let module = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() {
            return None;
        }
        let address = GetProcAddress(module, c"ActivateAudioInterfaceAsync".as_ptr());
        if address.is_null() {
            FreeLibrary(module);
            return None;
        }
        // Giữ ref DLL đến khi tiến trình thoát vì activation có thể hoàn tất sau khi hủy chờ.
        Some(std::mem::transmute::<Object, ActivateAsync>(address))
    })).ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Windows không cung cấp ActivateAudioInterfaceAsync qua Mmdevapi.dll"))
}

pub(super) fn activate(pid: u32, cancelled: impl Fn() -> bool) -> io::Result<ComPtr> {
    let activate = activation_api()?;
    let (sender, completed) = sync_channel(1);
    let callback = Completion::allocate(pid, sender);
    let mut operation = ComPtr::default();
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    check(unsafe {
        activate(
            VIRTUAL_DEVICE.as_ptr(), &IID_AUDIO_CLIENT,
            addr_of!((*callback.0.cast::<Completion>()).variant), callback.0, &mut operation.0,
        )
    }, "ActivateAudioInterfaceAsync (process loopback)")?;
    if operation.0.is_null() {
        return Err(io::Error::other("ActivateAudioInterfaceAsync không trả giao diện operation"));
    }
    let deadline = Instant::now() + ACTIVATION_TIMEOUT;
    loop {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "ActivateAudioInterfaceAsync chưa hoàn tất sau 5 giây"));
        }
        match completed.recv_timeout(remaining.min(CANCELLATION_INTERVAL)) {
            Ok(()) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("Callback activation đã ngắt")),
        }
    }

    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut status = 0;
    let mut activated = ComPtr::default();
    check(unsafe {
        (operation.table::<OperationTable>().get_activate_result)(operation.0, &mut status, &mut activated.0)
    }, "IActivateAudioInterfaceAsyncOperation::GetActivateResult")?;
    check(status, "Kích hoạt WASAPI process loopback")?;
    if activated.0.is_null() {
        return Err(io::Error::other("GetActivateResult không trả giao diện âm thanh"));
    }
    let mut audio = ComPtr::default();
    check(unsafe {
        (activated.table::<Unknown>().query_interface)(activated.0, &IID_AUDIO_CLIENT, &mut audio.0)
    }, "QueryInterface(IAudioClient)")?;
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_holds_blob_and_can_signal_after_worker_releases_its_reference() {
        let (sender, completed) = sync_channel(1);
        let callback = Completion::allocate(123, sender);
        let mut agile = null_mut();
        unsafe {
            let table = callback.table::<CompletionTable>();
            assert_eq!((table.unknown.query_interface)(callback.0, &IID_IAGILE_OBJECT, &mut agile), 0);
            assert_eq!(agile, callback.0);
            drop(callback);
            let state = agile.cast::<Completion>();
            let blob = (*state).variant.value.blob;
            assert_eq!(blob.size, 12);
            let params = &*blob.data.cast::<ActivationParams>();
            assert_eq!((params.activation_type, params.target_pid, params.process_loopback_mode), (1, 123, 0));
            assert_eq!((COMPLETION_TABLE.activate_completed)(agile, null_mut()), 0);
            assert_eq!(completed.try_recv(), Ok(()));
            assert_eq!((COMPLETION_TABLE.unknown.release)(agile), 0);
        }
    }
}
