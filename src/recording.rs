use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::audio::{Packet, Source, Status, TestWorker};
use crate::capture::{GdiCapture, Selection, nv12};
use crate::media_foundation::{Encoder, FPS, Format, MediaFoundation};
use crate::storage::{self, FinalizedSegment, Segment, Session};
use crate::wasapi::{BYTES_PER_FRAME, QpcClock, SAMPLE_RATE, TICKS_PER_SECOND};

const SEGMENT_FRAMES: u32 = 320; // 10.667 s, exactly 500 AAC access units at 48 kHz.
const VIDEO_BITRATE: u32 = 8_000_000;
const SEGMENT_BUDGET: u64 = 12 * 1024 * 1024;
const DISK_MARGIN: u64 = 16 * 1024 * 1024;
#[cfg(test)]
const PCM_PER_FRAME: u32 = SAMPLE_RATE / FPS;
const AAC_FRAMES: u32 = 1024;
const VIDEO_QUEUE: usize = 8;
const AUDIO_QUEUE: usize = 96;
const POLL: Duration = Duration::from_millis(10);
const FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const STALL_TICKS: u64 = FRAME_TIMEOUT.as_secs() * TICKS_PER_SECOND;
const AUDIO_LOOKAHEAD: u64 = 140 * TICKS_PER_SECOND / 1000;

pub(crate) struct Config {
    pub picture: Selection,
    pub audio: [Option<Source>; 2],
    pub folder: PathBuf,
    pub audio_tests: [Option<TestWorker>; 2],
    pub purpose: &'static str,
    pub effects: EffectsConfig,
    pub annotations: Arc<Mutex<Vec<crate::effects::Annotation>>>,
    pub webcam: Option<Arc<Mutex<Option<crate::media_foundation::webcam::CameraFrame>>>>,
    pub fps: u32,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct EffectsConfig {
    pub zoom: bool,
    pub zoom_key: i32,
    pub show_cursor: bool,
    pub highlight_clicks: bool,
    pub click_sound: f32,
    pub camera_shape: crate::effects::CameraShape,
    pub camera_corner: crate::effects::CameraCorner,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    #[default]
    Preparing,
    Recording,
    WaitingForPicture,
    Paused,
    Finishing,
    Saved(PathBuf),
    Cancelled,
    Failed(String),
}

impl Phase {
    pub(crate) fn busy(&self) -> bool {
        self.can_stop() || matches!(self, Self::Finishing)
    }

    pub(crate) fn can_stop(&self) -> bool {
        matches!(self, Self::Preparing | Self::Recording | Self::WaitingForPicture | Self::Paused)
    }
}

#[derive(Clone, Default)]
pub(crate) struct View {
    pub phase: Phase,
    pub elapsed_frames: u64,
    pub session: Option<PathBuf>,
    pub audio: [Option<String>; 2],
    pub warnings: Vec<String>,
    pub zoomed: bool,
    pub fps: u32,
    pub dropped_frames: u64,
}

struct Shared {
    view: Mutex<View>,
    stop_at: AtomicU64,
    clock: QpcClock,
    preview: Arc<Mutex<Option<crate::capture::Snapshot>>>,
    pause: Arc<AtomicBool>,
}

impl Shared {
    fn phase(&self, phase: Phase) {
        self.view.lock().unwrap().phase = phase;
    }

    fn wrote_frame(&self, frames: u64, received_picture: bool) {
        let mut view = self.view.lock().unwrap();
        view.elapsed_frames = frames;
        if received_picture && matches!(view.phase, Phase::Preparing | Phase::WaitingForPicture) {
            view.phase = Phase::Recording;
        }
    }

    fn waiting_for_picture(&self) {
        let mut view = self.view.lock().unwrap();
        if view.phase == Phase::Recording {
            view.phase = Phase::WaitingForPicture;
        }
    }

    fn warn(&self, warning: impl Into<String>) {
        let warning = warning.into();
        let mut view = self.view.lock().unwrap();
        if view.warnings.len() < 8 && !view.warnings.contains(&warning) {
            view.warnings.push(warning);
        }
    }
}

pub(crate) struct Job {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

impl Job {
    pub(crate) fn start(config: Config) -> io::Result<Self> {
        Self::spawn("recording", move |state| record(config, state))
    }

    pub(crate) fn recover(folder: PathBuf) -> io::Result<Self> {
        Self::spawn("recording-recovery", move |state| {
            state.phase(Phase::Finishing);
            state.view.lock().unwrap().session = Some(folder.clone());
            let session = Session::open_for_recovery(&folder)?;
            let mf = MediaFoundation::open()?;
            let recovered = storage::recover(session.folder(), |path| mf.validate_recovery(path))?;
            if !recovered.rejected.is_empty() {
                state.warn(format!("Bỏ qua {} đoạn không hợp lệ khi phục hồi", recovered.rejected.len()));
            }
            if !recovered.partials.is_empty() {
                state.warn(format!("Giữ nguyên {} đoạn đang ghi dở", recovered.partials.len()));
            }
            export(&mf, &session, &recovered.finalized, true).map(Phase::Saved)
        })
    }

    fn spawn(name: &str, run: impl FnOnce(&Shared) -> io::Result<Phase> + Send + 'static) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            view: Mutex::new(View::default()), stop_at: AtomicU64::new(0), clock: QpcClock::open()?,
            preview: Arc::new(Mutex::new(None)),
            pause: Arc::new(AtomicBool::new(false)),
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            let phase = run(&worker).unwrap_or_else(|error| Phase::Failed(error.to_string()));
            worker.phase(phase);
        })?;
        Ok(Self { shared, thread })
    }

