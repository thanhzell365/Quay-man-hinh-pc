use std::io;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use super::ffi::{self, Activate, Apartment, Attributes, Buffer, Com, Guid, Object,
    Platform, Sample, SourceReader, Unknown, check};
use super::{FRAME_SIZE, MAJOR_TYPE, SUBTYPE, VIDEO};

const DEVICE_TYPE: Guid = Guid::new(0xc60ac5fe_252a_478f_a0ef_bc8fa5f7cad3);
const VIDEO_DEVICE: Guid = Guid::new(0x8ac3587a_4ae7_42d8_99e0_0a6013eef90f);
const FRIENDLY_NAME: Guid = Guid::new(0x60d0e559_52f8_4fa2_bbce_acdb34a8ec01);
const RGB32: Guid = Guid::new(0x00000016_0000_0010_8000_00aa00389b71);
const VIDEO_PROCESSING: Guid = Guid::new(0xfb394f3d_ccf1_42ee_bbb3_f9b845d5681d);
const DEFAULT_STRIDE: Guid = Guid::new(0x644b4e48_1e02_4516_b0eb_c01ca9d49ac6);
static CAMERA_ACTIVE: AtomicBool = AtomicBool::new(false);

struct CameraLease;

impl CameraLease {
    fn acquire() -> io::Result<Self> {
        CAMERA_ACTIVE.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| io::Error::other(
                "Webcam đang mở hoặc đang dừng; hãy chờ vài giây rồi thử lại."))?;
        Ok(Self)
    }
}

impl Drop for CameraLease {
    fn drop(&mut self) {
        CAMERA_ACTIVE.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub(crate) struct CameraFrame {
    pub size: [u32; 2],
    pub bgra: Vec<u8>,
}

#[derive(Default)]
struct CameraState {
    name: Option<String>,
    error: Option<String>,
    stage: &'static str,
}

pub(crate) struct Webcam {
    state: Arc<Mutex<CameraState>>,
    frames: Arc<Mutex<Option<CameraFrame>>>,
    stop: Arc<AtomicBool>,
}

impl Webcam {
    pub(crate) fn start(index: usize) -> io::Result<Self> {
        let lease = CameraLease::acquire()?;
        let state = Arc::new(Mutex::new(CameraState::default()));
        let frames = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (result, stopped) = (Arc::clone(&state), Arc::clone(&stop));
        let captured = Arc::clone(&frames);
        thread::Builder::new().name("studio-webcam".into()).spawn(move || {
            let _lease = lease;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                capture(index, &result, &captured, &stopped)));
            let error = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error.to_string()),
                Err(_) => Some("Luồng webcam dừng bất thường; hãy kiểm tra camera/driver.".into()),
            };
            if let Some(error) = error {
                *captured.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
                result.lock().unwrap_or_else(|poison| poison.into_inner()).error = Some(error);
            }
        })?;
        Ok(Self { state, frames, stop })
    }

    pub(crate) fn frame(&self) -> Option<CameraFrame> {
        self.frames.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    pub(crate) fn status(&self) -> String {
        let state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(error) = &state.error { return format!("Webcam lỗi: {error}"); }
        match (&state.name, self.frames.lock().unwrap_or_else(|poison| poison.into_inner()).as_ref()) {
            (Some(name), Some(_)) => format!("Webcam đang bật · {name}"),
            _ => format!("Webcam · {}", if state.stage.is_empty() {
                "đang khởi tạo…"
            } else {
                state.stage
            }),
        }
    }

    pub(crate) fn shared(&self) -> Arc<Mutex<Option<CameraFrame>>> {
        Arc::clone(&self.frames)
    }
}

