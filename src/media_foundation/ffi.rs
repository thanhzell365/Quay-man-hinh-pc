use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::marker::PhantomData;
use std::ptr::null_mut;

pub(super) type Object = *mut c_void;
pub(super) type Hr = i32;
const ATTRIBUTE_NOT_FOUND: Hr = 0xC00D36E6_u32 as Hr;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Guid(u32, u16, u16, [u8; 8]);

impl Guid {
    pub(super) const fn new(value: u128) -> Self {
        Self(
            (value >> 96) as u32,
            (value >> 80) as u16,
            (value >> 64) as u16,
            (value as u64).to_be_bytes(),
        )
    }
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Object, model: u32) -> Hr;
    fn CoUninitialize();
    pub(super) fn CoTaskMemFree(memory: Object);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: Object, flags: u32) -> Object;
    fn GetProcAddress(module: Object, name: *const c_char) -> Object;
    fn FreeLibrary(module: Object) -> i32;
}

#[link(name = "shlwapi", kind = "raw-dylib")]
unsafe extern "system" {
    pub(super) fn SHCreateStreamOnFileEx(
        path: *const u16, mode: u32, attributes: u32, create: i32, template: Object,
        stream: *mut Object,
    ) -> Hr;
}

pub(super) struct Apartment;

impl Apartment {
    pub(super) fn open() -> io::Result<Self> {
        check(unsafe { CoInitializeEx(null_mut(), 0) }, "CoInitializeEx(MTA)")?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Library(Object);

impl Library {
    fn system(name: &str) -> io::Result<Self> {
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
        let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(io::Error::other(format!("LoadLibraryExW({name}): {}", io::Error::last_os_error())));
        }
        Ok(Self(module))
    }

    fn symbol(&self, name: &CStr) -> io::Result<Object> {
        let function = unsafe { GetProcAddress(self.0, name.as_ptr()) };
        if function.is_null() {
            return Err(io::Error::other(format!(
                "GetProcAddress({}): {}", name.to_string_lossy(), io::Error::last_os_error(),
            )));
        }
        Ok(function)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

pub(super) struct Platform {
    pub(super) create_attributes: unsafe extern "system" fn(*mut Object, u32) -> Hr,
    pub(super) create_byte_stream: unsafe extern "system" fn(Object, *mut Object) -> Hr,
    pub(super) create_media_type: unsafe extern "system" fn(*mut Object) -> Hr,
    pub(super) create_sample: unsafe extern "system" fn(*mut Object) -> Hr,
    pub(super) create_memory_buffer: unsafe extern "system" fn(u32, *mut Object) -> Hr,
    pub(super) create_writer: unsafe extern "system" fn(*const u16, Object, Object, *mut Object) -> Hr,
    pub(super) create_reader: unsafe extern "system" fn(Object, Object, *mut Object) -> Hr,
    pub(super) create_camera_reader: unsafe extern "system" fn(Object, Object, *mut Object) -> Hr,
    pub(super) enum_devices: unsafe extern "system" fn(Object, *mut *mut Object, *mut u32) -> Hr,
    shutdown: unsafe extern "system" fn() -> Hr,
    _reader_writer: Library,
    _mf: Library,
    _platform: Library,
}

impl Platform {
    pub(super) fn start() -> io::Result<Self> {
        const MF_VERSION: u32 = 0x0002_0070;
        const MFSTARTUP_FULL: u32 = 0;
        // Loading here keeps the existing entry points usable when MF is unavailable.
        let platform = Library::system("mfplat.dll")?;
        let reader_writer = Library::system("mfreadwrite.dll")?;
        let mf = Library::system("mf.dll")?;
        macro_rules! function {
            ($library:ident, $name:literal) => {
                // Each destination type below is the signature of this Win32 export.
                unsafe { std::mem::transmute($library.symbol($name)?) }
            };
        }
        let startup: unsafe extern "system" fn(u32, u32) -> Hr = function!(platform, c"MFStartup");
        let create_attributes = function!(platform, c"MFCreateAttributes");
        let create_byte_stream = function!(platform, c"MFCreateMFByteStreamOnStream");
        let create_media_type = function!(platform, c"MFCreateMediaType");
        let create_sample = function!(platform, c"MFCreateSample");
        let create_memory_buffer = function!(platform, c"MFCreateMemoryBuffer");
        let create_writer = function!(reader_writer, c"MFCreateSinkWriterFromURL");
        let create_reader = function!(reader_writer, c"MFCreateSourceReaderFromByteStream");
        let create_camera_reader = function!(reader_writer, c"MFCreateSourceReaderFromMediaSource");
        let enum_devices = function!(mf, c"MFEnumDeviceSources");
        let shutdown = function!(platform, c"MFShutdown");
        check(unsafe { startup(MF_VERSION, MFSTARTUP_FULL) }, "MFStartup")?;
        Ok(Self {
            create_attributes, create_byte_stream, create_media_type, create_sample,
            create_memory_buffer, create_writer, create_reader, create_camera_reader, enum_devices,
            shutdown, _reader_writer: reader_writer, _mf: mf, _platform: platform,
        })
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        if let Err(error) = check(unsafe { (self.shutdown)() }, "MFShutdown") {
            eprintln!("{error}");
        }
    }
}

pub(super) fn check(hr: Hr, operation: &str) -> io::Result<()> {
    if hr < 0 {
        return Err(io::Error::other(format!("{operation}: HRESULT 0x{:08X}", hr as u32)));
    }
    Ok(())
}

// COM interfaces are kept on the thread that initialized the apartment.
pub(super) struct Com<V>(Object, PhantomData<V>);

impl<V> Com<V> {
    pub(super) unsafe fn from_owned(ptr: Object) -> Self {
        Self(ptr, PhantomData)
    }
    // The successful call must return one owned reference to the interface for vtable V.
    pub(super) unsafe fn receive(
        operation: &str,
        call: impl FnOnce(*mut Object) -> Hr,
    ) -> io::Result<Self> {
        unsafe { Self::receive_optional(operation, call) }?
            .ok_or_else(|| io::Error::other(format!("{operation}: thiếu giao diện COM")))
    }

    pub(super) unsafe fn receive_optional(
        operation: &str,
        call: impl FnOnce(*mut Object) -> Hr,
    ) -> io::Result<Option<Self>> {
        let mut ptr = null_mut();
        check(call(&mut ptr), operation)?;
        Ok((!ptr.is_null()).then(|| Self(ptr, PhantomData)))
    }

    pub(super) fn ptr(&self) -> Object {
        self.0
    }

    pub(super) fn vtable(&self) -> &V {
        // Every non-null COM interface pointer starts with its corresponding vtable pointer.
        unsafe { &**self.0.cast::<*const V>() }
    }

    pub(super) fn attributes(&self) -> io::Result<Com<Attributes>> {
        const IID_IMF_ATTRIBUTES: Guid = Guid::new(0x2cd2d921_c447_44a7_a13c_4adabfc247e3);
        unsafe {
            let unknown = &**self.0.cast::<*const Unknown>();
            Com::receive("QueryInterface(IMFAttributes)", |out| {
                (unknown.query_interface)(self.0, &IID_IMF_ATTRIBUTES, out)
            })
        }
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        unsafe { ((**self.0.cast::<*const Unknown>()).release)(self.0) };
    }
}

// Prefixes of the Win32 vtables in SDK order. Unused slots retain pointer width.
#[repr(C)]
pub(super) struct Unknown {
    query_interface: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> Hr,
    add_ref: usize,
    release: unsafe extern "system" fn(Object) -> u32,
}

#[repr(C)]
pub(super) struct Attributes {
    unknown: Unknown,
    before_get_u32: [usize; 4],
    get_u32: unsafe extern "system" fn(Object, *const Guid, *mut u32) -> Hr,
    get_u64: unsafe extern "system" fn(Object, *const Guid, *mut u64) -> Hr,
    get_double: usize,
    get_guid: unsafe extern "system" fn(Object, *const Guid, *mut Guid) -> Hr,
    before_allocated_string: [usize; 2],
    get_allocated_string: unsafe extern "system" fn(Object, *const Guid, *mut *mut u16, *mut u32) -> Hr,
    get_blob_size: unsafe extern "system" fn(Object, *const Guid, *mut u32) -> Hr,
    get_blob: unsafe extern "system" fn(Object, *const Guid, *mut u8, u32, *mut u32) -> Hr,
    before_set_u32: [usize; 5],
    set_u32: unsafe extern "system" fn(Object, *const Guid, u32) -> Hr,
    set_u64: unsafe extern "system" fn(Object, *const Guid, u64) -> Hr,
    set_double: usize,
    set_guid: unsafe extern "system" fn(Object, *const Guid, *const Guid) -> Hr,
    set_string: unsafe extern "system" fn(Object, *const Guid, *const u16) -> Hr,
    remaining: [usize; 7],
}

pub(super) trait HasAttributes {
    fn attrs(&self) -> &Attributes;
}

impl HasAttributes for Attributes {
    fn attrs(&self) -> &Attributes {
        self
    }
}

impl<V: HasAttributes> Com<V> {
    pub(super) fn get_string(&self, key: &Guid) -> io::Result<String> {
        let mut string = null_mut();
        let mut len = 0;
        check(unsafe {
            (self.vtable().attrs().get_allocated_string)(self.ptr(), key, &mut string, &mut len)
        }, "IMFAttributes::GetAllocatedString")?;
        if string.is_null() || len > 4096 {
            unsafe { CoTaskMemFree(string.cast()) };
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Tên thiết bị không hợp lệ"));
        }
        let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(string, len as usize) });
        unsafe { CoTaskMemFree(string.cast()) };
        Ok(value)
    }
    pub(super) fn get_u32(&self, key: &Guid) -> io::Result<Option<u32>> {
        let mut value = 0;
        let hr = unsafe { (self.vtable().attrs().get_u32)(self.ptr(), key, &mut value) };
        if hr == ATTRIBUTE_NOT_FOUND {
            return Ok(None);
        }
        check(hr, "IMFAttributes::GetUINT32")?;
        Ok(Some(value))
    }

    pub(super) fn get_u64(&self, key: &Guid) -> io::Result<Option<u64>> {
        let mut value = 0;
        let hr = unsafe { (self.vtable().attrs().get_u64)(self.ptr(), key, &mut value) };
        if hr == ATTRIBUTE_NOT_FOUND {
            return Ok(None);
        }
        check(hr, "IMFAttributes::GetUINT64")?;
        Ok(Some(value))
    }

    pub(super) fn get_guid(&self, key: &Guid) -> io::Result<Guid> {
        let mut value = Guid::default();
        check(
            unsafe { (self.vtable().attrs().get_guid)(self.ptr(), key, &mut value) },
            "IMFAttributes::GetGUID",
        )?;
        Ok(value)
    }

    pub(super) fn get_blob(&self, key: &Guid) -> io::Result<Vec<u8>> {
        let attrs = self.vtable().attrs();
        let mut size = 0;
        check(unsafe { (attrs.get_blob_size)(self.ptr(), key, &mut size) }, "IMFAttributes::GetBlobSize")?;
        if !(1..=65_536).contains(&size) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Kích thước cấu hình codec không hợp lệ"));
        }
        let mut bytes = vec![0; size as usize];
        check(
            unsafe { (attrs.get_blob)(self.ptr(), key, bytes.as_mut_ptr(), size, null_mut()) },
            "IMFAttributes::GetBlob",
        )?;
        Ok(bytes)
    }

