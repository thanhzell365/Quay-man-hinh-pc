//! Windows-native H.264/AAC encoding, validation and remuxing.
mod ffi;
pub(crate) mod webcam;

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{self, null, null_mut};
use std::time::Instant;

use self::ffi::*;
use crate::storage::{Segment, Session};

const MAJOR_TYPE: Guid = Guid::new(0x48eba18e_f8c9_4687_bf11_0a74c9f96a8f);
const SUBTYPE: Guid = Guid::new(0xf7e34c9a_42e8_4714_b74b_cb29d72c35e5);
const VIDEO: Guid = Guid::new(0x73646976_0000_0010_8000_00aa00389b71);
const AUDIO: Guid = Guid::new(0x73647561_0000_0010_8000_00aa00389b71);
const H264: Guid = Guid::new(0x34363248_0000_0010_8000_00aa00389b71);
const NV12: Guid = Guid::new(0x3231564e_0000_0010_8000_00aa00389b71);
const AAC: Guid = Guid::new(0x00001610_0000_0010_8000_00aa00389b71);
const PCM: Guid = Guid::new(0x00000001_0000_0010_8000_00aa00389b71);
const FRAME_SIZE: Guid = Guid::new(0x1652c33d_d6b2_4012_b834_72030849a37d);
const FRAME_RATE: Guid = Guid::new(0xc459a2e8_3d2c_4e44_b132_fee5156c7bb0);
const PIXEL_ASPECT_RATIO: Guid = Guid::new(0xc6376a1e_8d0a_4027_be45_6d9a0ad39bb6);
const INTERLACE_MODE: Guid = Guid::new(0xe2724bb8_e676_4806_b4b2_a8d6efb44ccd);
const AVG_BITRATE: Guid = Guid::new(0x20332624_fb0d_4d9e_bd0d_cbf6786c102e);
const MPEG2_PROFILE: Guid = Guid::new(0xad76a80b_2d5c_4e0b_b375_64e520137036);
const MPEG_SEQUENCE_HEADER: Guid = Guid::new(0x3c036de7_3ad0_4c9e_9216_ee6d6ac21cb3);
const USER_DATA: Guid = Guid::new(0xb6bc765f_4c3b_40a4_bd51_2535b66fe09d);
const AUDIO_CHANNELS: Guid = Guid::new(0x37e48bf5_645e_4c5b_89de_ada9e29b696a);
const AUDIO_RATE: Guid = Guid::new(0x5faeeae7_0290_4c31_9e8a_c534f68d9dba);
const AUDIO_BYTES_PER_SECOND: Guid = Guid::new(0x1aab75c8_cfef_451c_ab95_ac034b8e1731);
const AUDIO_BLOCK_ALIGNMENT: Guid = Guid::new(0x322de230_9eeb_43bd_ab7a_ff412251541d);
const AUDIO_BITS_PER_SAMPLE: Guid = Guid::new(0xf2deb57f_40fa_4764_aa33_ed4f2d1ff669);
const AAC_PAYLOAD_TYPE: Guid = Guid::new(0xbfbabe79_7434_4d1c_94f0_72a3b9e17188);
const CONTAINER_TYPE: Guid = Guid::new(0x150ff23f_4abc_478b_ac4f_e1916fba1cca);
const MPEG4: Guid = Guid::new(0xdc6cd05d_b9d0_40ef_bd35_fa622c1ab28a);
const CONTENT_TYPE: Guid = Guid::new(0xfc358289_3cb6_460c_a424_b6681260375a);
const DISABLE_THROTTLING: Guid = Guid::new(0x08b845d8_2b74_4afe_9d53_be16d2d5ae4f);
const DISABLE_CONVERTERS: Guid = Guid::new(0x98d5b065_1374_4847_8d5d_31520fee7156);
const CLEAN_POINT: Guid = Guid::new(0x9cdf01d8_a0f0_43ba_b077_eaa06cbd728a);
const DECODE_TIMESTAMP: Guid = Guid::new(0x73a954d4_09e2_4861_befc_94bd97c08e6e);

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
pub(crate) const FPS: u32 = 30;
const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u32 = 2;
const BLOCK_ALIGN: u32 = 2 * CHANNELS;
const FRAMES: u32 = 64; // At 30 fps and 48 kHz, 64 video frames span 100 AAC access units.
const PCM_CHUNK: u32 = 1024;
const AUDIO_FRAMES: u32 = FRAMES * (SAMPLE_RATE / FPS);
const SEGMENT_COUNT: u32 = 2;
const TICKS_PER_SECOND: i64 = 10_000_000;
const ROUNDING_TOLERANCE: i64 = 20;
const ALL_STREAMS: u32 = u32::MAX - 1;
const END_OF_STREAM: u32 = 0x02;