impl Drop for Webcam {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn top_down_rows(source: &[u8], size: [u32; 2], stride: i32) -> Option<Vec<u8>> {
    let row = size[0] as usize * 4;
    let pitch = stride.unsigned_abs() as usize;
    if size[1] == 0 || pitch < row || pitch > row + 4096
        || source.len() < pitch.checked_mul(size[1] as usize - 1)?.checked_add(row)? {
        return None;
    }
    let mut top_down = vec![0; row * size[1] as usize];
    for y in 0..size[1] as usize {
        let from = if stride >= 0 { y } else { size[1] as usize - 1 - y };
        top_down[y * row..(y + 1) * row]
            .copy_from_slice(&source[from * pitch..from * pitch + row]);
    }
    Some(top_down)
}

fn devices(platform: &Platform) -> io::Result<Vec<Com<Activate>>> {
    let attrs: Com<Attributes> = unsafe {
        Com::receive("MFCreateAttributes(webcam)", |out| (platform.create_attributes)(out, 1))?
    };
    attrs.set_guid(&DEVICE_TYPE, &VIDEO_DEVICE)?;
    let mut array: *mut Object = null_mut();
    let mut count = 0;
    check(unsafe { (platform.enum_devices)(attrs.ptr(), &mut array, &mut count) },
        "MFEnumDeviceSources")?;
    if array.is_null() || count > 32 {
        if !array.is_null() { unsafe { ffi::CoTaskMemFree(array.cast()) }; }
        return Err(io::Error::other("Danh sách webcam không hợp lệ"));
    }
    let devices = unsafe { std::slice::from_raw_parts(array, count as usize) }
        .iter().filter(|ptr| !ptr.is_null())
        .map(|ptr| unsafe { Com::<Activate>::from_owned(*ptr) }).collect();
    unsafe { ffi::CoTaskMemFree(array.cast()) };
    Ok(devices)
}

fn capture(index: usize, output: &Mutex<CameraState>,
    frames: &Mutex<Option<CameraFrame>>, stop: &AtomicBool) -> io::Result<()> {
    let _apartment = Apartment::open()?;
    let platform = Platform::start()?;
    output.lock().unwrap().stage = "đang liệt kê thiết bị…";
    let devices = devices(&platform)?;
    let device = devices.get(index).ok_or_else(|| io::Error::other("Chưa tìm thấy webcam phù hợp"))?;
    let name = device.get_string(&FRIENDLY_NAME).unwrap_or_else(|_| format!("Webcam {}", index + 1));
    output.lock().unwrap().stage = "đang kích hoạt thiết bị…";
    let media_source: Com<Unknown> = unsafe {
        Com::receive("IMFActivate::ActivateObject", |out|
            (device.vtable().activate)(device.ptr(),
                &Guid::new(0x279a808d_aec7_40c8_9c6b_a6b492c78a66), out))?
    };
    let reader_attrs: Com<Attributes> = unsafe {
        Com::receive("MFCreateAttributes(reader)", |out| (platform.create_attributes)(out, 1))?
    };
    reader_attrs.set_u32(&VIDEO_PROCESSING, 1)?;
    output.lock().unwrap().stage = "đang tạo bộ đọc hình…";
    let reader: Com<SourceReader> = unsafe {
        Com::receive("MFCreateSourceReaderFromMediaSource", |out|
            (platform.create_camera_reader)(media_source.ptr(), reader_attrs.ptr(), out))?
    };
    let mut selected = None;
    for n in 0..32 {
        let mut ptr = null_mut();
        let hr = unsafe { (reader.vtable().native_type)(reader.ptr(), 0, n, &mut ptr) };
        if hr < 0 { break; }
        let native: Com<Attributes> = unsafe { Com::from_owned(ptr) };
        if let Some(packed) = native.get_u64(&FRAME_SIZE)? {
            let size = [(packed >> 32) as u32, packed as u32];
            if size[0] > 0 && size[1] > 0 && size[0] <= 1280 && size[1] <= 720 {
                selected = Some(size);
                break;
            }
        }
    }
    let size = selected.ok_or_else(|| io::Error::other("Webcam thiếu chế độ hình tối đa 1280 × 720"))?;
    output.lock().unwrap().stage = "đang chọn định dạng RGB32…";
    let media_type: Com<Attributes> = unsafe {
        Com::receive("MFCreateMediaType(webcam)", |out| (platform.create_media_type)(out))?
    };
    media_type.set_guid(&MAJOR_TYPE, &VIDEO)?;
    media_type.set_guid(&SUBTYPE, &RGB32)?;
    media_type.set_u64(&FRAME_SIZE, (u64::from(size[0]) << 32) | u64::from(size[1]))?;
    check(unsafe { (reader.vtable().set_current_type)(reader.ptr(), 0, null_mut(), media_type.ptr()) },
        "Webcam::SetCurrentMediaType(RGB32)")?;
    let current: Com<Attributes> = unsafe {
        Com::receive("Webcam::GetCurrentMediaType", |out|
            (reader.vtable().get_current_type)(reader.ptr(), 0, out))?
    };
    // MF RGB32 system-memory buffers are usually bottom-up when stride is unspecified.
    let stride = current.get_u32(&DEFAULT_STRIDE)?.map(|value| value as i32)
        .unwrap_or(-(size[0] as i32 * 4));
    let row = size[0] as usize * 4;
    let stride_bytes = stride.unsigned_abs() as usize;
    if stride_bytes < row || stride_bytes > row + 4096 {
        return Err(io::Error::other("Bước dòng webcam không hợp lệ"));
    }
    {
        let mut state = output.lock().unwrap();
        state.name = Some(name);
        state.stage = "đang chờ khung hình đầu tiên…";
    }
    while !stop.load(Ordering::Acquire) {
        let mut flags = 0_u32;
        let mut sample = null_mut();
        check(unsafe { (reader.vtable().read)(reader.ptr(), 0, 0, null_mut(), &mut flags,
            null_mut(), &mut sample) }, "Webcam::ReadSample")?;
        if flags & 2 != 0 { return Err(io::Error::other("Webcam đã đóng luồng")); }
        if sample.is_null() { continue; }
        let sample: Com<Sample> = unsafe { Com::from_owned(sample) };
        let buffer: Com<Buffer> = unsafe {
            Com::receive("IMFSample::ConvertToContiguousBuffer", |out|
                (sample.vtable().convert_buffer)(sample.ptr(), out))?
        };
        let mut bytes: *mut u8 = null_mut();
        let mut length = 0_u32;
        check(unsafe { (buffer.vtable().lock)(buffer.ptr(), &mut bytes, null_mut(), &mut length) },
            "Webcam::IMFMediaBuffer::Lock")?;
        let expected = stride_bytes * (size[1] as usize - 1) + row;
        let frame = if length as usize >= expected && !bytes.is_null() {
            let source = unsafe { std::slice::from_raw_parts(bytes, expected) };
            top_down_rows(source, size, stride)
        } else { None };
        check(unsafe { (buffer.vtable().unlock)(buffer.ptr()) }, "Webcam::IMFMediaBuffer::Unlock")?;
        if let Some(bgra) = frame {
            *frames.lock().unwrap() = Some(CameraFrame { size, bgra });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_stride_respects_orientation_and_padding() {
        let bottom_up = [[10u8; 8], [20u8; 8]].concat();
        assert_eq!(top_down_rows(&bottom_up, [2, 2], -8).unwrap(),
            [[20u8; 8], [10u8; 8]].concat());
        assert_eq!(top_down_rows(&bottom_up, [2, 2], 8).unwrap(), bottom_up);
        let padded = [&[10u8; 8][..], &[0u8; 4][..], &[20u8; 8][..]].concat();
        assert_eq!(top_down_rows(&padded, [2, 2], 12).unwrap(),
            [[10u8; 8], [20u8; 8]].concat());
        assert!(top_down_rows(&padded[..10], [2, 2], 12).is_none());
    }

    #[test]
    fn camera_rejects_second_open_until_first_worker_exits() {
        let lease = CameraLease::acquire().unwrap();
        assert!(CameraLease::acquire().is_err());
        drop(lease);
        assert!(CameraLease::acquire().is_ok());
    }

    #[test]
    #[ignore = "reads webcam device names only; does not activate or capture"]
    fn enumerate_camera_names_without_opening_camera() {
        let _apartment = Apartment::open().unwrap();
        let platform = Platform::start().unwrap();
        let names = devices(&platform).unwrap().into_iter()
            .map(|device| device.get_string(&FRIENDLY_NAME).unwrap_or_default())
            .collect::<Vec<_>>();
        println!("Webcam có sẵn (chưa bật): {names:?}");
    }

    #[test]
    #[ignore = "activates webcam briefly; prints only status, never saves frames"]
    fn camera_starts_without_recording() {
        let camera = Webcam::start(0).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while camera.frame().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let status = camera.status();
        assert!(camera.frame().is_some(), "{status}");
        let frame = camera.frame().unwrap();
        let mut preview = vec![0; 640 * 360 * 4];
        for shape in [crate::effects::CameraShape::Circle,
            crate::effects::CameraShape::RoundedSquare] {
            crate::effects::webcam_pip(&mut preview, [640, 360], &frame, shape,
                crate::effects::CameraCorner::BottomRight);
        }
        println!("Webcam trả khung hình; không lưu ảnh.");
        drop(camera);
    }
}
