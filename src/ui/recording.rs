use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::thread;

use eframe::egui::{self, Context, RichText, Ui};

use super::{INK, MUTED, PRIMARY, RECORD, action_button, section};
use crate::recording::{self, Config, Job, Phase, View};
use crate::storage;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryFilter {
    All,
    Guide,
    Meeting,
}

impl LibraryFilter {
    fn matches(self, purpose: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Guide => purpose == Some("guide"),
            Self::Meeting => purpose == Some("meeting"),
        }
    }
}

struct RecentVideo {
    path: PathBuf,
    purpose: Option<String>,
    size: u64,
}

type ScanResult = Result<(Vec<PathBuf>, Vec<RecentVideo>), String>;
const STOP: egui::Color32 = RECORD;

pub(super) struct Recording {
    folder: String,
    job: Option<Job>,
    view: Option<View>,
    error: Option<String>,
    pending: Vec<PathBuf>,
    recent: Vec<RecentVideo>,
    filter: LibraryFilter,
    scan_error: Option<String>,
    library_error: Option<String>,
    scan: Option<(PathBuf, Receiver<ScanResult>)>,
    scan_folder: Option<PathBuf>,
    confirm_delete: Option<PathBuf>,
    confirm_close: bool,
    close_after: bool,
}

impl Recording {
    pub(super) fn new() -> Self {
        let mut recording = Self {
            folder: recording::preferred_folder().to_string_lossy().into_owned(),
            job: None, view: None, error: None, pending: Vec::new(), recent: Vec::new(),
            filter: LibraryFilter::All, scan_error: None, library_error: None, scan: None,
            scan_folder: None, confirm_delete: None, confirm_close: false, close_after: false,
        };
        recording.queue_scan();
        recording
    }