fn ticks(index: impl Into<i64>, rate: u32) -> i64 {
    index.into() * TICKS_PER_SECOND / i64::from(rate)
}

fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn run(folder: &Path) -> io::Result<()> {
    let mf = MediaFoundation::open()?;
    let mut session = Session::create(folder)?;
    let mut segments = Vec::new();
    let format = Format { width: WIDTH, height: HEIGHT, fps: FPS, audio: true };

    for index in 0..SEGMENT_COUNT {
        let start = Instant::now();
        let result = session.write_segment(
            |path| encode(&mf.platform, path, format, index),
            |path| mf.validate_segment(path, format, FRAMES),
        )?;
        println!("Đoạn {} | mã hóa, đóng và xác thực trong {:.0} ms",
            result.segment.path.display(), start.elapsed().as_secs_f64() * 1000.0);
        if let Some(error) = result.manifest_error {
            return Err(io::Error::other(format!("Đã lưu đoạn. Lỗi cập nhật manifest: {error}")));
        }
        segments.push(result.segment);
    }

    let output = mf.export(&session, &segments, false)?;
    println!("MP4 tổng hợp: {}", output.display());
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Format {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub audio: bool,
}

impl Format {
    fn check(self) -> io::Result<()> {
        if !(16..=1920).contains(&self.width) || !(16..=1080).contains(&self.height)
            || self.width % 2 != 0 || self.height % 2 != 0
            || self.fps == 0 || SAMPLE_RATE % self.fps != 0
        {
            return Err(invalid("Kích thước hoặc tốc độ hình H.264 không hợp lệ"));
        }
        Ok(())
    }
}

pub(crate) struct MediaFoundation {
    platform: Platform,
    _apartment: Apartment,
}

impl MediaFoundation {
    pub(crate) fn open() -> io::Result<Self> {
        let apartment = Apartment::open()?;
        Ok(Self { platform: Platform::start()?, _apartment: apartment })
    }

    pub(crate) fn encoder(&self, path: &Path, format: Format, bitrate: u32) -> io::Result<Encoder<'_>> {
        Encoder::open(&self.platform, path, format, bitrate)
    }

    pub(crate) fn validate_segment(&self, path: &Path, format: Format, frames: u32) -> io::Result<()> {
        let mp4 = Mp4::open(&self.platform, path)?;
        if mp4.format != format {
            return Err(invalid("MP4 sai cấu hình hình/tiếng"));
        }
        mp4.scan(Some(frames), |_, _, _| Ok(())).map(|_| ())
    }

    pub(crate) fn validate_recovery(&self, path: &Path) -> io::Result<()> {
        Mp4::open(&self.platform, path)?.scan(None, |_, _, _| Ok(())).map(|_| ())
    }

    pub(crate) fn export(&self, session: &Session, segments: &[Segment], recovery: bool) -> io::Result<std::path::PathBuf> {
        let info = std::cell::Cell::new(None);
        let write = |path: &Path| {
            info.set(Some(join(&self.platform, path, segments)?));
            Ok(())
        };
        let validate = |path: &Path| {
            let (format, frames) = info.get().ok_or_else(|| invalid("Thiếu thông tin bản ghép"))?;
            self.validate_segment(path, format, frames)
        };
        if recovery {
            session.write_recovery_export(write, validate)
        } else {
            session.write_export(write, validate)
        }
    }
}

fn byte_stream(mf: &Platform, path: &Path, write: bool) -> io::Result<Com<Unknown>> {
    const STGM_READ: u32 = 0;
    const STGM_READWRITE: u32 = 2;
    const STGM_SHARE_EXCLUSIVE: u32 = 0x10;
    const STGM_SHARE_DENY_NONE: u32 = 0x40;
    let mode = if write {
        STGM_READWRITE | STGM_SHARE_EXCLUSIVE
    } else {
        // Storage holds a write handle to deny new writers during validation.
        STGM_READ | STGM_SHARE_DENY_NONE
    };
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let stream = Com::<Unknown>::receive("SHCreateStreamOnFileEx", |out| {
            SHCreateStreamOnFileEx(wide.as_ptr(), mode, 0, 0, null_mut(), out)
        })?;
        Com::receive("MFCreateMFByteStreamOnStream", |out| {
            (mf.create_byte_stream)(stream.ptr(), out)
        })
    }
}