    pub(crate) fn view(&self) -> View {
        let mut view = self.shared.view.lock().unwrap().clone();
        if view.phase.busy() && self.thread.is_finished() {
            // Read once more in case the worker published its result after the first snapshot.
            view = self.shared.view.lock().unwrap().clone();
            if view.phase.busy() {
                view.phase = Phase::Failed("Luồng xử lý video đã dừng đột ngột".into());
            }
        }
        view
    }

    pub(crate) fn stop(&self) {
        let tick = self.shared.clock.now().unwrap_or(1).max(1);
        let _ = self.shared.stop_at.compare_exchange(0, tick, Ordering::AcqRel, Ordering::Acquire);
    }

    pub(crate) fn toggle_pause(&self) {
        self.shared.pause.fetch_xor(true, Ordering::AcqRel);
    }

    pub(crate) fn take_preview(&self) -> Option<crate::capture::Snapshot> {
        self.shared.preview.lock().unwrap().take()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop();
    }
}

fn other(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(error)
}

fn session_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("quay-{time}-{}-{serial}", std::process::id())
}

pub(crate) fn preferred_folder() -> PathBuf {
    if let Some(path) = preference_path().and_then(|path| fs::read_to_string(path).ok())
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let videos = PathBuf::from(home).join("Videos");
        if videos.is_dir() {
            return videos;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn preference_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("QuayManHinh").join("folder.txt"))
}

fn remember_folder(folder: &Path) -> io::Result<()> {
    if let Some(path) = preference_path() {
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, folder.to_string_lossy().as_bytes())?;
    }
    Ok(())
}

fn record(config: Config, shared: &Shared) -> io::Result<Phase> {
    if config.fps != 30 && config.fps != 60 {
        return Err(other("Chỉ hỗ trợ chất lượng 30 hoặc 60 fps"));
    }
    let pcm_per_frame = SAMPLE_RATE / config.fps;
    shared.view.lock().unwrap().fps = config.fps;
    let folder = fs::canonicalize(&config.folder)
        .map_err(|error| other(format!("{}: {error}", config.folder.display())))?;
    storage::require_space(&folder, DISK_MARGIN + 2 * SEGMENT_BUDGET)?;
    let mf = MediaFoundation::open()?;
    if shared.stop_at.load(Ordering::Acquire) != 0 {
        return Ok(Phase::Cancelled);
    }
    let mut session = Session::create(&folder.join(session_name()))?;
    shared.view.lock().unwrap().session = Some(session.folder().to_owned());
    if let Err(error) = fs::write(session.folder().join("purpose.txt"), config.purpose) {
        shared.warn(format!("Không lưu được nhãn thư viện: {error}"));
    }
    if let Err(error) = remember_folder(&folder) {
        shared.warn(format!("Không lưu được thư mục cho lần mở sau: {error}"));
    }
    let audio_enabled = config.audio.iter().any(Option::is_some) || config.effects.click_sound > 0.0;
    let deadline = Instant::now() + Duration::from_millis(400);
    while config.audio_tests.iter().flatten().any(TestWorker::busy)
        && Instant::now() < deadline && shared.stop_at.load(Ordering::Acquire) == 0
    {
        thread::sleep(POLL);
    }
    if shared.stop_at.load(Ordering::Acquire) != 0 {
        return Ok(Phase::Cancelled);
    }
    let video = VideoWorker::start(config.picture, config.effects, Arc::clone(&shared.preview),
        Arc::clone(&shared.pause), Arc::clone(&config.annotations), config.webcam.clone(), config.fps)?;
    let audio = config.audio.into_iter().zip(config.audio_tests).enumerate().map(|(index, (source, test))| {
        if source.is_some() && test.is_some_and(|test| test.busy()) {
            shared.warn(format!("{} · luồng kiểm tra chưa dừng, giữ nguồn này im lặng", audio_label(index)));
            return None;
        }
        source.and_then(|source| match AudioInput::start(index, source) {
            Ok(input) => Some(input),
            Err(error) => {
                shared.warn(format!("Không mở được luồng {}: {error}", audio_label(index)));
                None
            }
        })
    }).collect::<Vec<_>>();
    let Some(first) = video.first(shared)? else { return Ok(Phase::Cancelled) };
    let [width, height] = first.size;
    let format = Format { width, height, fps: config.fps, audio: audio_enabled };
    let mut live = Live {
        shared, video, audio, origin: first.tick, picture: first, pending: None, frames: 0, repeated: 0,
        received_picture: true,
        stop_at: None, sources_stopped: false, space_at: Instant::now(), finalized_bytes: 0,
        mix: vec![0; pcm_per_frame as usize * 2], pcm: vec![0; pcm_per_frame as usize * BYTES_PER_FRAME],
        click_sound: config.effects.click_sound, last_click: None, active_clicks: Vec::new(),
        fps: config.fps, pcm_per_frame,
    };
    let mut segments = Vec::new();
    let result = (|| -> io::Result<()> {
        while live.ready(session.folder())? {
            let committed = write_chunk(&mf, &mut session, format,
                SEGMENT_FRAMES * config.fps / FPS, |encoder, index, folder| {
                if index != 0 && !live.ready(folder)? {
                    return Ok(false);
                }
                encoder.video(&live.picture.nv12, index)?;
                if format.audio {
                    live.mix_audio();
                    encoder.audio(&live.pcm, index * pcm_per_frame)?;
                }
                live.frames += 1;
                shared.wrote_frame(live.frames, live.received_picture);
                Ok(true)
            })?;
            let size = fs::metadata(&committed.segment.path).map(|entry| entry.len());
            segments.push(committed.segment);
            if let Some(error) = committed.manifest_error {
                shared.warn(format!("Đã giữ đoạn, lỗi cập nhật manifest: {error}"));
            }
            live.finalized_bytes = live.finalized_bytes.saturating_add(size?);
        }
        Ok(())
    })();
    live.stop_sources();
    for input in live.audio.iter().flatten() {
        if let Some(warning) = input.worker.warning() {
            shared.warn(format!("{} · {warning}", audio_label(input.index)));
        }
        if input.late != 0 {
            shared.warn(format!("{} · {} gói đến sau mốc ghi", audio_label(input.index), input.late));
        }
    }
    if live.repeated != 0 {
        shared.warn(format!("Đã giữ khung trước cho {} mốc hình đến trễ", live.repeated));
    }
    let dropped = live.video.state.dropped.load(Ordering::Relaxed);
    if dropped != 0 {
        shared.warn(format!("Hàng đợi đầy, bỏ {} khung GDI", dropped));
    }
    if let Err(error) = result {
        if segments.is_empty() {
            return Err(error);
        }
        shared.warn(format!("Đã dừng ghi và giữ các đoạn hoàn tất: {error}"));
    }
    if segments.is_empty() {
        return if live.frames == 0 && shared.stop_at.load(Ordering::Acquire) != 0 {
            Ok(Phase::Cancelled)
        } else {
            Err(other("Chưa có đoạn hình nào hoàn tất"))
        };
    }
    export(&mf, &session, &segments, false).map(Phase::Saved)
}