    pub(super) fn busy(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.phase.busy())
    }

    pub(super) fn refreshing(&self) -> bool {
        self.scan.is_some() || self.scan_folder.is_some()
    }

    pub(super) fn path(&self) -> Result<PathBuf, String> {
        let path = self.folder.trim();
        if path.is_empty() {
            return Err("Nhập đường dẫn thư mục lưu đã tồn tại.".into());
        }
        Ok(PathBuf::from(path))
    }

    pub(super) fn start(&mut self, config: Config) {
        self.set_job(Job::start(config));
    }

    pub(super) fn take_preview(&self) -> Option<crate::capture::Snapshot> {
        self.job.as_ref().and_then(Job::take_preview)
    }

    pub(super) fn zoomed(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.zoomed && view.phase.busy())
    }

    pub(super) fn paused(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.phase == Phase::Paused)
    }

    pub(super) fn overlay_status(&self) -> &'static str {
        match self.view.as_ref().map(|view| &view.phase) {
            Some(Phase::Preparing) => "ĐANG CHUẨN BỊ",
            Some(Phase::Recording) => "ĐANG QUAY",
            Some(Phase::WaitingForPicture) => "ĐANG CHỜ HÌNH",
            Some(Phase::Paused) => "TẠM DỪNG",
            Some(Phase::Finishing) => "ĐANG LƯU VIDEO",
            Some(Phase::Saved(_)) => "ĐÃ LƯU VIDEO",
            Some(Phase::Cancelled) => "ĐÃ HỦY",
            Some(Phase::Failed(_)) => "LỖI GHI HÌNH",
            None => "ĐANG ĐẾM NGƯỢC",
        }
    }

    pub(super) fn overlay_elapsed(&self) -> String {
        self.view.as_ref().map_or_else(|| "00:00:00".into(), |view| {
            let seconds = view.elapsed_frames / u64::from(view.fps.max(1));
            format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
        })
    }

    pub(super) fn overlay_can_pause(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            matches!(view.phase, Phase::Recording | Phase::Paused)
        })
    }

    pub(super) fn overlay_can_stop(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.phase.can_stop())
    }

    pub(super) fn overlay_toggle_pause(&self) {
        if let Some(job) = &self.job {
            job.toggle_pause();
        }
    }

    pub(super) fn overlay_stop(&mut self) {
        self.stop();
    }

    fn set_job(&mut self, job: std::io::Result<Job>) {
        self.error = None;
        match job {
            Ok(job) => {
                self.view = Some(job.view());
                self.job = Some(job);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn stop(&mut self) {
        if let Some(job) = &self.job {
            job.stop();
        }
    }

    pub(super) fn update(&mut self, ctx: &Context) {
        if let Some(job) = &self.job {
            let was_busy = self.busy();
            let view = job.view();
            self.view = Some(view);
            if was_busy && !self.busy() {
                self.queue_scan();
                if self.close_after {
                    self.close_after = false;
                    if self.view.as_ref().is_some_and(|view| matches!(view.phase, Phase::Saved(_) | Phase::Cancelled)) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }
        self.update_scan();
        if let Some(path) = self.confirm_delete.clone() {
            egui::Modal::new(egui::Id::new("delete-video")).show(ctx, |ui| {
                ui.heading("Xóa video này?");
                ui.label(path.display().to_string());
                ui.label("Chỉ xóa file MP4 đã chọn. Các đoạn và dữ liệu phiên khác vẫn được giữ lại.");
                ui.horizontal(|ui| {
                    if ui.button("Giữ video").clicked() {
                        self.confirm_delete = None;
                    }
                    if ui.add_enabled(!self.busy(), egui::Button::new("Xóa file MP4")).clicked() {
                        self.confirm_delete = None;
                        self.library_error = delete_video(&path, &self.recent).err();
                        self.queue_scan();
                    }
                });
            });
        }
        if ctx.input(|input| input.viewport().close_requested()) && self.busy() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.view.as_ref().is_some_and(|view| view.phase == Phase::Finishing) {
                self.close_after = true;
            } else {
                self.confirm_close = true;
            }
        }
        if self.confirm_close && self.busy() {
            egui::Modal::new(egui::Id::new("stop-and-close")).show(ctx, |ui| {
                ui.heading("Dừng quay và đóng Phòng quay?");
                ui.label("Phòng quay sẽ đóng sau khi xử lý các đoạn đã ghi.");
                ui.horizontal(|ui| {
                    if ui.button("Giữ cửa sổ").clicked() {
                        self.confirm_close = false;
                    }
                    if ui.button("Dừng và đóng").clicked() {
                        self.confirm_close = false;
                        self.close_after = true;
                        self.stop();
                    }
                });
            });
        } else if !self.busy() {
            self.confirm_close = false;
        }
    }

    fn queue_scan(&mut self) {
        self.scan_folder = self.path().ok();
    }

    fn update_scan(&mut self) {
        if let Some((folder, scan)) = &self.scan {
            let result = match scan.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err("Luồng tìm phiên đã dừng".into())),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                let current = self.path().ok().as_ref() == Some(folder);
                self.scan = None;
                if current && self.scan_folder.is_none() {
                    match result {
                        Ok((pending, recent)) => {
                            self.pending = pending;
                            self.recent = recent;
                            self.scan_error = None;
                        }
                        Err(error) => {
                            self.pending.clear();
                            self.scan_error = Some(error);
                        }
                    }
                }
            }
        }
        if self.scan.is_none() && let Some(folder) = self.scan_folder.take() {
            let (send, receive) = sync_channel(1);
            let path = folder.clone();
            match thread::Builder::new().name("session-discovery".into()).spawn(move || {
                let result = storage::pending_sessions(&path)
                    .and_then(|pending| recent_videos(&path).map(|recent| (pending, recent)))
                    .map_err(|error| format!("Không tìm được phiên trong {} · {error}", path.display()));
                let _ = send.send(result);
            }) {
                Ok(_) => self.scan = Some((folder, receive)),
                Err(error) => self.scan_error = Some(error.to_string()),
            }
        }
    }

    pub(super) fn show_folder(&mut self, ui: &mut Ui, starting: bool) {
        let busy = self.busy();
        ui.label("Đường dẫn thư mục đã tồn tại");
        let response = ui.add_enabled(
            !busy,
            egui::TextEdit::singleline(&mut self.folder)
                .desired_width(ui.available_width())
                .margin(egui::Margin::symmetric(10, 8)),
        );
        if response.changed() {
            self.pending.clear();
            self.recent.clear();
            self.scan_error = None;
            self.scan_folder = None;
        }
        let scan = ui.add_enabled(!busy, egui::Button::new("Tìm phiên dang dở"));
        if response.lost_focus() || scan.clicked() {
            self.queue_scan();
        }
        if ui.button("Mở thư mục lưu").clicked() {
            self.error = self.path().and_then(|path| super::open_path(&path)).err();
        }
        if !busy && !starting {
            self.show_recovery(ui);
        }
    }

    pub(super) fn show_actions(&mut self, ui: &mut Ui, blocker: Option<&str>, show_details: &mut bool) -> bool {
        let busy = self.busy();
        let mut start = false;
        if busy {
            ui.horizontal(|ui| {
                let can_stop = self.view.as_ref().is_some_and(|view| view.phase.can_stop());
                if ui.add_enabled(can_stop, action_button("Dừng & lưu video", STOP)).clicked() {
                    self.stop();
                }
                if let Some(view) = &self.view
                    && matches!(view.phase, Phase::Recording | Phase::Paused) {
                    let pause_label = if view.phase == Phase::Paused { "Tiếp tục" } else { "Tạm dừng" };
                    if ui.button(pause_label).clicked()
                        && let Some(job) = &self.job {
                        job.toggle_pause();
                    }
                }
                self.show_status(ui, show_details);
            });
        } else {
            ui.horizontal(|ui| {
                if self.view.is_some() || self.has_feedback() {
                    self.show_status(ui, show_details);
                } else {
                    ui.label(blocker.unwrap_or("Sẵn sàng ghi hình"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    start = ui.add_enabled(blocker.is_none(), action_button("Bắt đầu quay", PRIMARY)).clicked();
                });
            });
        }
        if busy {
            ui.label(RichText::new("Có thể đổi thiết lập sau khi phiên kết thúc.").color(MUTED));
        } else if (self.view.is_some() || self.has_feedback()) && let Some(reason) = blocker {
            ui.label(RichText::new(reason).color(MUTED));
        }
        start
    }

    fn show_status(&mut self, ui: &mut Ui, show_details: &mut bool) {
            ui.separator();
            if let Some(view) = &self.view {
                let status = match &view.phase {
                    Phase::Preparing => "Đang chuẩn bị…",
                    Phase::Recording => "Đang quay",
                    Phase::WaitingForPicture => "Đang chờ khung hình mới…",
                    Phase::Paused => "Đã tạm dừng",
                    Phase::Finishing => "Đang hoàn tất MP4…",
                    Phase::Saved(_) => "Đã lưu MP4",
                    Phase::Cancelled => "Đã dừng trước khi có đoạn ghi",
                    Phase::Failed(_) => "Ghi hoặc xuất video thất bại",
                };
                ui.colored_label(if view.phase.busy() { STOP } else { PRIMARY }, "●");
                ui.label(RichText::new(status).strong().color(INK));
                if let Some(warning) = view.warnings.first() {
                    ui.colored_label(egui::Color32::from_rgb(151, 67, 28),
                        format!("⚠ {warning}"));
                } else if let Some(audio) = view.audio.iter().flatten()
                    .find(|status| status.contains("Mất nguồn") || status.contains("Nối lại")) {
                    ui.colored_label(STOP, format!("⚠ {audio}"));
                } else if view.dropped_frames != 0 {
                    ui.colored_label(STOP,
                        format!("⚠ Máy đang quá tải · {} khung đã bỏ", view.dropped_frames));
                }
                if view.elapsed_frames != 0 {
                    let seconds = view.elapsed_frames / u64::from(view.fps.max(1));
                    ui.label(RichText::new(format!("{:02}:{:02}:{:02}",
                        seconds / 3600, seconds / 60 % 60, seconds % 60))
                        .monospace().size(20.0).strong().color(INK));
                }
            } else {
                ui.label(RichText::new("Sẵn sàng ghi hình").strong().color(INK));
            }
            if self.has_feedback() {
                let label = if self.error.is_some()
                    || self.view.as_ref().is_some_and(|view| matches!(view.phase, Phase::Failed(_)))
                {
                    "Xem lỗi"
                } else if self.view.as_ref().is_some_and(|view| !view.warnings.is_empty()) {
                    "Xem cảnh báo"
                } else {
                    "Chi tiết"
                };
                *show_details = ui.button(label).clicked();
            }
    }

    fn has_feedback(&self) -> bool {
        self.error.is_some() || self.view.as_ref().is_some_and(|view| {
            !view.warnings.is_empty() || view.session.is_some()
                || matches!(view.phase, Phase::Failed(_) | Phase::Saved(_))
                || (view.phase.busy() && view.audio.iter().any(Option::is_some))
        })
    }

    pub(super) fn show_feedback(&mut self, ui: &mut Ui, focus: bool) {
        if self.has_feedback() {
            let response = section(ui, |ui| {
                ui.label(RichText::new("Chi tiết phiên ghi").heading().strong());
                self.feedback(ui);
            });
            if focus {
                response.response.scroll_to_me(Some(egui::Align::TOP));
            }
        }
    }

    fn feedback(&mut self, ui: &mut Ui) {
        if let Some(error) = &self.error {
            ui.label(error);
        }
        if let Some(view) = &self.view {
            if view.phase.busy() {
                for status in view.audio.iter().flatten() {
                    ui.label(status);
                }
            }
            for warning in &view.warnings {
                ui.colored_label(egui::Color32::from_rgb(151, 67, 28), warning);
            }
            match &view.phase {
                Phase::Failed(error) => { ui.label(error); }
                Phase::Saved(path) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(path.display().to_string());
                        if ui.button("Mở video").clicked() {
                            self.error = super::open_path(path).err();
                        }
                    });
                }
                _ => {}
            }
            if let Some(folder) = &view.session && !matches!(view.phase, Phase::Saved(_)) {
                ui.label(RichText::new(format!("Thư mục phiên · {}", folder.display())).color(MUTED));
            }
        }
    }

    fn show_recovery(&mut self, ui: &mut Ui) {
        if let Some(error) = &self.scan_error {
            ui.label(RichText::new(error).color(MUTED));
        }
        if !self.pending.is_empty() {
            ui.separator();
            ui.label(RichText::new("Phiên có thể phục hồi").strong());
            let mut chosen = None;
            for folder in &self.pending {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Phục hồi MP4").clicked() {
                        chosen = Some(folder.clone());
                    }
                    ui.label(folder.file_name().unwrap_or_default().to_string_lossy());
                });
            }
            if let Some(folder) = chosen {
                self.set_job(Job::recover(folder));
                ui.ctx().request_repaint();
            }
        }
    }

    pub(super) fn show_library(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Thư viện video").size(16.0).strong().color(INK));
            ui.label(RichText::new(self.recent.len().to_string()).monospace().color(PRIMARY));
        });
        ui.label(RichText::new("Các video đã lưu gần đây").color(MUTED));
        ui.horizontal(|ui| {
            for (filter, label) in [
                (LibraryFilter::All, "Tất cả"),
                (LibraryFilter::Guide, "Hướng dẫn"),
                (LibraryFilter::Meeting, "Cuộc họp"),
            ] {
                ui.selectable_value(&mut self.filter, filter, label);
            }
        });
        ui.separator();
        if let Some(error) = &self.scan_error {
            ui.colored_label(MUTED, error);
        }
        if let Some(error) = &self.library_error {
            ui.colored_label(STOP, error);
        }
        if !self.recent.iter().any(|video| self.filter.matches(video.purpose.as_deref())) {
            ui.add_space(12.0);
            ui.label(RichText::new("Chưa có video phù hợp. Video cũ chưa có nhãn chỉ hiện ở Tất cả.").color(MUTED));
        }
        let busy = self.busy();
        let mut opened = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut selected_delete = None;
            for video in &self.recent {
                if !self.filter.matches(video.purpose.as_deref()) {
                    continue;
                }
                let path = &video.path;
                super::card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new("VIDEO · MP4").strong().color(PRIMARY));
                    ui.label(RichText::new(path.parent().and_then(Path::file_name)
                        .unwrap_or_default().to_string_lossy()).strong());
                    ui.label(RichText::new(format!("{} MB · {}", video.size / (1024 * 1024), path.file_name()
                        .unwrap_or_default().to_string_lossy())).small().color(MUTED));
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Xem lại").clicked() {
                            opened = Some(path.clone());
                        }
                        if ui.button("Mở thư mục").clicked() {
                            opened = path.parent().map(Path::to_path_buf);
                        }
                        if ui.add_enabled(!busy, egui::Button::new("Xóa")).clicked() {
                            selected_delete = Some(path.clone());
                        }
                    });
                });
                ui.add_space(7.0);
            }
            if selected_delete.is_some() {
                self.confirm_delete = selected_delete;
            }
        });
        if let Some(path) = opened {
            self.library_error = super::open_path(&path).err();
        }
        ui.separator();
        ui.label(RichText::new("Đổi thư mục lưu trong Tùy chỉnh.").small().color(MUTED));
    }
}