fn new_media_type(mf: &Platform, major: &Guid, subtype: &Guid) -> io::Result<Com<Attributes>> {
    let media = unsafe { Com::receive("MFCreateMediaType", |out| (mf.create_media_type)(out)) }?;
    media.set_guid(&MAJOR_TYPE, major)?;
    media.set_guid(&SUBTYPE, subtype)?;
    Ok(media)
}

fn video_type(mf: &Platform, subtype: &Guid, format: Format, bitrate: u32) -> io::Result<Com<Attributes>> {
    let media = new_media_type(mf, &VIDEO, subtype)?;
    media.set_u64(&FRAME_SIZE, pack(format.width, format.height))?;
    media.set_u64(&FRAME_RATE, pack(format.fps, 1))?;
    media.set_u64(&PIXEL_ASPECT_RATIO, pack(1, 1))?;
    media.set_u32(&INTERLACE_MODE, 2)?; // MFVideoInterlace_Progressive
    if subtype == &H264 {
        media.set_u32(&AVG_BITRATE, bitrate)?;
        media.set_u32(&MPEG2_PROFILE, 66)?; // H.264 baseline, no B-frames
    }
    Ok(media)
}

fn audio_type(mf: &Platform, subtype: &Guid) -> io::Result<Com<Attributes>> {
    let media = new_media_type(mf, &AUDIO, subtype)?;
    media.set_u32(&AUDIO_RATE, SAMPLE_RATE)?;
    media.set_u32(&AUDIO_CHANNELS, CHANNELS)?;
    media.set_u32(&AUDIO_BITS_PER_SAMPLE, 16)?;
    if subtype == &PCM {
        media.set_u32(&AUDIO_BLOCK_ALIGNMENT, BLOCK_ALIGN)?;
        media.set_u32(&AUDIO_BYTES_PER_SECOND, SAMPLE_RATE * BLOCK_ALIGN)?;
    } else {
        media.set_u32(&AUDIO_BYTES_PER_SECOND, 16_000)?;
        media.set_u32(&AAC_PAYLOAD_TYPE, 0)?; // Raw AAC access units for MP4.
    }
    Ok(media)
}

fn writer(mf: &Platform, path: &Path, remux: bool) -> io::Result<Com<SinkWriter>> {
    let bytes = byte_stream(mf, path, true)?;
    let attrs: Com<Attributes> = unsafe {
        Com::receive("MFCreateAttributes", |out| (mf.create_attributes)(out, 3))
    }?;
    attrs.set_guid(&CONTAINER_TYPE, &MPEG4)?;
    attrs.set_u32(&DISABLE_THROTTLING, 1)?;
    if remux {
        attrs.set_u32(&DISABLE_CONVERTERS, 1)?;
    }
    unsafe {
        Com::receive("MFCreateSinkWriterFromURL", |out| {
            (mf.create_writer)(null(), bytes.ptr(), attrs.ptr(), out)
        })
    }
}

impl Com<SinkWriter> {
    fn track(&self, output: &Com<Attributes>, input: &Com<Attributes>) -> io::Result<u32> {
        let mut index = 0;
        check(
            unsafe { (self.vtable().add_stream)(self.ptr(), output.ptr(), &mut index) },
            "IMFSinkWriter::AddStream",
        )?;
        check(
            unsafe { (self.vtable().set_input)(self.ptr(), index, input.ptr(), null_mut()) },
            "IMFSinkWriter::SetInputMediaType",
        )?;
        Ok(index)
    }

    fn begin(&self) -> io::Result<()> {
        check(unsafe { (self.vtable().begin)(self.ptr()) }, "IMFSinkWriter::BeginWriting")
    }

    fn write(&self, track: u32, sample: &Com<Sample>) -> io::Result<()> {
        check(
            unsafe { (self.vtable().write)(self.ptr(), track, sample.ptr()) },
            "IMFSinkWriter::WriteSample",
        )
    }

