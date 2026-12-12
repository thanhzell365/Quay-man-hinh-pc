use std::ffi::c_void;
use std::io::{self, Write};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

mod endpoints;
mod preview;
mod process_loopback;
mod processes;
pub use endpoints::{Endpoint, EndpointCatalog, Flow, enumerate};
pub use preview::{PreviewStream, QpcClock, TICKS_PER_SECOND};
pub use processes::{ProcessApp, ProcessSupport, ProcessTarget, enumerate_processes};
use endpoints::{Device, Enumerator};

#[repr(C)]
#[derive(PartialEq, Eq)]
struct Guid(u32, u16, u16, [u8; 8]);

const MM_DEVICE_ENUMERATOR: Guid =
    Guid(0xbcde0395, 0xe52f, 0x467c, [0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e]);
const IID_MM_DEVICE_ENUMERATOR: Guid =
    Guid(0xa95664d2, 0x9614, 0x4f35, [0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6]);
const IID_AUDIO_CLIENT: Guid =
    Guid(0x1cb9ad4c, 0xdbfa, 0x4c32, [0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2]);
const IID_AUDIO_CAPTURE_CLIENT: Guid =
    Guid(0xc8adbd64, 0xe71e, 0x48a0, [0xa4, 0xde, 0x18, 0x5c, 0x39, 0x5c, 0xd3, 0x17]);

type Object = *mut c_void;
type HResult = i32;

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Object, model: u32) -> HResult;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: Object,
        context: u32,
        interface: *const Guid,
        object: *mut Object,
    ) -> HResult;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetProcessDPIAware() -> i32;
    fn IsProcessDPIAware() -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
}

#[repr(C, packed(2))]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    samples_per_sec: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    extra_size: u16,
}

// Các trường bỏ qua giữ nguyên vị trí phương thức trong COM vtable.
#[repr(C)]
struct Unknown {
    query_interface: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> HResult,
    add_ref: unsafe extern "system" fn(Object) -> u32,
    release: unsafe extern "system" fn(Object) -> u32,
}

#[repr(C)]
struct AudioClient {
    unknown: Unknown,
    initialize: unsafe extern "system" fn(
        Object, i32, u32, i64, i64, *const WaveFormatEx, *const Guid,
    ) -> HResult,
    before_start: [usize; 6],
    start: unsafe extern "system" fn(Object) -> HResult,
    stop: unsafe extern "system" fn(Object) -> HResult,
    reset: usize,
    set_event_handle: unsafe extern "system" fn(Object, Object) -> HResult,
    get_service: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> HResult,
}

#[repr(C)]
struct CaptureClient {
    unknown: Unknown,
    get_buffer: unsafe extern "system" fn(
        Object, *mut *mut u8, *mut u32, *mut u32, *mut u64, *mut u64,
    ) -> HResult,
    release_buffer: unsafe extern "system" fn(Object, u32) -> HResult,
    next_packet_size: unsafe extern "system" fn(Object, *mut u32) -> HResult,
}

#[derive(Default)]
struct ComPtr(Object);

impl ComPtr {
    // T phải là vtable của giao diện đã yêu cầu khi nhận con trỏ này.
    unsafe fn table<T>(&self) -> &T {
        let table = self.0.cast::<*const T>();
        unsafe { &**table }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // Mọi giao diện COM tại đây đều bắt đầu bằng IUnknown.
            unsafe { (self.table::<Unknown>().release)(self.0) };
        }
    }
}

struct ComApartment;

