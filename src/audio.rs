use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::wasapi::{
    BYTES_PER_FRAME, Endpoint, Flow, PreviewStream, ProcessTarget, QpcClock, SAMPLE_RATE,
    TICKS_PER_SECOND,
};

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const LEVEL_INTERVAL: Duration = Duration::from_millis(50);
const DEVICE_INTERVAL: Duration = Duration::from_millis(500);
const STABLE_DURATION: Duration = Duration::from_secs(5);
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(250), Duration::from_millis(500),
    Duration::from_secs(1), Duration::from_secs(2),
];
const METER_WINDOW: u64 = TICKS_PER_SECOND / 10;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Opening,
    Active(f32),
    Retrying { error: String, attempt: usize, total: usize },
    Failed(String),
    Stopping,
}

struct Shared {
    cancelled: AtomicBool,
    status: Mutex<Status>,
    warning: Mutex<Option<String>>,
}

impl Shared {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn report(&self, status: Status) {
        *self.status.lock().unwrap() = status;
    }

    fn wait(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while !self.cancelled() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::park_timeout(remaining);
        }
    }
}

pub struct TestWorker {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

#[derive(Clone)]
pub enum Source {
    Endpoint(Flow, Endpoint),
    Process(ProcessTarget),
}

impl Source {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Endpoint(_, endpoint) => endpoint.name.clone(),
            Self::Process(target) => target.label(),
        }
    }
}

pub(crate) struct Packet {
    pub start: u64,
    pub frames: u32,
    pub pcm: Vec<u8>,
}

impl TestWorker {
    pub fn start(source: Source) -> io::Result<Self> {
        Self::spawn(source, None)
    }

    pub(crate) fn record(source: Source, packets: SyncSender<Packet>) -> io::Result<Self> {
        Self::spawn(source, Some(packets))
    }

    fn spawn(source: Source, packets: Option<SyncSender<Packet>>) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            cancelled: AtomicBool::new(false), status: Mutex::new(Status::Opening), warning: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        let name = match &source {
            Source::Endpoint(Flow::Render, _) => "wasapi-loopback",
            Source::Endpoint(Flow::Capture, _) => "wasapi-microphone",
            Source::Process(_) => "wasapi-process",
        };
        let thread = thread::Builder::new().name(name.into()).spawn(move || run(source, &worker, packets.as_ref()))?;
        Ok(Self { shared, thread })
    }

    pub fn busy(&self) -> bool {
        !self.thread.is_finished()
    }

    pub fn stop(&self) {
        self.shared.cancelled.store(true, Ordering::Release);
        self.thread.thread().unpark();
    }

    pub fn status(&self) -> Status {
        let busy = self.busy();
        if self.shared.cancelled() {
            return if busy { Status::Stopping } else { Status::Idle };
        }
        let status = self.shared.status.lock().unwrap().clone();
        if !busy && !matches!(status, Status::Failed(_)) {
            return Status::Failed("Luồng kiểm tra âm thanh đã dừng bất ngờ".into());
        }
        status
    }

    pub(crate) fn warning(&self) -> Option<String> {
        self.shared.warning.lock().unwrap().clone()
    }
}

impl Drop for TestWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct Retry {
    attempts: usize,
    connected_at: Option<Instant>,
}

impl Retry {
    fn failed(&mut self, now: Instant) -> Option<(usize, Duration)> {
        if self.connected_at.take().is_some_and(|at| now.duration_since(at) >= STABLE_DURATION) {
            self.attempts = 0;
        }
        let delay = *RETRY_DELAYS.get(self.attempts)?;
        self.attempts += 1;
        Some((self.attempts, delay))
    }
}