fn write_chunk(
    mf: &MediaFoundation, session: &mut Session, format: Format, limit: u32,
    mut write_frame: impl FnMut(&Encoder<'_>, u32, &Path) -> io::Result<bool>,
) -> io::Result<FinalizedSegment> {
    let folder = session.folder().to_owned();
    let frames = std::cell::Cell::new(0);
    session.write_segment(|path| {
        let encoder = mf.encoder(path, format, VIDEO_BITRATE)?;
        for index in 0..limit {
            if !write_frame(&encoder, index, &folder)? {
                break;
            }
            frames.set(index + 1);
        }
        if frames.get() == 0 {
            return Err(other("Đoạn thiếu khung hình"));
        }
        // A final short segment ends at the next AAC access unit. Full segments need no padding.
        if format.audio {
            let samples = frames.get() * (SAMPLE_RATE / format.fps);
            let tail = samples.next_multiple_of(AAC_FRAMES) - samples;
            if tail != 0 {
                encoder.audio(&vec![0; tail as usize * BYTES_PER_FRAME], samples)?;
            }
        }
        encoder.finish()
    }, |path| mf.validate_segment(path, format, frames.get()))
}

fn export(mf: &MediaFoundation, session: &Session, segments: &[Segment], recovery: bool) -> io::Result<PathBuf> {
    if segments.is_empty() {
        return Err(other("Phiên không có đoạn hoàn chỉnh để xuất"));
    }
    let bytes = segments.iter().try_fold(0_u64, |sum, segment| {
        fs::metadata(&segment.path).map(|entry| sum.saturating_add(entry.len()))
    })?;
    storage::require_space(session.folder(), bytes.saturating_add(DISK_MARGIN))?;
    mf.export(session, segments, recovery)
}

struct VideoFrame {
    tick: u64,
    size: [u32; 2],
    nv12: Vec<u8>,
    click: Option<u64>,
}

struct CapturePermit;
static CAPTURE_BUSY: AtomicBool = AtomicBool::new(false);

impl CapturePermit {
    fn acquire() -> io::Result<Self> {
        CAPTURE_BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self).map_err(|_| other("Luồng GDI trước đó vẫn đang chờ Windows trả khung hình"))
    }
}

impl Drop for CapturePermit {
    fn drop(&mut self) {
        CAPTURE_BUSY.store(false, Ordering::Release);
    }
}

#[derive(Default)]
struct VideoState {
    stop: AtomicBool,
    latest: AtomicU64,
    dropped: AtomicU64,
    error: Mutex<Option<String>>,
    zoomed: AtomicBool,
}

struct VideoWorker {
    state: Arc<VideoState>,
    frames: Receiver<VideoFrame>,
    thread: JoinHandle<()>,
}

