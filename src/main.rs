#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod effects;
#[cfg(windows)]
mod media_foundation;
#[cfg(windows)]
mod recording;
#[cfg(windows)]
mod region;
#[cfg(windows)]
mod storage;
#[cfg(windows)]
mod ui;
mod wasapi;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "quay-man-hinh-m0 <synthetic|record-primary-with-system-audio|mf-synthetic> <thu-muc-moi>";
const SEGMENTS: [&str; 2] = ["segment-000.mp4", "segment-001.mp4"];
const JOINED: &str = "joined.mp4";

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(window: *mut std::ffi::c_void, text: *const u16,
        caption: *const u16, flags: u32) -> i32;
}

#[cfg(windows)]
fn report_gui_error(error: &str) {
    eprintln!("Không mở được Phòng quay: {error}");
    let message: Vec<u16> = format!("Không mở được Phòng quay:\n{error}")
        .encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "Phòng quay".encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), 0x10) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Synthetic,
    Record,
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Option<(Mode, PathBuf)> {
    let mode = match args.next()?.to_str()? {
        "synthetic" => Mode::Synthetic,
        "record-primary-with-system-audio" => Mode::Record,
        _ => return None,
    };
    let output = PathBuf::from(args.next()?);
    if output.as_os_str().is_empty() || args.next().is_some() {
        return None;
    }
    Some((mode, output))
}

fn run_tool(command: &mut Command) -> io::Result<()> {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{}: {status}",
            command.get_program().to_string_lossy()
        )))
    }
}

fn encode(mode: Mode, output: &Path) -> io::Result<()> {
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.current_dir(output).args([
        "-hide_banner", "-v", "warning", "-nostdin", "-n",
    ]);

    let audio = match mode {
        Mode::Synthetic => {
            ffmpeg.args([
                "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30",
                "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000",
            ]);
            None
        }
        Mode::Record => {
            let audio = wasapi::Loopback::open_default()?;
            let size = wasapi::primary_size()?;
            ffmpeg
                .args([
                    "-thread_queue_size", "16", "-f", "gdigrab",
                    "-framerate", "30", "-video_size",
                ])
                .arg(size)
                .args([
                    "-offset_x", "0", "-offset_y", "0", "-i", "desktop",
                    "-thread_queue_size", "128", "-f", "s16le", "-ar", "48000",
                    "-ac", "2", "-probesize", "32", "-analyzeduration", "0",
                    "-i", "pipe:0",
                ]);
            Some(audio)
        }
    };

    ffmpeg.args([
        "-map", "0:v:0", "-map", "1:a:0", "-t", "60",
        "-vf", "scale=w='min(1920,iw)':h='min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
        "-r", "30", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast",
        "-g", "900", "-bf", "0", "-force_key_frames", "30",
        "-c:a", "aac", "-ar", "48000", "-ac", "2", "-b:a", "128k",
        "-f", "segment", "-segment_format", "mp4", "-segment_times", "30",
        "-reset_timestamps", "1", "segment-%03d.mp4",
    ]);

    if let Some(audio) = audio {
        let mut child = ffmpeg.stdin(Stdio::piped()).spawn()?;
        let mut stdin = child.stdin.take().expect("stdin được mở bằng pipe");
        let audio_result = audio.write_pcm(&mut stdin);
        drop(stdin);
        let status = child.wait()?;
        audio_result?;
        if !status.success() {
            return Err(io::Error::other(format!("ffmpeg ghi: {status}")));
        }
        Ok(())
    } else {
        run_tool(&mut ffmpeg)
    }
}

fn verify(output: &Path, name: &str, expected_seconds: f64) -> io::Result<()> {
    let probe = Command::new("ffprobe")
        .current_dir(output)
        .args([
            "-v", "error", "-show_entries", "format=duration",
            "-of", "default=noprint_wrappers=1:nokey=1", name,
        ])
        .output()?;
    let duration = String::from_utf8_lossy(&probe.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| (expected_seconds - 1.0..=expected_seconds + 1.0).contains(seconds));
    let seconds = duration.filter(|_| probe.status.success())
        .ok_or_else(|| io::Error::other(format!("Thời lượng không hợp lệ: {name}")))?;
    run_tool(Command::new("ffmpeg").current_dir(output).args([
        "-v", "error", "-xerror", "-nostdin", "-i", name,
        "-map", "0:v:0", "-map", "0:a:0", "-f", "null", "NUL",
    ]))?;
    println!("{name}: {seconds:.3} giây, giải mã được cả hình và tiếng");
    Ok(())
}

