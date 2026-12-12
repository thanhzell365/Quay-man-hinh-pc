use super::endpoints::require_active;
use super::processes::Handle;
use super::{
    BYTES_PER_FRAME, CaptureClient, ComApartment, ComPtr, Enumerator, Flow, ProcessSupport,
    ProcessTarget, Stream, check, process_loopback,
};
use std::io;
use std::ptr::null_mut;

pub const TICKS_PER_SECOND: u64 = 10_000_000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
}

pub struct QpcClock(u64);

impl QpcClock {
    pub fn open() -> io::Result<Self> {
        let mut frequency = 0;
        if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
            return Err(io::Error::other("Không đọc được tần số đồng hồ QPC"));
        }
        Ok(Self(frequency as u64))
    }

    pub fn now(&self) -> io::Result<u64> {
        let mut counter = 0;
        if unsafe { QueryPerformanceCounter(&mut counter) } == 0 || counter < 0 {
            return Err(io::Error::other("Không đọc được đồng hồ QPC"));
        }
        Ok((counter as u128 * u128::from(TICKS_PER_SECOND) / u128::from(self.0)) as u64)
    }
}

enum Origin {
    Endpoint(ComPtr),
    Process { target: ProcessTarget, handle: Handle, event: Handle },
}

pub struct PreviewStream {
    stream: Stream,
    origin: Origin,
    started: bool,
    _apartment: ComApartment,
}

impl PreviewStream {
    pub fn open(flow: Flow, id: &[u16]) -> io::Result<Self> {
        let apartment = ComApartment::open()?;
        let device = Enumerator::open()?.device(id)?;
        let stream = Stream::open(&device, flow)?;
        Ok(Self { stream, origin: Origin::Endpoint(device), started: false, _apartment: apartment })
    }

    pub fn open_process(target: &ProcessTarget, cancelled: impl Fn() -> bool) -> io::Result<Self> {
        if let Some(reason) = ProcessSupport::detect().blocker() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, reason));
        }
        let handle = target.open()?;
        let event = Handle::event()?;
        let apartment = ComApartment::open()?;
        let audio = process_loopback::activate(target.pid, cancelled)?;
        target.require_running(&handle)?;
        let stream = Stream::open_process(audio, &event)?;
        Ok(Self {
            stream,
            origin: Origin::Process { target: target.clone(), handle, event },
            started: false,
            _apartment: apartment,
        })
    }

    pub fn start(&mut self) -> io::Result<()> {
        self.stream.start()?;
        self.started = true;
        Ok(())
    }

    pub fn stop(&mut self) -> io::Result<()> {
        if self.started {
            self.stream.stop()?;
            self.started = false;
        }
        Ok(())
    }

    pub fn check_source(&self) -> io::Result<()> {
        match &self.origin {
            Origin::Endpoint(device) => require_active(device),
            Origin::Process { target, handle, .. } => target.require_running(handle),
        }
    }

    pub fn wait_for_event(&self, millis: u32) -> io::Result<bool> {
        match &self.origin {
            Origin::Endpoint(_) => Ok(false),
            Origin::Process { event, .. } => {
                event.wait(millis)?;
                Ok(true)
            }
        }
    }

    // PCM chỉ được đọc trong lúc WASAPI cho mượn bộ đệm. Timestamp QPC tính theo 100 ns.
    pub fn read_packet(&self, consume: impl FnOnce(&[u8], u32, Option<u64>, bool)) -> io::Result<bool> {
        const DISCONTINUITY: u32 = 1;
        const SILENT: u32 = 2;
        const TIMESTAMP_ERROR: u32 = 4;
        let object = &self.stream.capture;
        unsafe {
            let capture = object.table::<CaptureClient>();
            let mut next = 0;
            check((capture.next_packet_size)(object.0, &mut next), "GetNextPacketSize")?;
            if next == 0 {
                return Ok(false);
            }
            let (mut data, mut frames, mut flags, mut qpc) = (null_mut(), 0, 0, 0);
            check((capture.get_buffer)(
                object.0, &mut data, &mut frames, &mut flags, null_mut(), &mut qpc,
            ), "IAudioCaptureClient::GetBuffer")?;
            if frames == 0 {
                return Ok(false);
            }
            let len = (frames as usize).checked_mul(BYTES_PER_FRAME).filter(|len| *len <= isize::MAX as usize);
            let silent = flags & SILENT != 0;
            let samples = match (silent, len) {
                (true, _) => Some(&[][..]),
                (false, Some(len)) if !data.is_null() => Some(std::slice::from_raw_parts(data, len)),
                _ => None,
            };
            if let Some(samples) = samples {
                consume(samples, frames, (flags & TIMESTAMP_ERROR == 0 && qpc != 0).then_some(qpc),
                    flags & DISCONTINUITY != 0);
            }
            let valid = samples.is_some();
            check((capture.release_buffer)(object.0, frames), "IAudioCaptureClient::ReleaseBuffer")?;
            if !valid {
                return Err(io::Error::other("Gói WASAPI thiếu dữ liệu PCM"));
            }
            Ok(true)
        }
    }
}

impl Drop for PreviewStream {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