impl VideoWorker {
    fn start(selection: Selection, effects: EffectsConfig,
        preview: Arc<Mutex<Option<crate::capture::Snapshot>>>, pause: Arc<AtomicBool>,
        annotations: Arc<Mutex<Vec<crate::effects::Annotation>>>,
        webcam: Option<Arc<Mutex<Option<crate::media_foundation::webcam::CameraFrame>>>>,
        fps: u32) -> io::Result<Self> {
        let permit = CapturePermit::acquire()?;
        let (send, frames) = sync_channel(VIDEO_QUEUE);
        let state = Arc::new(VideoState::default());
        let capture = Arc::clone(&state);
        let thread = thread::Builder::new().name("gdi-recording".into()).spawn(move || {
            let _permit = permit;
            let run = || -> io::Result<()> {
                let clock = QpcClock::open()?;
                let mut gdi = GdiCapture::open(selection).map_err(other)?;
                let size = gdi.size();
                let frame_interval = Duration::from_nanos(1_000_000_000 / u64::from(fps));
                let mut next = Instant::now();
                let mut chord_down = false;
                let mut mouse_down = false;
                let mut click_age = u32::MAX;
                let mut click_focus = [0, 0];
                let mut zoom_focus = [0, 0];
                let mut zoom_level = 1.0_f32;
                let mut zoom_from = 1.0_f32;
                let mut zoom_changed = None::<Instant>;
                while !capture.stop.load(Ordering::Acquire) {
                    let now = Instant::now();
                    if let Some(changed) = zoom_changed {
                        let progress = (now.duration_since(changed).as_secs_f32() / 0.20).min(1.0);
                        let eased = progress * progress * (3.0 - 2.0 * progress);
                        let target = if capture.zoomed.load(Ordering::Acquire) { 2.0 } else { 1.0 };
                        zoom_level = zoom_from + (target - zoom_from) * eased;
                    }
                    let pointer = gdi.pointer();
                    if let Some(pointer) = pointer {
                        zoom_focus = pointer;
                    }
                    let shortcut = effects.zoom && crate::capture::key_down(0x11)
                        && crate::capture::key_down(0x12) && crate::capture::key_down(effects.zoom_key);
                    if shortcut && !chord_down {
                        zoom_from = zoom_level;
                        zoom_changed = Some(now);
                        capture.zoomed.fetch_xor(true, Ordering::AcqRel);
                    }
                    chord_down = shortcut;
                    let (pressed, since_last_poll) = crate::capture::mouse_press_state();
                    // The low bit catches quick clicks that begin and end between 30 fps samples.
                    let clicked = (since_last_poll || pressed && !mouse_down) && pointer.is_some();
                    mouse_down = pressed;
                    let overlays = annotations.lock().unwrap().clone();
                    if let Some((raw, source_size)) = gdi.frame(&overlays, effects.show_cursor).map_err(other)? {
                        let tick = clock.now()?;
                        if pause.load(Ordering::Acquire) {
                            capture.latest.store(tick, Ordering::Release);
                            next += frame_interval;
                            thread::park_timeout(next.saturating_duration_since(Instant::now()));
                            continue;
                        }
                        let mut picture = raw.to_vec();
                        let full = selection.region.map_or(source_size, |(_, original)| original);
                        let offset = selection.region.map_or([0, 0], |(region, _)| [region.left, region.top]);
                        crate::effects::draw_annotations(&mut picture, source_size, full, offset, &overlays);
                        if clicked {
                            click_age = 0;
                            click_focus = pointer.unwrap();
                        }
                        if effects.highlight_clicks && click_age < 15 {
                            crate::effects::click_ring(&mut picture, source_size, click_focus, click_age);
                        }
                        click_age = click_age.saturating_add(1);
                        if zoom_level > 1.0 {
                            picture = crate::effects::zoomed(&picture, source_size, zoom_focus, zoom_level);
                        }
                        if let Some(camera) = webcam.as_ref().and_then(|camera| camera.lock().unwrap().clone()) {
                            crate::effects::webcam_pip(&mut picture, source_size, &camera,
                                effects.camera_shape, effects.camera_corner);
                        }
                        if let Some(changed) = zoom_changed {
                            let age = (now.duration_since(changed).as_secs_f32() * fps as f32) as u32;
                            crate::effects::zoom_badge(&mut picture, source_size,
                                capture.zoomed.load(Ordering::Acquire), age, fps);
                        }
                        if capture.latest.load(Ordering::Acquire) == 0 || tick / frame_tick_at(6, fps)
                            != capture.latest.load(Ordering::Acquire) / frame_tick_at(6, fps) {
                            *preview.lock().unwrap() = Some(crate::capture::Snapshot {
                                size: source_size, image: crate::effects::color_image(&picture, source_size),
                            });
                        }
                        let nv12 = nv12(&picture, source_size, size);
                        if capture.stop.load(Ordering::Acquire) {
                            break;
                        }
                        capture.latest.store(tick, Ordering::Release);
                        match send.try_send(VideoFrame { tick, size, nv12,
                            click: (clicked && effects.click_sound > 0.0).then_some(tick) }) {
                            Ok(()) => {}
                            Err(TrySendError::Full(_)) => { capture.dropped.fetch_add(1, Ordering::Relaxed); }
                            Err(TrySendError::Disconnected(_)) => break,
                        }
                    }
                    next += frame_interval;
                    let now = Instant::now();
                    if next < now {
                        next = now;
                    }
                    thread::park_timeout(next.saturating_duration_since(now));
                }
                Ok(())
            };
            if let Err(error) = run() {
                *capture.error.lock().unwrap() = Some(error.to_string());
            }
        })?;
        Ok(Self { state, frames, thread })
    }

    fn first(&self, shared: &Shared) -> io::Result<Option<VideoFrame>> {
        let deadline = Instant::now() + FRAME_TIMEOUT;
        while shared.stop_at.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
            match self.frames.recv_timeout(POLL) {
                Ok(frame) => return Ok(Some(frame)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(other(self.error().unwrap_or_else(|| "Luồng GDI đã dừng".into())));
                }
            }
        }
        if shared.stop_at.load(Ordering::Acquire) != 0 {
            Ok(None)
        } else {
            Err(other("GDI chưa trả khung đầu tiên sau 3 giây"))
        }
    }

    fn error(&self) -> Option<String> {
        self.state.error.lock().unwrap().clone()
    }

    fn stop(&self) {
        self.state.stop.store(true, Ordering::Release);
        self.thread.thread().unpark();
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Live<'a> {
    shared: &'a Shared,
    video: VideoWorker,
    audio: Vec<Option<AudioInput>>,
    origin: u64,
    picture: VideoFrame,
    pending: Option<VideoFrame>,
    frames: u64,
    repeated: u64,
    received_picture: bool,
    stop_at: Option<u64>,
    sources_stopped: bool,
    space_at: Instant,
    finalized_bytes: u64,
    mix: Vec<i32>,
    pcm: Vec<u8>,
    click_sound: f32,
    last_click: Option<u64>,
    active_clicks: Vec<i64>,
    fps: u32,
    pcm_per_frame: u32,
}

