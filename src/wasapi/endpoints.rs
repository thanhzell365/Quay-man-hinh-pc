use super::{
    CoCreateInstance, ComApartment, ComPtr, Guid, HResult, IID_MM_DEVICE_ENUMERATOR,
    MM_DEVICE_ENUMERATOR, Object, Unknown, check,
};
use std::io;
use std::ptr::null_mut;

const DEVICE_ACTIVE: u32 = 1;
const VT_LPWSTR: u16 = 31;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Flow {
    Render = 0,
    Capture = 1,
}

#[derive(Clone)]
pub struct Endpoint {
    // ID opaque do MMDevice trả về, gồm cả NUL để truyền lại nguyên dạng.
    pub id: Vec<u16>,
    pub name: String,
}

pub struct EndpointCatalog {
    pub endpoints: Vec<Endpoint>,
    pub default_id: Option<Vec<u16>>,
}

#[repr(C)]
pub(super) struct DeviceEnumerator {
    unknown: Unknown,
    enum_audio_endpoints: unsafe extern "system" fn(Object, i32, u32, *mut Object) -> HResult,
    get_default: unsafe extern "system" fn(Object, i32, i32, *mut Object) -> HResult,
    get_device: unsafe extern "system" fn(Object, *const u16, *mut Object) -> HResult,
}

#[repr(C)]
struct DeviceCollection {
    unknown: Unknown,
    count: unsafe extern "system" fn(Object, *mut u32) -> HResult,
    item: unsafe extern "system" fn(Object, u32, *mut Object) -> HResult,
}

#[repr(C)]
pub(super) struct Device {
    unknown: Unknown,
    pub(super) activate: unsafe extern "system" fn(Object, *const Guid, u32, Object, *mut Object) -> HResult,
    open_property_store: unsafe extern "system" fn(Object, u32, *mut Object) -> HResult,
    get_id: unsafe extern "system" fn(Object, *mut *mut u16) -> HResult,
    get_state: unsafe extern "system" fn(Object, *mut u32) -> HResult,
}

#[repr(C)]
struct PropertyKey {
    format: Guid,
    id: u32,
}

const FRIENDLY_NAME: PropertyKey = PropertyKey {
    format: Guid(0xa45c254e, 0xdf1c, 0x4efd, [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0]),
    id: 14,
};

#[repr(C)]
union VariantValue {
    wide: *const u16,
    pair: [usize; 2],
    align: u64,
}

#[repr(C)]
struct PropVariant {
    kind: u16,
    reserved: [u16; 3],
    value: VariantValue,
}

impl Drop for PropVariant {
    fn drop(&mut self) {
        unsafe { PropVariantClear(self) };
    }
}

#[repr(C)]
struct PropertyStore {
    unknown: Unknown,
    count: usize,
    at: usize,
    get_value: unsafe extern "system" fn(Object, *const PropertyKey, *mut PropVariant) -> HResult,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(memory: Object);
    fn PropVariantClear(value: *mut PropVariant) -> HResult;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn lstrlenW(text: *const u16) -> i32;
}

struct DeviceId(*mut u16);

impl Drop for DeviceId {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(self.0.cast()) };
    }
}

pub(super) struct Enumerator(ComPtr);

impl Enumerator {
    pub(super) fn open() -> io::Result<Self> {
        let mut enumerator = ComPtr::default();
        check(unsafe {
            CoCreateInstance(
                &MM_DEVICE_ENUMERATOR, null_mut(), 1, &IID_MM_DEVICE_ENUMERATOR, &mut enumerator.0,
            )
        }, "MMDeviceEnumerator")?;
        Ok(Self(enumerator))
    }

    pub(super) fn default_device(&self, flow: Flow) -> io::Result<ComPtr> {
        let mut device = ComPtr::default();
        check(unsafe {
            (self.0.table::<DeviceEnumerator>().get_default)(self.0.0, flow as i32, 0, &mut device.0)
        }, "Endpoint mặc định Windows")?;
        Ok(device)
    }