    fn finish(self) -> io::Result<()> {
        check(unsafe { (self.vtable().finalize)(self.ptr()) }, "IMFSinkWriter::Finalize")
    }
}

pub(crate) struct Encoder<'a> {
    mf: &'a Platform,
    writer: Com<SinkWriter>,
    format: Format,
    video: u32,
    audio: Option<u32>,
}

impl<'a> Encoder<'a> {
    fn open(mf: &'a Platform, path: &Path, format: Format, bitrate: u32) -> io::Result<Self> {
        format.check()?;
        let writer = writer(mf, path, false)?;
        let video = writer.track(
            &video_type(mf, &H264, format, bitrate)?,
            &video_type(mf, &NV12, format, bitrate)?,
        )?;
        let audio = if format.audio {
            Some(writer.track(&audio_type(mf, &AAC)?, &audio_type(mf, &PCM)?)?)
        } else {
            None
        };
        writer.begin()?;
        Ok(Self { mf, writer, format, video, audio })
    }

    pub(crate) fn video(&self, nv12: &[u8], frame: u32) -> io::Result<()> {
        if nv12.len() != (self.format.width * self.format.height * 3 / 2) as usize {
            return Err(invalid("Kích thước mẫu NV12 sai"));
        }
        self.write(self.video, nv12, frame, 1, self.format.fps)
    }

    pub(crate) fn audio(&self, pcm: &[u8], first: u32) -> io::Result<()> {
        let track = self.audio.ok_or_else(|| invalid("Phiên không có track tiếng"))?;
        if pcm.is_empty() || pcm.len() % BLOCK_ALIGN as usize != 0 {
            return Err(invalid("Kích thước mẫu PCM sai"));
        }
        self.write(track, pcm, first, (pcm.len() / BLOCK_ALIGN as usize) as u32, SAMPLE_RATE)
    }

    fn write(&self, track: u32, bytes: &[u8], first: u32, count: u32, rate: u32) -> io::Result<()> {
        let pts = ticks(first, rate);
        self.writer.write(track, &sample(self.mf, bytes, pts, ticks(first + count, rate) - pts)?)
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        self.writer.finish()
    }
}

fn encode(mf: &Platform, path: &Path, format: Format, segment: u32) -> io::Result<()> {
    let writer = Encoder::open(mf, path, format, 1_000_000)?;

    let mut picture = vec![0; (WIDTH * HEIGHT * 3 / 2) as usize];
    let mut sound = Vec::with_capacity((PCM_CHUNK * BLOCK_ALIGN) as usize);
    let (mut frame, mut pcm_frame) = (0, 0);
    while frame < FRAMES || pcm_frame < AUDIO_FRAMES {
        let v_time = ticks(frame, FPS);
        let a_time = ticks(pcm_frame, SAMPLE_RATE);
        if frame < FRAMES && (pcm_frame == AUDIO_FRAMES || v_time <= a_time) {
            pattern(&mut picture, segment * FRAMES + frame);
            writer.video(&picture, frame)?;
            frame += 1;
        } else {
            let count = PCM_CHUNK.min(AUDIO_FRAMES - pcm_frame);
            sine(&mut sound, segment * AUDIO_FRAMES + pcm_frame, count);
            writer.audio(&sound, pcm_frame)?;
            pcm_frame += count;
        }
    }
    writer.finish()
}

fn sample(mf: &Platform, bytes: &[u8], time: i64, duration: i64) -> io::Result<Com<Sample>> {
    let size = u32::try_from(bytes.len()).map_err(|_| invalid("Mẫu quá lớn"))?;
    unsafe {
        let buffer = Com::<Buffer>::receive("MFCreateMemoryBuffer", |out| (mf.create_memory_buffer)(size, out))?;
        let mut data = null_mut();
        let mut capacity = 0;
        check((buffer.vtable().lock)(buffer.ptr(), &mut data, &mut capacity, null_mut()), "IMFMediaBuffer::Lock")?;
        let valid = !data.is_null() && capacity >= size;
        if valid {
            ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        }
        check((buffer.vtable().unlock)(buffer.ptr()), "IMFMediaBuffer::Unlock")?;
        if !valid {
            return Err(invalid("Bộ đệm Media Foundation không đủ chỗ"));
        }
        check((buffer.vtable().set_length)(buffer.ptr(), size), "IMFMediaBuffer::SetCurrentLength")?;
        let sample = Com::<Sample>::receive("MFCreateSample", |out| (mf.create_sample)(out))?;
        check((sample.vtable().add_buffer)(sample.ptr(), buffer.ptr()), "IMFSample::AddBuffer")?;
        check((sample.vtable().set_duration)(sample.ptr(), duration), "IMFSample::SetSampleDuration")?;
        sample.set_time(time)?;
        Ok(sample)
    }
}