    pub(super) fn set_u32(&self, key: &Guid, value: u32) -> io::Result<()> {
        check(unsafe { (self.vtable().attrs().set_u32)(self.ptr(), key, value) }, "IMFAttributes::SetUINT32")
    }

    pub(super) fn set_u64(&self, key: &Guid, value: u64) -> io::Result<()> {
        check(unsafe { (self.vtable().attrs().set_u64)(self.ptr(), key, value) }, "IMFAttributes::SetUINT64")
    }

    pub(super) fn set_guid(&self, key: &Guid, value: &Guid) -> io::Result<()> {
        check(unsafe { (self.vtable().attrs().set_guid)(self.ptr(), key, value) }, "IMFAttributes::SetGUID")
    }

    pub(super) fn set_string(&self, key: &Guid, value: &str) -> io::Result<()> {
        let wide: Vec<_> = value.encode_utf16().chain([0]).collect();
        check(
            unsafe { (self.vtable().attrs().set_string)(self.ptr(), key, wide.as_ptr()) },
            "IMFAttributes::SetString",
        )
    }
}

#[repr(C)]
pub(super) struct Buffer {
    unknown: Unknown,
    pub(super) lock: unsafe extern "system" fn(Object, *mut *mut u8, *mut u32, *mut u32) -> Hr,
    pub(super) unlock: unsafe extern "system" fn(Object) -> Hr,
    get_length: usize,
    pub(super) set_length: unsafe extern "system" fn(Object, u32) -> Hr,
}