fn delete_video(path: &Path, recent: &[RecentVideo]) -> Result<(), String> {
    if !recent.iter().any(|video| video.path == path) {
        return Err("Video không còn trong thư viện; hãy làm mới danh sách.".into());
    }
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Không đọc được video: {error}"))?;
    if !metadata.file_type().is_file() {
        return Err("Chỉ cho phép xóa file MP4 thường, không xóa thư mục hoặc liên kết.".into());
    }
    std::fs::remove_file(path).map_err(|error| format!("Không xóa được {}: {error}", path.display()))
}

fn recent_videos(parent: &Path) -> std::io::Result<Vec<RecentVideo>> {
    let mut videos = Vec::new();
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("quay-") || !entry.file_type()?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(entry.path())? {
            let file = file?;
            let name = file.file_name();
            let name = name.to_string_lossy();
            if (name == "joined.mp4" || name.starts_with("recovered-") && name.ends_with(".mp4"))
                && file.file_type()?.is_file() {
                let purpose = std::fs::read_to_string(entry.path().join("purpose.txt")).ok()
                    .filter(|value| value == "guide" || value == "meeting");
                let size = file.metadata()?.len();
                videos.push(RecentVideo { path: file.path(), purpose, size });
            }
        }
    }
    videos.sort_by_key(|video| std::cmp::Reverse(video.path.metadata().and_then(|m| m.modified()).ok()));
    videos.truncate(20);
    Ok(videos)
}

#[cfg(test)]
mod library_tests {
    use super::{LibraryFilter, RecentVideo, delete_video};

    #[test]
    fn unlabelled_old_videos_are_only_in_all() {
        assert!(LibraryFilter::All.matches(None));
        assert!(!LibraryFilter::Guide.matches(None));
        assert!(!LibraryFilter::Meeting.matches(None));
        assert!(LibraryFilter::Guide.matches(Some("guide")));
        assert!(!LibraryFilter::Meeting.matches(Some("guide")));
    }

    #[test]
    fn delete_only_selected_video_and_reject_other_paths() {
        let folder = std::env::temp_dir().join(format!(
            "studio-library-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir(&folder).unwrap();
        let selected = folder.join("joined.mp4");
        let other = folder.join("keep.mp4");
        std::fs::write(&selected, b"test video").unwrap();
        std::fs::write(&other, b"keep").unwrap();
        let recent = vec![RecentVideo { path: selected.clone(), purpose: None, size: 10 }];
        assert!(delete_video(&other, &recent).is_err());
        assert!(other.is_file());
        delete_video(&selected, &recent).unwrap();
        assert!(!selected.exists());
        assert!(other.is_file());
        std::fs::remove_file(other).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