fn pattern(picture: &mut [u8], frame: u32) {
    let width = WIDTH as usize;
    let (luma, chroma) = picture.split_at_mut((WIDTH * HEIGHT) as usize);
    let levels = [180, 168, 145, 133, 63, 51, 28, 16];
    let colors = [(128, 128), (44, 142), (156, 44), (72, 58),
        (184, 198), (100, 212), (212, 114), (128, 128)];
    for (y, row) in luma.chunks_exact_mut(width).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let bar = x * levels.len() / width;
            let moving = (x + frame as usize * 6) % width < 32 && y >= 256;
            *pixel = if moving { 235 } else { levels[bar] };
        }
    }
    for row in chroma.chunks_exact_mut(width) {
        for (x, uv) in row.chunks_exact_mut(2).enumerate() {
            let (u, v) = colors[x * 2 * colors.len() / width];
            uv.copy_from_slice(&[u, v]);
        }
    }
}

fn sine(sound: &mut Vec<u8>, first_frame: u32, count: u32) {
    sound.clear();
    let angular_step = std::f64::consts::TAU * 440.0 / f64::from(SAMPLE_RATE);
    for frame in first_frame..first_frame + count {
        let value = ((f64::from(frame) * angular_step).sin() * 8192.0) as i16;
        for _ in 0..CHANNELS {
            sound.extend_from_slice(&value.to_le_bytes());
        }
    }
}

impl Com<Sample> {
    fn byte_len(&self) -> io::Result<u32> {
        let mut size = 0;
        check(
            unsafe { (self.vtable().total_length)(self.ptr(), &mut size) },
            "IMFSample::GetTotalLength",
        )?;
        Ok(size)
    }

    fn timing(&self) -> io::Result<(i64, i64)> {
        let (mut time, mut duration) = (0, 0);
        unsafe {
            check((self.vtable().get_time)(self.ptr(), &mut time), "IMFSample::GetSampleTime")?;
            check((self.vtable().get_duration)(self.ptr(), &mut duration), "IMFSample::GetSampleDuration")?;
        }
        Ok((time, duration))
    }

    fn set_time(&self, time: i64) -> io::Result<()> {
        check(unsafe { (self.vtable().set_time)(self.ptr(), time) }, "IMFSample::SetSampleTime")
    }

    fn shift(&self, time: i64, offset: i64) -> io::Result<()> {
        let add_offset = |value: i64| value.checked_add(offset).ok_or_else(|| invalid("Tràn timestamp"));
        if let Some(decode_time) = self.get_u64(&DECODE_TIMESTAMP)? {
            self.set_u64(&DECODE_TIMESTAMP, add_offset(decode_time as i64)? as u64)?;
        }
        self.set_time(add_offset(time)?)
    }
}

struct Track {
    index: u32,
    media: Com<Attributes>,
    config: Vec<u8>,
}

struct Mp4 {
    reader: Com<SourceReader>,
    video: Track,
    audio: Option<Track>,
    format: Format,
}