impl Live<'_> {
    fn ready(&mut self, folder: &Path) -> io::Result<bool> {
        if self.shared.pause.load(Ordering::Acquire) && self.stop_at.is_none() {
            let paused_at = self.shared.clock.now()?;
            self.shared.phase(Phase::Paused);
            while self.shared.pause.load(Ordering::Acquire)
                && self.shared.stop_at.load(Ordering::Acquire) == 0 {
                thread::sleep(POLL);
            }
            if self.shared.stop_at.load(Ordering::Acquire) != 0 {
                self.end(self.origin + frame_tick_at(self.frames, self.fps));
                return Ok(false);
            }
            let resumed_at = self.shared.clock.now()?;
            self.origin = resumed_origin(self.origin, paused_at, resumed_at);
            self.pending = None;
            while self.video.frames.try_recv().is_ok() {}
            for input in self.audio.iter_mut().flatten() {
                input.pending = None;
                while input.packets.try_recv().is_ok() {}
            }
            self.shared.phase(Phase::Recording);
        }
        let tick = self.origin + frame_tick_at(self.frames, self.fps);
        let due = self.origin + frame_tick_at(self.frames + 1, self.fps) + AUDIO_LOOKAHEAD;
        loop {
            let now = self.shared.clock.now()?;
            let latest = self.video.state.latest.load(Ordering::Acquire).max(self.origin);
            if self.stop_at.is_none() {
                let requested = self.shared.stop_at.load(Ordering::Acquire);
                if let Some(error) = self.video.error().or_else(|| {
                    (now.saturating_sub(latest) >= STALL_TICKS).then(|| "GDI không trả khung mới trong 3 giây".into())
                }) {
                    self.shared.warn(error);
                    let cutoff = if requested == 0 { now } else { requested };
                    self.end(cutoff.min(latest + frame_tick_at(1, self.fps)));
                } else if now.saturating_sub(due) >= STALL_TICKS {
                    self.shared.warn("Encoder chậm hơn nguồn hình quá 3 giây, đã dừng thu");
                    self.end(tick);
                } else if requested != 0 {
                    self.end(requested.min(latest + frame_tick_at(2, self.fps)));
                } else if Instant::now() >= self.space_at {
                    let budget = self.finalized_bytes.saturating_add(DISK_MARGIN + 2 * SEGMENT_BUDGET);
                    if let Err(error) = storage::require_space(folder, budget) {
                        self.shared.warn(format!("Đã dừng ghi: {error}"));
                        self.end(now);
                    }
                    self.space_at = Instant::now() + Duration::from_secs(1);
                }
            }
            if let Some(stop) = self.stop_at {
                if tick >= stop {
                    return Ok(false);
                }
                break;
            }
            if now >= due {
                if tick <= latest + frame_tick_at(1, self.fps) {
                    break;
                }
                self.shared.waiting_for_picture();
            }
            thread::sleep(POLL);
        }
        let previous = self.picture.tick;
        let ceiling = (tick + frame_tick_at(1, self.fps) / 2).min(self.stop_at.unwrap_or(u64::MAX));
        while let Some(frame) = self.pending.take().or_else(|| self.video.frames.try_recv().ok()) {
            if frame.tick > ceiling {
                self.pending = Some(frame);
                break;
            }
            self.picture = frame;
        }
        self.received_picture = self.frames == 0 || self.picture.tick != previous;
        {
            let mut view = self.shared.view.lock().unwrap();
            view.zoomed = self.video.state.zoomed.load(Ordering::Acquire);
            view.dropped_frames = self.video.state.dropped.load(Ordering::Relaxed);
        }
        if !self.received_picture {
            self.repeated += 1;
        }
        Ok(true)
    }

    fn end(&mut self, tick: u64) {
        self.stop_at = Some(tick);
        self.stop_sources();
    }

    fn stop_sources(&mut self) {
        if self.sources_stopped {
            return;
        }
        self.sources_stopped = true;
        self.shared.phase(Phase::Finishing);
        self.video.stop();
        for input in self.audio.iter().flatten() {
            input.worker.stop();
        }
        let deadline = Instant::now() + Duration::from_millis(400);
        while (!self.video.thread.is_finished() || self.audio.iter().flatten().any(|input| input.worker.busy()))
            && Instant::now() < deadline
        {
            thread::sleep(POLL);
        }
        if !self.video.thread.is_finished() {
            self.shared.warn("Windows chưa trả quyền điều khiển cho luồng GDI khi dừng");
        }
        for input in self.audio.iter().flatten() {
            if input.worker.busy() {
                self.shared.warn(format!("{} chưa trả quyền điều khiển khi dừng", audio_label(input.index)));
            }
        }
    }

    fn mix_audio(&mut self) {
        self.mix.fill(0);
        let first = (self.frames * u64::from(self.pcm_per_frame)) as i64;
        let last = first + i64::from(self.pcm_per_frame);
        let limit = self.stop_at.map_or(last, |stop| last.min(sample_index(self.origin, stop)));
        for input in self.audio.iter_mut().flatten() {
            input.mix(self.origin, first, limit, &mut self.mix);
        }
        if let Some(tick) = self.picture.click && self.last_click != Some(tick) {
            self.last_click = Some(tick);
            self.active_clicks.push(sample_index(self.origin, tick));
        }
        self.active_clicks.retain(|start| *start + 960 > first);
        for start in &self.active_clicks {
            crate::effects::click_pcm(&mut self.mix, first, *start, self.click_sound);
        }
        if self.frames % 6 == 0 {
            let mut view = self.shared.view.lock().unwrap();
            for input in self.audio.iter().flatten() {
                view.audio[input.index] = Some(input.status());
            }
        }
        for (sample, out) in self.mix.iter().zip(self.pcm.chunks_exact_mut(2)) {
            let sample = (*sample).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            out.copy_from_slice(&sample.to_le_bytes());
        }
    }
}

fn frame_tick_at(index: u64, fps: u32) -> u64 {
    index * TICKS_PER_SECOND / u64::from(fps)
}

fn resumed_origin(origin: u64, paused_at: u64, resumed_at: u64) -> u64 {
    origin.saturating_add(resumed_at.saturating_sub(paused_at))
}

#[cfg(test)]
fn frame_tick(index: u64) -> u64 {
    frame_tick_at(index, FPS)
}