impl ComApartment {
    fn open() -> io::Result<Self> {
        check(unsafe { CoInitializeEx(null_mut(), 0) }, "CoInitializeEx")?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn check(hr: HResult, operation: &str) -> io::Result<()> {
    if hr < 0 {
        Err(io::Error::other(format!("{operation}: HRESULT 0x{:08X}", hr as u32)))
    } else {
        Ok(())
    }
}

pub fn primary_size() -> io::Result<String> {
    // DPI awareness chỉ áp dụng cho tiến trình prototype.
    unsafe {
        SetProcessDPIAware();
        let (width, height) = (GetSystemMetrics(0), GetSystemMetrics(1));
        if IsProcessDPIAware() == 0 || width <= 0 || height <= 0 {
            return Err(io::Error::other("Không đọc được kích thước pixel màn hình chính"));
        }
        Ok(format!("{width}x{height}"))
    }
}

pub struct Loopback {
    // Các giao diện được giải phóng trước khi đóng COM trên cùng thread.
    stream: Stream,
    _apartment: ComApartment,
}

pub const SAMPLE_RATE: u32 = 48_000;
pub const BYTES_PER_FRAME: usize = 4;

struct Stream {
    capture: ComPtr,
    audio: ComPtr,
}

const STREAM_LOOPBACK: u32 = 0x0002_0000;
const STREAM_EVENT_CALLBACK: u32 = 0x0004_0000;
const STREAM_AUTOCONVERT_PCM: u32 = 0x8000_0000;

impl Stream {
    fn open(device: &ComPtr, flow: Flow) -> io::Result<Self> {
        const CLSCTX_ALL: u32 = 23;
        const STREAM_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;

        let mut audio = ComPtr::default();
        check(unsafe {
            (device.table::<Device>().activate)(
                device.0, &IID_AUDIO_CLIENT, CLSCTX_ALL, null_mut(), &mut audio.0,
            )
        }, "IMMDevice::Activate(IAudioClient)")?;
        let mut flags = STREAM_AUTOCONVERT_PCM | STREAM_SRC_DEFAULT_QUALITY;
        if flow == Flow::Render {
            flags |= STREAM_LOOPBACK;
        }
        Self::initialize(audio, flags, 10_000_000, None)
    }

    fn open_process(audio: ComPtr, event: &processes::Handle) -> io::Result<Self> {
        let flags = STREAM_AUTOCONVERT_PCM | STREAM_LOOPBACK | STREAM_EVENT_CALLBACK;
        Self::initialize(audio, flags, 0, Some(event))
    }

    fn initialize(audio: ComPtr, flags: u32, buffer_ticks: i64, event: Option<&processes::Handle>) -> io::Result<Self> {
        const SHARED: i32 = 0;
        if audio.0.is_null() {
            return Err(io::Error::other("Windows không trả giao diện IAudioClient"));
        }
        unsafe {
            let client = audio.table::<AudioClient>();
            let format = WaveFormatEx {
                format_tag: 1,
                channels: 2,
                samples_per_sec: SAMPLE_RATE,
                avg_bytes_per_sec: SAMPLE_RATE * BYTES_PER_FRAME as u32,
                block_align: BYTES_PER_FRAME as u16,
                bits_per_sample: 16,
                extra_size: 0,
            };
            check(
                (client.initialize)(
                    audio.0, SHARED, flags,
                    buffer_ticks, 0, &format, std::ptr::null(),
                ),
                "IAudioClient::Initialize",
            )?;
            if let Some(event) = event {
                check((client.set_event_handle)(audio.0, event.raw()), "IAudioClient::SetEventHandle")?;
            }
            let mut capture = ComPtr::default();
            check(
                (client.get_service)(audio.0, &IID_AUDIO_CAPTURE_CLIENT, &mut capture.0),
                "IAudioClient::GetService(IAudioCaptureClient)",
            )?;
            if capture.0.is_null() {
                return Err(io::Error::other("Windows không trả giao diện IAudioCaptureClient"));
            }
            Ok(Self { capture, audio })
        }
    }

    fn start(&self) -> io::Result<()> {
        unsafe { check((self.audio.table::<AudioClient>().start)(self.audio.0), "IAudioClient::Start") }
    }

    fn stop(&self) -> io::Result<()> {
        unsafe { check((self.audio.table::<AudioClient>().stop)(self.audio.0), "IAudioClient::Stop") }
    }
}

impl Loopback {
    pub fn open_default() -> io::Result<Self> {
        let apartment = ComApartment::open()?;
        let enumerator = Enumerator::open()?;
        let device = enumerator.default_device(Flow::Render)?;
        let stream = Stream::open(&device, Flow::Render)?;
        Ok(Self { stream, _apartment: apartment })
    }

    pub fn write_pcm(&self, pipe: &mut impl Write) -> io::Result<()> {
        // Dừng stream kể cả khi đường ống hoặc thiết bị báo lỗi.
        self.stream.start()?;
        let result = self.copy_packets(pipe);
        result.and(self.stream.stop())
    }

    fn copy_packets(&self, pipe: &mut impl Write) -> io::Result<()> {
        const SILENT: u32 = 2;
        const DISCONTINUITY: u32 = 1;
        const TIMESTAMP_ERROR: u32 = 4;
        let mut pcm = Vec::new();
        let start = Instant::now();
        let mut last_packet = start;
        let mut frames_read = 0_u64;
        let mut discontinuities = 0_u32;
        let mut timestamp_errors = 0_u32;
        // PCM được sao chép trước khi trả bộ đệm cho WASAPI hoặc chờ ghi pipe.
        unsafe {
            let object = &self.stream.capture;
            let capture = object.table::<CaptureClient>();
            while start.elapsed() < Duration::from_secs(75) {
                let mut next = 0;
                check((capture.next_packet_size)(object.0, &mut next), "GetNextPacketSize")?;
                if next == 0 {
                    if last_packet.elapsed() >= Duration::from_secs(5) {
                        return Err(io::Error::other("WASAPI không có gói trong 5 giây. Hãy phát âm thử qua thiết bị mặc định suốt lần ghi."));
                    }
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let (mut data, mut frames, mut flags) = (null_mut(), 0, 0);
                check(
                    (capture.get_buffer)(
                        object.0, &mut data, &mut frames, &mut flags,
                        null_mut(), null_mut(),
                    ),
                    "IAudioCaptureClient::GetBuffer",
                )?;
                if frames == 0 {
                    continue;
                }
                let size = frames as usize * BYTES_PER_FRAME;
                pcm.clear();
                if flags & SILENT != 0 {
                    pcm.resize(size, 0);
                } else if !data.is_null() {
                    pcm.extend_from_slice(std::slice::from_raw_parts(data, size));
                }
                check(
                    (capture.release_buffer)(object.0, frames),
                    "IAudioCaptureClient::ReleaseBuffer",
                )?;
                if pcm.is_empty() {
                    return Err(io::Error::other("Gói WASAPI thiếu dữ liệu PCM"));
                }
                frames_read += u64::from(frames);
                discontinuities += u32::from(flags & DISCONTINUITY != 0);
                timestamp_errors += u32::from(flags & TIMESTAMP_ERROR != 0);
                last_packet = Instant::now();
                match pipe.write_all(&pcm) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                        println!(
                            "WASAPI: {frames_read} frame PCM đọc được, {discontinuities} cờ gián đoạn, {timestamp_errors} cờ lỗi timestamp"
                        );
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Err(io::Error::other("FFmpeg chưa đóng pipe sau 75 giây thu thử"))
    }
}