#[repr(C)]
pub(super) struct Sample {
    attributes: Attributes,
    sample_flags: [usize; 2],
    pub(super) get_time: unsafe extern "system" fn(Object, *mut i64) -> Hr,
    pub(super) set_time: unsafe extern "system" fn(Object, i64) -> Hr,
    pub(super) get_duration: unsafe extern "system" fn(Object, *mut i64) -> Hr,
    pub(super) set_duration: unsafe extern "system" fn(Object, i64) -> Hr,
    before_convert_buffer: [usize; 2],
    pub(super) convert_buffer: unsafe extern "system" fn(Object, *mut Object) -> Hr,
    pub(super) add_buffer: unsafe extern "system" fn(Object, Object) -> Hr,
    before_total_length: [usize; 2],
    pub(super) total_length: unsafe extern "system" fn(Object, *mut u32) -> Hr,
}

impl HasAttributes for Sample {
    fn attrs(&self) -> &Attributes {
        &self.attributes
    }
}

#[repr(C)]
pub(super) struct SinkWriter {
    unknown: Unknown,
    pub(super) add_stream: unsafe extern "system" fn(Object, Object, *mut u32) -> Hr,
    pub(super) set_input: unsafe extern "system" fn(Object, u32, Object, Object) -> Hr,
    pub(super) begin: unsafe extern "system" fn(Object) -> Hr,
    pub(super) write: unsafe extern "system" fn(Object, u32, Object) -> Hr,
    before_finalize: [usize; 4],
    pub(super) finalize: unsafe extern "system" fn(Object) -> Hr,
}