fn run(source: Source, shared: &Shared, packets: Option<&SyncSender<Packet>>) {
    let clock = match QpcClock::open() {
        Ok(clock) => clock,
        Err(error) => {
            shared.report(Status::Failed(error.to_string()));
            return;
        }
    };
    let mut retry = Retry::default();
    while !shared.cancelled() {
        let Err(error) = monitor(&source, &clock, &mut retry, shared, packets) else { return; };
        if shared.cancelled() {
            if packets.is_some() {
                *shared.warning.lock().unwrap() = Some(format!("Lỗi khi dừng nguồn âm: {error}"));
            }
            return;
        }
        if packets.is_some() {
            *shared.warning.lock().unwrap() = Some(error.to_string());
        }
        if error.kind() == io::ErrorKind::Unsupported
            || packets.is_none() && error.kind() == io::ErrorKind::TimedOut
        {
            shared.report(Status::Failed(error.to_string()));
            return;
        }
        let error = error.to_string();
        let Some((attempt, delay)) = retry.failed(Instant::now()) else {
            shared.report(Status::Failed(error));
            return;
        };
        shared.report(Status::Retrying { error, attempt, total: RETRY_DELAYS.len() });
        shared.wait(delay);
    }
}

fn monitor(
    source: &Source, clock: &QpcClock, retry: &mut Retry, shared: &Shared,
    packets: Option<&SyncSender<Packet>>,
) -> io::Result<()> {
    let opening = match source {
        Source::Endpoint(flow, endpoint) => PreviewStream::open(*flow, &endpoint.id),
        Source::Process(target) => PreviewStream::open_process(target, || shared.cancelled()),
    };
    if shared.cancelled() {
        return Ok(());
    }
    let mut stream = opening?;
    stream.check_source()?;
    stream.start()?;
    let now = Instant::now();
    retry.connected_at = Some(now);
    shared.report(Status::Active(0.0));
    let mut meter = Meter::default();
    let mut seen_packet = false;
    let mut check_at = now + DEVICE_INTERVAL;
    let mut report_at = now + LEVEL_INTERVAL;
    while !shared.cancelled() {
        let now = Instant::now();
        if now >= check_at {
            stream.check_source()?;
            check_at = now + DEVICE_INTERVAL;
        }
        let qpc = clock.now()?;
        // Giới hạn số gói mỗi lượt để luôn quay lại kiểm tra dừng và trạng thái thiết bị.
        for _ in 0..32 {
            if shared.cancelled() || !stream.read_packet(|pcm, frames, stamp, discontinuity| {
                receive_packet(shared, packets, &mut meter, &mut seen_packet,
                    pcm, frames, stamp, discontinuity, qpc);
            })? {
                break;
            }
        }
        if now >= report_at {
            shared.report(Status::Active(meter.level(qpc)));
            report_at = now + LEVEL_INTERVAL;
        }
        if !shared.cancelled() && !stream.wait_for_event(POLL_INTERVAL.as_millis() as u32)? {
            shared.wait(POLL_INTERVAL);
        }
    }
    if packets.is_some() {
        stream.stop()?;
        let qpc = clock.now()?;
        for _ in 0..128 {
            if !stream.read_packet(|pcm, frames, stamp, discontinuity| {
                receive_packet(shared, packets, &mut meter, &mut seen_packet,
                    pcm, frames, stamp, discontinuity, qpc);
            })? {
                return Ok(());
            }
        }
        *shared.warning.lock().unwrap() = Some("Còn gói WASAPI sau giới hạn xả bộ đệm".into());
    }
    Ok(())
}

fn receive_packet(
    shared: &Shared, packets: Option<&SyncSender<Packet>>, meter: &mut Meter, seen: &mut bool,
    pcm: &[u8], frames: u32, stamp: Option<u64>, discontinuity: bool, qpc: u64,
) {
    let start = stamp.unwrap_or_else(|| qpc.saturating_sub(frame_ticks(u64::from(frames))));
    meter.push(pcm, start);
    if let Some(packets) = packets {
        let mut warning = if stamp.is_none() {
            Some("WASAPI báo lỗi timestamp, dùng mốc QPC lúc nhận gói")
        } else if discontinuity && *seen {
            Some("WASAPI báo mất mẫu, khoảng thiếu được giữ im lặng")
        } else {
            None
        };
        if matches!(packets.try_send(Packet { start, frames, pcm: pcm.to_vec() }), Err(TrySendError::Full(_))) {
            warning = Some("Hàng đợi âm thanh đầy, đã bỏ gói trễ");
        }
        if let Some(warning) = warning {
            *shared.warning.lock().unwrap() = Some(warning.into());
        }
    }
    *seen = true;
}