fn sample_index(origin: u64, tick: u64) -> i64 {
    let scaled = (i128::from(tick) - i128::from(origin)) * i128::from(SAMPLE_RATE);
    let rate = i128::from(TICKS_PER_SECOND);
    ((scaled + rate / 2).div_euclid(rate)) as i64
}

fn audio_label(index: usize) -> &'static str {
    ["Tiếng máy", "Micro"][index]
}

struct AudioInput {
    index: usize,
    label: String,
    worker: TestWorker,
    packets: Receiver<Packet>,
    pending: Option<Packet>,
    late: u64,
}

impl AudioInput {
    fn start(index: usize, source: Source) -> io::Result<Self> {
        let label = format!("{} · {}", audio_label(index), source.label());
        let (send, packets) = sync_channel(AUDIO_QUEUE);
        let worker = TestWorker::record(source, send)?;
        Ok(Self { index, label, worker, packets, pending: None, late: 0 })
    }

    fn status(&self) -> String {
        let state = match self.worker.status() {
            Status::Active(peak) => {
                if peak == 0.0 { "Đã kết nối · im lặng".into() }
                else { format!("{:.0} dBFS", 20.0 * peak.log10()) }
            }
            Status::Opening => "Đang mở nguồn".into(),
            Status::Failed(error) => format!("Mất nguồn · {error}"),
            Status::Retrying { error, attempt, total } => format!("Nối lại {attempt}/{total} · {error}"),
            Status::Stopping => "Đang dừng nguồn".into(),
            Status::Idle => "Đã dừng nguồn".into(),
        };
        let warning = self.worker.warning().map_or_else(String::new, |warning| format!(" · {warning}"));
        let late = if self.late == 0 { String::new() } else { format!(" · {} gói trễ", self.late) };
        format!("{} · {state}{warning}{late}", self.label)
    }

    fn mix(&mut self, origin: u64, first: i64, limit: i64, output: &mut [i32]) {
        let mut covered = first;
        while covered < limit {
            let packet = match self.pending.take() {
                Some(packet) => packet,
                None => {
                    let Ok(packet) = self.packets.try_recv() else { break };
                    let start = sample_index(origin, packet.start);
                    if !packet.pcm.is_empty() && start >= 0 && start < first - 1 {
                        self.late += 1;
                    }
                    packet
                }
            };
            let start = sample_index(origin, packet.start);
            let end = start + i64::from(packet.frames);
            let low = start.max(covered);
            let high = end.min(limit);
            if low < high {
                mix_packet(&packet, start, low..high, first, output);
                covered = high;
            }
            if end > limit {
                self.pending = Some(packet);
                break;
            }
        }
    }
}