    pub(super) fn device(&self, id: &[u16]) -> io::Result<ComPtr> {
        let mut device = ComPtr::default();
        check(unsafe {
            (self.0.table::<DeviceEnumerator>().get_device)(self.0.0, id.as_ptr(), &mut device.0)
        }, "Không tìm thấy endpoint đã chọn")?;
        require_active(&device)?;
        Ok(device)
    }

    fn catalog(&self, flow: Flow) -> io::Result<EndpointCatalog> {
        unsafe {
            let mut collection = ComPtr::default();
            check((self.0.table::<DeviceEnumerator>().enum_audio_endpoints)(
                self.0.0, flow as i32, DEVICE_ACTIVE, &mut collection.0,
            ), "EnumAudioEndpoints")?;
            let table = collection.table::<DeviceCollection>();
            let mut count = 0;
            check((table.count)(collection.0, &mut count), "IMMDeviceCollection::GetCount")?;
            let mut endpoints = Vec::with_capacity(count as usize);
            for index in 0..count {
                let mut device = ComPtr::default();
                check((table.item)(collection.0, index, &mut device.0), "IMMDeviceCollection::Item")?;
                let id = read_id(&device)?;
                let name = friendly_name(&device).unwrap_or_else(|| "Thiết bị không có tên".into());
                endpoints.push(Endpoint { id, name });
            }
            endpoints.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
            let mut remaining = endpoints.as_mut_slice();
            while let Some((first, rest)) = remaining.split_first_mut() {
                let duplicates = rest.partition_point(|endpoint| endpoint.name == first.name);
                if duplicates != 0 {
                    for (index, endpoint) in std::iter::once(first).chain(&mut rest[..duplicates]).enumerate() {
                        endpoint.name = format!("{} [{}]", endpoint.name, index + 1);
                    }
                }
                remaining = &mut rest[duplicates..];
            }
            let default_id = self.default_device(flow).and_then(|device| read_id(&device)).ok();
            Ok(EndpointCatalog { endpoints, default_id })
        }
    }
}

pub(super) fn require_active(device: &ComPtr) -> io::Result<()> {
    let mut state = 0;
    check(unsafe { (device.table::<Device>().get_state)(device.0, &mut state) }, "IMMDevice::GetState")?;
    if state != DEVICE_ACTIVE {
        return Err(io::Error::other(format!("Endpoint đã chọn không còn hoạt động (0x{state:X})")));
    }
    Ok(())
}

fn read_id(device: &ComPtr) -> io::Result<Vec<u16>> {
    let mut id = DeviceId(null_mut());
    unsafe {
        check((device.table::<Device>().get_id)(device.0, &mut id.0), "IMMDevice::GetId")?;
        if id.0.is_null() {
            return Err(io::Error::other("Windows không trả ID endpoint"));
        }
        Ok(std::slice::from_raw_parts(id.0, lstrlenW(id.0) as usize + 1).to_vec())
    }
}

fn friendly_name(device: &ComPtr) -> Option<String> {
    let mut store = ComPtr::default();
    // PROPVARIANT rỗng (VT_EMPTY) trước khi IPropertyStore điền giá trị.
    let mut value: PropVariant = unsafe { std::mem::zeroed() };
    unsafe {
        check((device.table::<Device>().open_property_store)(device.0, 0, &mut store.0), "OpenPropertyStore").ok()?;
        check((store.table::<PropertyStore>().get_value)(store.0, &FRIENDLY_NAME, &mut value), "FriendlyName").ok()?;
        if value.kind != VT_LPWSTR || value.value.wide.is_null() {
            return None;
        }
        let len = lstrlenW(value.value.wide) as usize;
        (len > 0).then(|| String::from_utf16_lossy(std::slice::from_raw_parts(value.value.wide, len)))
    }
}

pub fn enumerate() -> [Result<EndpointCatalog, String>; 2] {
    let apartment = ComApartment::open();
    match apartment.as_ref().map_err(|error| error.to_string()).and_then(|_| {
        Enumerator::open().map_err(|error| error.to_string())
    }) {
        Ok(enumerator) => [Flow::Render, Flow::Capture].map(|flow| {
            enumerator.catalog(flow).map_err(|error| error.to_string())
        }),
        Err(error) => [Err(error.clone()), Err(error)],
    }
}