fn frame_ticks(frames: u64) -> u64 {
    frames * TICKS_PER_SECOND / u64::from(SAMPLE_RATE)
}

#[derive(Default)]
struct Peak {
    window: u64,
    amplitude: u16,
}

#[derive(Default)]
struct Meter {
    peaks: [Peak; 2],
}

impl Meter {
    fn push(&mut self, pcm: &[u8], first_tick: u64) {
        for (index, frame) in pcm.chunks_exact(BYTES_PER_FRAME).enumerate() {
            let window = first_tick.saturating_add(frame_ticks(index as u64)) / METER_WINDOW;
            let peak = &mut self.peaks[(window % 2) as usize];
            if window < peak.window {
                continue;
            }
            if window != peak.window {
                *peak = Peak { window, amplitude: 0 };
            }
            let left = i16::from_le_bytes([frame[0], frame[1]]).unsigned_abs();
            let right = i16::from_le_bytes([frame[2], frame[3]]).unsigned_abs();
            peak.amplitude = peak.amplitude.max(left.max(right));
        }
    }

    fn level(&self, tick: u64) -> f32 {
        let window = tick / METER_WINDOW;
        let amplitude = self.peaks.iter()
            .filter(|peak| peak.window <= window && window - peak.window <= 1)
            .map(|peak| peak.amplitude)
            .max().unwrap_or(0);
        f32::from(amplitude) / 32_768.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_reads_both_channels_and_full_negative_scale() {
        let mut meter = Meter::default();
        meter.push(&[0, 0, 0, 64], METER_WINDOW);
        assert_eq!(meter.level(METER_WINDOW), 0.5);
        meter.push(&[0, 128, 0, 0], METER_WINDOW);
        assert_eq!(meter.level(METER_WINDOW), 1.0);
    }

    #[test]
    fn meter_expires_during_silence_and_positions_frames_on_qpc() {
        let mut meter = Meter::default();
        meter.push(&[0, 0, 0, 0, 0, 64, 0, 0], METER_WINDOW - 1);
        assert_eq!(meter.level(METER_WINDOW - 1), 0.0);
        assert_eq!(meter.level(METER_WINDOW), 0.5);
        meter.push(&[], 2 * METER_WINDOW);
        assert_eq!(meter.level(3 * METER_WINDOW), 0.0);
    }

    #[test]
    fn retries_are_bounded_and_short_connections_do_not_reset_backoff() {
        let mut retry = Retry::default();
        let now = Instant::now();
        for (index, delay) in RETRY_DELAYS.into_iter().enumerate() {
            retry.connected_at = Some(now);
            assert_eq!(retry.failed(now), Some((index + 1, delay)));
        }
        assert_eq!(retry.failed(now), None);
        retry.connected_at = Some(now);
        assert_eq!(retry.failed(now + STABLE_DURATION), Some((1, RETRY_DELAYS[0])));
    }

    #[test]
    fn stopping_one_worker_does_not_stop_the_other() {
        let make_worker = || {
            let shared = Arc::new(Shared {
                cancelled: AtomicBool::new(false), status: Mutex::new(Status::Active(0.0)), warning: Mutex::new(None),
            });
            let state = Arc::clone(&shared);
            let (finished, done) = std::sync::mpsc::channel();
            let thread = thread::spawn(move || {
                state.wait(Duration::from_secs(60));
                let _ = finished.send(());
            });
            (TestWorker { shared, thread }, done)
        };
        let (system, system_done) = make_worker();
        let (microphone, microphone_done) = make_worker();
        system.stop();
        system_done.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(system.status(), Status::Idle | Status::Stopping));
        assert_eq!(microphone.status(), Status::Active(0.0));
        assert!(matches!(microphone_done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        microphone.stop();
        microphone_done.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