impl Mp4 {
    fn open(mf: &Platform, path: &Path) -> io::Result<Self> {
        let bytes = byte_stream(mf, path, false)?;
        bytes.attributes()?.set_string(&CONTENT_TYPE, "video/mp4")?;
        let reader: Com<SourceReader> = unsafe {
            Com::receive("MFCreateSourceReaderFromByteStream", |out| {
                (mf.create_reader)(bytes.ptr(), null_mut(), out)
            })
        }?;
        let mut video = None;
        let mut audio = None;
        for index in 0..2 {
            let Some(media) = reader.native_type(index)? else { break };
            let (slot, codec_config) = match (media.get_guid(&MAJOR_TYPE)?, media.get_guid(&SUBTYPE)?) {
                (VIDEO, H264) => (&mut video, &MPEG_SEQUENCE_HEADER),
                (AUDIO, AAC) if media.get_u32(&AUDIO_RATE)? == Some(SAMPLE_RATE)
                    && media.get_u32(&AUDIO_CHANNELS)? == Some(CHANNELS) =>
                {
                    (&mut audio, &USER_DATA)
                }
                _ => return Err(invalid("MP4 sai định dạng track H.264/AAC")),
            };
            if slot.is_some() {
                return Err(invalid("MP4 trùng loại track"));
            }
            let config = media.get_blob(codec_config)?;
            *slot = Some(Track { index, media, config });
        }
        if reader.native_type(2)?.is_some() {
            return Err(invalid("MP4 có track thừa"));
        }
        reader.select(ALL_STREAMS, false)?;
        let video = video.ok_or_else(|| invalid("MP4 thiếu track H.264"))?;
        let dimensions = video.media.get_u64(&FRAME_SIZE)?.ok_or_else(|| invalid("Thiếu kích thước hình"))?;
        let rate = video.media.get_u64(&FRAME_RATE)?.ok_or_else(|| invalid("Thiếu tốc độ hình"))?;
        let denominator = u64::from(rate as u32);
        if denominator == 0 {
            return Err(invalid("Tốc độ hình không hợp lệ"));
        }
        let format = Format {
            width: (dimensions >> 32) as u32,
            height: dimensions as u32,
            fps: (((rate >> 32) + denominator / 2) / denominator) as u32,
            audio: audio.is_some(),
        };
        format.check()?;
        reader.select(video.index, true)?;
        if let Some(audio) = &audio {
            reader.select(audio.index, true)?;
        }
        Ok(Self { reader, video, audio, format })
    }

    fn scan(
        &self,
        expected_frames: Option<u32>,
        mut on_sample: impl FnMut(usize, &Com<Sample>, i64) -> io::Result<()>,
    ) -> io::Result<[Timeline; 2]> {
        let mut tracks = [Timeline::default(), Timeline::default()];
        let mut ended = [false, self.audio.is_none()];
        while !ended.iter().all(|done| *done) {
            let (mut stream, mut flags, mut time) = (0, 0, 0);
            let sample: Option<Com<Sample>> = unsafe {
                Com::receive_optional("IMFSourceReader::ReadSample", |out| {
                    (self.reader.vtable().read)(self.reader.ptr(), ALL_STREAMS, 0, &mut stream,
                        &mut flags, &mut time, out)
                })
            }?;
            let track = if stream == self.video.index {
                0
            } else if self.audio.as_ref().is_some_and(|audio| stream == audio.index) {
                1
            } else {
                return Err(invalid(format!("Track MP4 không xác định: {stream}")));
            };
            if flags & !END_OF_STREAM != 0 || ended[track] {
                return Err(invalid(format!("Track {stream}: cờ Source Reader 0x{flags:X}")));
            }
            if let Some(sample) = sample {
                if sample.byte_len()? == 0 {
                    return Err(invalid(format!("Track {stream}: mẫu MP4 rỗng")));
                }
                if track == 0 && tracks[track].count == 0
                    && sample.get_u32(&CLEAN_POINT)? != Some(1)
                {
                    return Err(invalid("Đoạn H.264 thiếu khung khóa đầu"));
                }
                let (pts, duration) = sample.timing()?;
                if time != pts {
                    return Err(invalid("Timestamp Source Reader và mẫu khác nhau"));
                }
                tracks[track].push(pts, duration).map_err(|error| invalid(format!("Track {stream}: {error}")))?;
                on_sample(track, &sample, pts)?;
            } else if flags & END_OF_STREAM == 0 {
                return Err(invalid(format!("Track {stream} không có mẫu tại {time}")));
            }
            if flags & END_OF_STREAM != 0 {
                self.reader.select(stream, false)?;
                ended[track] = true;
            }
        }
        let video = &tracks[0];
        let audio = &tracks[1];
        let expected = ticks(video.count, self.format.fps);
        let pcm_frames = u64::from(video.count) * u64::from(SAMPLE_RATE / self.format.fps);
        let aac_packets = pcm_frames.div_ceil(u64::from(PCM_CHUNK));
        let audio_end = ticks(aac_packets as i64 * i64::from(PCM_CHUNK), SAMPLE_RATE);
        if video.count == 0
            || expected_frames.is_some_and(|count| video.count != count)
            || video.end.abs_diff(expected) > ROUNDING_TOLERANCE as u64
            || self.format.audio && (u64::from(audio.count) != aac_packets
                || audio.end.abs_diff(audio_end) > ROUNDING_TOLERANCE as u64)
        {
            return Err(invalid(format!(
                "Thời lượng/số mẫu sai: hình {} mẫu, {} tick; tiếng {} mẫu, {} tick; đích {expected} tick",
                video.count, video.end, audio.count, audio.end,
            )));
        }
        Ok(tracks)
    }
}