#[repr(C)]
pub(super) struct SourceReader {
    unknown: Unknown,
    get_stream_selection: usize,
    pub(super) select: unsafe extern "system" fn(Object, u32, i32) -> Hr,
    pub(super) native_type: unsafe extern "system" fn(Object, u32, u32, *mut Object) -> Hr,
    pub(super) get_current_type: unsafe extern "system" fn(Object, u32, *mut Object) -> Hr,
    pub(super) set_current_type: unsafe extern "system" fn(Object, u32, Object, Object) -> Hr,
    set_position: usize,
    pub(super) read: unsafe extern "system" fn(Object, u32, u32, *mut u32, *mut u32, *mut i64, *mut Object) -> Hr,
}

#[repr(C)]
pub(super) struct Activate {
    pub(super) attrs: Attributes,
    pub(super) activate: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> Hr,
}

impl HasAttributes for Activate {
    fn attrs(&self) -> &Attributes { &self.attrs }
}

impl Com<SourceReader> {
    pub(super) fn select(&self, stream: u32, enabled: bool) -> io::Result<()> {
        check(
            unsafe { (self.vtable().select)(self.ptr(), stream, enabled.into()) },
            "IMFSourceReader::SetStreamSelection",
        )
    }

    pub(super) fn native_type(&self, stream: u32) -> io::Result<Option<Com<Attributes>>> {
        const INVALID_STREAM_NUMBER: Hr = 0xC00D36B3_u32 as Hr;
        unsafe {
            Com::receive_optional("IMFSourceReader::GetNativeMediaType", |out| {
                let hr = (self.vtable().native_type)(self.ptr(), stream, 0, out);
                if hr == INVALID_STREAM_NUMBER { 0 } else { hr }
            })
        }
    }
}