fn mix_packet(packet: &Packet, start: i64, range: std::ops::Range<i64>, first: i64, output: &mut [i32]) {
    if packet.pcm.is_empty() {
        return; // WASAPI silent packets carry a duration but no PCM payload.
    }
    for frame in range {
        let offset = (frame - start) as usize * BYTES_PER_FRAME;
        let dest = (frame - first) as usize * 2;
        for channel in 0..2 {
            let src = offset + channel * 2;
            output[dest + channel] += i32::from(i16::from_le_bytes([packet.pcm[src], packet.pcm[src + 1]]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_reports_recording_only_after_first_frame_and_never_reopens_finishing() {
        let shared = Shared {
            view: Mutex::new(View::default()), stop_at: AtomicU64::new(0), clock: QpcClock::open().unwrap(),
            preview: Arc::new(Mutex::new(None)),
            pause: Arc::new(AtomicBool::new(false)),
        };
        assert_eq!(shared.view.lock().unwrap().phase, Phase::Preparing);
        shared.wrote_frame(1, true);
        assert_eq!(shared.view.lock().unwrap().phase, Phase::Recording);
        shared.waiting_for_picture();
        shared.wrote_frame(2, false);
        assert_eq!(shared.view.lock().unwrap().phase, Phase::WaitingForPicture);
        shared.wrote_frame(3, true);
        assert_eq!(shared.view.lock().unwrap().phase, Phase::Recording);
        shared.phase(Phase::Finishing);
        shared.wrote_frame(4, true);
        assert_eq!(shared.view.lock().unwrap().phase, Phase::Finishing);
        assert_eq!(shared.view.lock().unwrap().elapsed_frames, 4);
        shared.phase(Phase::Saved(PathBuf::from("video.mp4")));
        assert!(!shared.view.lock().unwrap().phase.busy());
    }

    #[test]
    fn qpc_places_both_tracks_on_the_same_grid_across_segments() {
        let origin = 5 * TICKS_PER_SECOND;
        assert_eq!(sample_index(origin, origin - 208), -1);
        assert_eq!(sample_index(origin, origin + 208), 1);
        for frame in [1, 2, 320, 640, 216_000] {
            assert_eq!(sample_index(origin, origin + frame_tick(frame)), frame as i64 * i64::from(PCM_PER_FRAME));
        }
        assert_eq!(SEGMENT_FRAMES * PCM_PER_FRAME % AAC_FRAMES, 0);
        for fps in [30, 60] {
            let samples = SAMPLE_RATE / fps;
            for frame in [1, 10, 320, 640] {
                let origin = 3 * TICKS_PER_SECOND;
                assert_eq!(sample_index(origin, origin + frame_tick_at(frame, fps)),
                    frame as i64 * i64::from(samples));
            }
            assert_eq!((SEGMENT_FRAMES * fps / FPS) * samples % AAC_FRAMES, 0);
        }
    }

    #[test]
    fn pause_shifts_source_clock_without_adding_output_frames() {
        let origin = 5 * TICKS_PER_SECOND;
        let paused_at = origin + frame_tick_at(120, 60);
        let resumed_at = paused_at + 8 * TICKS_PER_SECOND;
        let shifted = resumed_origin(origin, paused_at, resumed_at);
        assert_eq!(resumed_at + frame_tick_at(1, 60),
            shifted + frame_tick_at(121, 60));
        assert_eq!(sample_index(shifted, shifted + frame_tick_at(121, 60)),
            121 * (SAMPLE_RATE / 60) as i64);
    }

    #[test]
    fn production_encoder_accepts_60fps_with_audio() {
        let folder = std::env::temp_dir().join(session_name());
        let mut session = Session::create(&folder).unwrap();
        let mf = MediaFoundation::open().unwrap();
        let format = Format { width: 320, height: 180, fps: 60, audio: true };
        let picture = vec![128; (format.width * format.height * 3 / 2) as usize];
        let pcm = vec![0; (SAMPLE_RATE / format.fps) as usize * BYTES_PER_FRAME];
        let segment = write_chunk(&mf, &mut session, format, 60, |encoder, index, _| {
            encoder.video(&picture, index)?;
            encoder.audio(&pcm, index * SAMPLE_RATE / format.fps)?;
            Ok(true)
        }).unwrap();
        mf.validate_segment(&segment.segment.path, format, 60).unwrap();
        println!("60 fps synthetic: {}", folder.display());
    }

    #[test]
    fn production_encoder_writes_generated_click_without_microphone() {
        let folder = std::env::temp_dir().join(session_name());
        let mut session = Session::create(&folder).unwrap();
        let mf = MediaFoundation::open().unwrap();
        let format = Format { width: 320, height: 180, fps: 30, audio: true };
        let picture = vec![128; (format.width * format.height * 3 / 2) as usize];
        let segment = write_chunk(&mf, &mut session, format, 30, |encoder, index, _| {
            let mut mix = vec![0; PCM_PER_FRAME as usize * 2];
            crate::effects::click_pcm(&mut mix, i64::from(index * PCM_PER_FRAME), 800, 1.0);
            let pcm: Vec<u8> = mix.into_iter().flat_map(|sample| (sample as i16).to_le_bytes()).collect();
            encoder.video(&picture, index)?;
            encoder.audio(&pcm, index * PCM_PER_FRAME)?;
            Ok(true)
        }).unwrap();
        mf.validate_segment(&segment.segment.path, format, 30).unwrap();
        println!("MP4 có âm nhấp tổng hợp: {}", segment.segment.path.display());
    }

    #[test]
    fn production_encoder_accepts_1080p_60fps_video() {
        let folder = std::env::temp_dir().join(session_name());
        let mut session = Session::create(&folder).unwrap();
        let mf = MediaFoundation::open().unwrap();
        let format = Format { width: 1920, height: 1080, fps: 60, audio: false };
        let picture = vec![128; (format.width * format.height * 3 / 2) as usize];
        let started = Instant::now();
        let segment = write_chunk(&mf, &mut session, format, 30, |encoder, index, _| {
            encoder.video(&picture, index)?;
            Ok(true)
        }).unwrap();
        mf.validate_segment(&segment.segment.path, format, 30).unwrap();
        println!("1080p/60 synthetic encoder {:.0} ms, {}", started.elapsed().as_secs_f64() * 1000.0,
            folder.display());
    }

    #[test]
    #[ignore = "opens only an app-created test window and records it into a new TEMP session"]
    fn synthetic_window_recording_uses_real_gdi_and_media_foundation() {
        use std::ffi::c_void;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn CreateWindowExW(ex: u32, class: *const u16, text: *const u16, style: u32,
                x: i32, y: i32, width: i32, height: i32, parent: *mut c_void,
                menu: *mut c_void, instance: *mut c_void, parameter: *mut c_void) -> *mut c_void;
            fn DestroyWindow(window: *mut c_void) -> i32;
            fn UpdateWindow(window: *mut c_void) -> i32;
            fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
        }
        struct TestWindow(*mut c_void);
        impl Drop for TestWindow {
            fn drop(&mut self) { unsafe { DestroyWindow(self.0) }; }
        }
        let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "Cửa sổ thử Phòng quay - không có dữ liệu riêng"
            .encode_utf16().chain([0]).collect();
        let hwnd = unsafe {
            CreateWindowExW(0, class.as_ptr(), title.as_ptr(), 0x10cf_0000,
                40, 40, 440, 250, std::ptr::null_mut(), std::ptr::null_mut(),
                std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert!(!hwnd.is_null(), "Không mở được cửa sổ thử");
        let window = TestWindow(hwnd);
        unsafe { UpdateWindow(window.0) };
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(window.0, &mut pid) };
        let device_test = std::env::var_os("STUDIO_TEST_DEVICES").is_some();
        let webcam = if device_test {
            let webcam = crate::media_foundation::webcam::Webcam::start(0).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while webcam.frame().is_none() && Instant::now() < deadline {
                thread::sleep(POLL);
            }
            assert!(webcam.frame().is_some(), "{}", webcam.status());
            Some(webcam)
        } else { None };
        let mic = if device_test {
            let mut catalogs = crate::wasapi::enumerate();
            let catalog = catalogs[1].as_mut().expect("Không liệt kê được micro");
            let endpoint = catalog.endpoints.iter().find(|endpoint|
                catalog.default_id.as_ref() == Some(&endpoint.id))
                .or_else(|| catalog.endpoints.first()).expect("Không có micro hoạt động");
            Some(crate::audio::Source::Endpoint(crate::wasapi::Flow::Capture, endpoint.clone()))
        } else { None };
        let config = Config {
            picture: Selection { target: crate::capture::Target::Window {
                handle: window.0 as isize, pid, thread,
            }, region: None },
            audio: [None, mic], folder: std::env::temp_dir(), audio_tests: [None, None],
            purpose: "guide", effects: EffectsConfig {
                show_cursor: false, ..EffectsConfig::default()
            },
            annotations: Arc::new(Mutex::new(vec![
                crate::effects::Annotation {
                    tool: crate::effects::Tool::Box, points: vec![[0.1, 0.1], [0.9, 0.9]],
                    text: String::new(),
                },
                crate::effects::Annotation {
                    tool: crate::effects::Tool::Text, points: vec![[0.2, 0.2]],
                    text: "Phòng quay thử".into(),
                },
            ])),
            webcam: webcam.as_ref().map(crate::media_foundation::webcam::Webcam::shared), fps: 30,
        };
        let job = Job::start(config).unwrap();
        thread::sleep(Duration::from_millis(if device_test { 1500 } else { 400 }));
        job.toggle_pause();
        thread::sleep(Duration::from_millis(if device_test { 500 } else { 400 }));
        assert_eq!(job.view().phase, Phase::Paused);
        job.toggle_pause();
        thread::sleep(Duration::from_millis(if device_test { 1500 } else { 400 }));
        job.stop();
        let deadline = Instant::now() + Duration::from_secs(12);
        while job.view().phase.busy() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        let view = job.view();
        assert!(view.elapsed_frames > 10 && view.elapsed_frames <
            if device_test { 110 } else { 34 },
            "Tạm dừng không được kéo dài video: {} khung", view.elapsed_frames);
        let Phase::Saved(path) = view.phase else { panic!("Không xuất được cửa sổ thử: {:?}", view.phase) };
        let mf = MediaFoundation::open().unwrap();
        let segments = storage::recover(path.parent().unwrap(), |segment| mf.validate_recovery(segment))
            .unwrap();
        assert!(!segments.finalized.is_empty());
        assert!(path.metadata().unwrap().len() > 1024);
        if device_test {
            assert!(view.warnings.iter().all(|warning| !warning.contains("Micro")),
                "Cảnh báo micro: {:?}", view.warnings);
        }
        drop(webcam);
        println!("MP4 thử GDI: {}", path.display());
    }

    #[test]
    fn mixing_preserves_the_other_source_and_only_copies_selected_samples() {
        let sound = [100_i16.to_le_bytes(), (-200_i16).to_le_bytes()].concat();
        let packet = Packet { start: 0, frames: 3, pcm: sound.repeat(3) };
        let silent = Packet { start: 0, frames: 3, pcm: Vec::new() };
        let mut output = [0; 8];
        mix_packet(&packet, -1, 0..2, 0, &mut output);
        mix_packet(&silent, 0, 0..3, 0, &mut output);
        mix_packet(&packet, 1, 1..4, 0, &mut output);
        assert_eq!(output, [100, -200, 200, -400, 100, -200, 100, -200]);
    }

    #[test]
    fn production_encoder_exports_a_short_tail_and_recovers_from_a_stale_lock() {
        let folder = std::env::temp_dir().join(session_name());
        let mut session = Session::create(&folder).unwrap();
        let mf = MediaFoundation::open().unwrap();
        let format = Format { width: 320, height: 180, fps: FPS, audio: true };
        let mut picture = vec![128; (format.width * format.height * 3 / 2) as usize];
        picture[..(format.width * format.height) as usize].fill(64);
        let mut first_sample = 0_u64;
        for frames in [SEGMENT_FRAMES, 23] {
            write_chunk(&mf, &mut session, format, frames, |encoder, index, _| {
                let pcm: Vec<_> = (0..PCM_PER_FRAME).flat_map(|offset| {
                    let sample = first_sample + u64::from(offset);
                    let value = (8000.0 * (sample as f64 * std::f64::consts::TAU * 440.0 / f64::from(SAMPLE_RATE)).sin()) as i16;
                    let [a, b] = value.to_le_bytes();
                    [a, b, a, b]
                }).collect();
                first_sample += u64::from(PCM_PER_FRAME);
                encoder.video(&picture, index)?;
                encoder.audio(&pcm, index * PCM_PER_FRAME)?;
                Ok(true)
            }).unwrap();
        }
        assert!(Session::open_for_recovery(&folder).is_err());
        drop(session);
        fs::write(folder.join("session.lock"), []).unwrap();
        fs::write(folder.join("joined.mp4.partial"), b"interrupted export").unwrap();
        let partial = folder.join("segment-00000000000000000003.mp4.partial");
        fs::write(&partial, b"interrupted segment").unwrap();
        let job = Job::recover(folder.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while job.view().phase.busy() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        let view = job.view();
        let Phase::Saved(path) = view.phase else { panic!("{folder:?}: {:?}", view.phase) };
        assert_eq!(path.file_name().unwrap(), "recovered-001.mp4");
        mf.validate_segment(&path, format, SEGMENT_FRAMES + 23).unwrap();
        assert_eq!(fs::read(folder.join("joined.mp4.partial")).unwrap(), b"interrupted export");
        assert_eq!(fs::read(partial).unwrap(), b"interrupted segment");
        assert!(folder.join("session.lock").exists());
        println!("M4 synthetic recovery: {}", folder.display());
    }

    #[test]
    fn production_encoder_exports_a_single_1080p_frame_without_audio() {
        let folder = std::env::temp_dir().join(session_name());
        let mut session = Session::create(&folder).unwrap();
        let mf = MediaFoundation::open().unwrap();
        let format = Format { width: 1920, height: 1080, fps: FPS, audio: false };
        let picture = vec![128; (format.width * format.height * 3 / 2) as usize];
        let segment = write_chunk(&mf, &mut session, format, SEGMENT_FRAMES, |encoder, index, _| {
            if index == 1 {
                return Ok(false);
            }
            encoder.video(&picture, index)?;
            Ok(true)
        }).unwrap();
        let path = export(&mf, &session, &[segment.segment], false).unwrap();
        mf.validate_segment(&path, format, 1).unwrap();
        println!("M4 synthetic video only: {}", folder.display());
    }
}