#[derive(Default)]
struct Timeline {
    count: u32,
    end: i64,
}

impl Timeline {
    fn push(&mut self, pts: i64, duration: i64) -> io::Result<()> {
        if duration <= ROUNDING_TOLERANCE || pts < 0 || pts.abs_diff(self.end) > ROUNDING_TOLERANCE as u64 {
            return Err(invalid(format!("Mẫu thứ {}: PTS {pts}, thời lượng {duration}, mốc chờ {}", self.count, self.end)));
        }
        self.end = pts.checked_add(duration).ok_or_else(|| invalid("Tràn thời lượng track"))?;
        self.count = self.count.checked_add(1).ok_or_else(|| invalid("Tràn số mẫu track"))?;
        Ok(())
    }
}

fn join(mf: &Platform, path: &Path, segments: &[Segment]) -> io::Result<(Format, u32)> {
    let read = |segment: &Segment| {
        Mp4::open(mf, &segment.path)
            .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", segment.path.display())))
    };
    let (head, tail) = segments.split_first().ok_or_else(|| invalid("Phiên chưa có đoạn"))?;
    let first = read(head)?;
    let writer = writer(mf, path, true)?;
    let mut sink_tracks = vec![writer.track(&first.video.media, &first.video.media)?];
    if let Some(audio) = &first.audio {
        sink_tracks.push(writer.track(&audio.media, &audio.media)?);
    }
    writer.begin()?;
    let format = first.format;
    let mut frames = 0_u32;
    let mut ends = [0_i64; 2];
    let mut copy = |mp4: &Mp4| -> io::Result<()> {
        let offset = ticks(frames, format.fps);
        if ends[..sink_tracks.len()].iter().any(|end| end.abs_diff(offset) > ROUNDING_TOLERANCE as u64) {
            return Err(invalid("Đoạn giữa phiên có biên hình/tiếng lệch, không thể ghép liên tục"));
        }
        let tracks = mp4.scan(None, |track, sample, pts| {
            sample.shift(pts, offset)?;
            writer.write(sink_tracks[track], sample)
        })?;
        frames = frames.checked_add(tracks[0].count).ok_or_else(|| invalid("Tràn số khung hình"))?;
        ends = tracks.map(|track| offset + track.end);
        Ok(())
    };
    copy(&first)?;
    for segment in tail {
        let next = read(segment)?;
        if next.format != format || next.video.config != first.video.config
            || next.audio.as_ref().map(|track| &track.config) != first.audio.as_ref().map(|track| &track.config)
        {
            return Err(invalid(format!("{}: cấu hình codec khác đoạn đầu", segment.path.display())));
        }
        copy(&next)?;
    }
    writer.finish()?;
    Ok((format, frames))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_clocks_meet_at_segment_boundary() {
        assert_eq!(ticks(FRAMES, FPS), ticks(AUDIO_FRAMES, SAMPLE_RATE));
        assert_eq!(AUDIO_FRAMES % PCM_CHUNK, 0);
        let durations: i64 = (0..FRAMES).map(|i| ticks(i + 1, FPS) - ticks(i, FPS)).sum();
        assert_eq!(durations, ticks(FRAMES, FPS));
        assert_eq!(ticks(2 * FRAMES, FPS), ticks(2 * AUDIO_FRAMES, SAMPLE_RATE));
    }

    #[test]
    fn timeline_rejects_gaps_overlaps_and_invalid_durations() {
        let mut timeline = Timeline::default();
        timeline.push(0, 333_333).unwrap();
        assert!(timeline.push(333_333, 0).is_err());
        assert!(timeline.push(320_000, 333_333).is_err());
        assert!(timeline.push(350_000, 333_333).is_err());
        timeline.push(333_334, 333_333).unwrap();
        assert_eq!(timeline.count, 2);
        assert_eq!(timeline.end, 666_667);
    }
}