fn first_video_end(output: &Path) -> io::Result<f64> {
    let probe = Command::new("ffprobe")
        .current_dir(output)
        .args([
            "-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=start_time,duration", "-of", "csv=p=0",
            SEGMENTS[0],
        ])
        .output()?;
    let fields = String::from_utf8_lossy(&probe.stdout);
    let (start, duration) = fields.trim().split_once(',')
        .and_then(|(start, duration)| Some((start.parse::<f64>().ok()?, duration.parse::<f64>().ok()?)))
        .filter(|(start, duration)| {
            probe.status.success() && (0.0..=1.0).contains(start) && (29.0..=31.0).contains(duration)
        })
        .ok_or_else(|| io::Error::other("Không đọc được mốc kết thúc track hình đoạn đầu"))?;
    Ok(start + duration)
}

fn run(mode: Mode, output: &Path) -> io::Result<()> {
    // Kiểm tra công cụ trước khi tạo thư mục hoặc mở WASAPI.
    for program in ["ffmpeg", "ffprobe"] {
        let status = Command::new(program).arg("-version").stdout(Stdio::null()).status()?;
        if !status.success() {
            return Err(io::Error::other(format!("{program}: {status}")));
        }
    }
    fs::create_dir(output)?;
    encode(mode, output)?;
    for segment in SEGMENTS {
        verify(output, segment, 30.0)?;
    }
    // AAC có thể chạy qua mốc cắt. Dùng mốc cuối track hình thay vì
    // thời lượng container để concat không tính phần dư đó hai lần.
    let split = first_video_end(output)?;
    fs::write(
        output.join("segments.ffconcat"),
        format!("ffconcat version 1.0\nfile segment-000.mp4\nduration {split:.6}\nfile segment-001.mp4\n"),
    )?;
    let pending = "joined-pending.mp4";
    run_tool(Command::new("ffmpeg").current_dir(output).args([
        "-v", "warning", "-nostdin", "-n", "-f", "concat", "-safe", "1",
        "-i", "segments.ffconcat", "-map", "0:v:0", "-map", "0:a:0",
        "-c", "copy", "-movflags", "+faststart", pending,
    ]))?;
    verify(output, pending, 60.0)?;
    // hard_link tạo tên hoàn tất mà không thay thế kết quả đã có.
    fs::hard_link(output.join(pending), output.join(JOINED))?;
    println!("MP4: {}", output.join(JOINED).display());
    Ok(())
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    #[cfg(windows)]
    if args.peek().is_none() {
        return match ui::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                report_gui_error(&error.to_string());
                ExitCode::FAILURE
            }
        };
    }
    #[cfg(windows)]
    if args.peek().is_some_and(|arg| arg == "mf-synthetic") {
        args.next();
        let Some(output) = args.next().filter(|path| !path.is_empty()) else {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        };
        if args.next().is_some() {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
        return match media_foundation::run(Path::new(&output)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Media Foundation lỗi: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let Some((mode, output)) = parse_args(args) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    match run(mode, &output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("M0 lỗi: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_requires_an_explicit_mode_and_output() {
        assert_eq!(parse_args([].into_iter()), None);
        assert_eq!(parse_args(["record", "out"].map(OsString::from).into_iter()), None);
        assert_eq!(
            parse_args(["record-primary-with-system-audio"].map(OsString::from).into_iter()),
            None
        );
        assert_eq!(
            parse_args(["record-primary-with-system-audio", "out"].map(OsString::from).into_iter()),
            Some((Mode::Record, PathBuf::from("out")))
        );
        assert_eq!(
            parse_args(["synthetic", "out"].map(OsString::from).into_iter()),
            Some((Mode::Synthetic, PathBuf::from("out")))
        );
    }
}
