use std::path::{Path, PathBuf};
use std::os::windows::fs::MetadataExt;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::thread;

use eframe::egui::{self, Context, RichText, Ui};

use super::{INK, MUTED, PRIMARY, RECORD, action_button, section};
use super::video_files::{self, CopyTarget};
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

#[derive(Debug)]
struct RecentVideo {
    path: PathBuf,
    purpose: Option<String>,
    size: u64,
    modified: u64,
    session_output: bool,
}

const STOP: egui::Color32 = RECORD;
const PAGE_SIZE: usize = 20;

struct FolderScan<T> {
    queued: Option<PathBuf>,
    running: Option<Receiver<Result<T, String>>>,
    result: Option<Result<T, String>>,
}

impl<T: Send + 'static> FolderScan<T> {
    fn new() -> Self {
        Self { queued: None, running: None, result: None }
    }

    fn queue(&mut self, folder: Option<PathBuf>) {
        self.queued = folder;
        self.result = None;
        if self.queued.is_none() {
            self.running = None;
        }
    }

    fn loading(&self) -> bool {
        self.queued.is_some() || self.running.is_some()
    }

    fn update(&mut self, read: fn(&Path) -> std::io::Result<T>) {
        if let Some(scan) = &self.running {
            let result = match scan.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err("Không nhận được kết quả tìm kiếm.".into()),
                Err(TryRecvError::Empty) => return,
            };
            self.running = None;
            if self.queued.is_none() {
                self.result = Some(result);
            }
        }
        if let Some(folder) = self.queued.take() {
            let (send, receive) = sync_channel(1);
            match thread::Builder::new().name("folder-discovery".into()).spawn(move || {
                let result = read(&folder).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        format!("Không tìm thấy thư mục {}.", folder.display())
                    } else {
                        format!("Không đọc được thư mục {}. {error}", folder.display())
                    }
                });
                let _ = send.send(result);
            }) {
                Ok(_) => self.running = Some(receive),
                Err(error) => self.result = Some(Err(format!("Không bắt đầu được tìm kiếm. {error}"))),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum VideoAction {
    Play,
    Reveal,
    Copy,
}

type CopyResult = Result<Option<PathBuf>, String>;

pub(super) struct Recording {
    folder: String,
    job: Option<Job>,
    view: Option<View>,
    error: Option<String>,
    recovery: FolderScan<Vec<PathBuf>>,
    library: FolderScan<Vec<RecentVideo>>,
    library_folder: Option<PathBuf>,
    filter: LibraryFilter,
    visible: usize,
    reset_scroll: bool,
    library_error: Option<String>,
    saved: Option<PathBuf>,
    action_feedback: Option<(PathBuf, Result<String, String>)>,
    copy: Option<Receiver<CopyResult>>,
    copy_feedback: Option<Result<String, String>>,
    confirm_copy: Option<(PathBuf, CopyTarget)>,
    confirm_delete: Option<PathBuf>,
    confirm_close: bool,
    close_after: bool,
}

impl Recording {
    pub(super) fn new() -> Self {
        let mut recording = Self {
            folder: recording::preferred_folder().to_string_lossy().into_owned(),
            job: None, view: None, error: None, recovery: FolderScan::new(),
            library: FolderScan::new(), library_folder: None, filter: LibraryFilter::All,
            visible: PAGE_SIZE, reset_scroll: false, library_error: None, saved: None, action_feedback: None,
            copy: None, copy_feedback: None, confirm_copy: None, confirm_delete: None,
            confirm_close: false, close_after: false,
        };
        recording.queue_scan();
        recording
    }

    pub(super) fn busy(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.phase.busy())
    }

    pub(super) fn refreshing(&self) -> bool {
        self.recovery.loading() || self.library.loading() || self.copy.is_some()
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
                let view = job.view();
                self.remember_saved(&view.phase);
                if !view.phase.busy() {
                    self.queue_scan();
                }
                self.view = Some(view);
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
            if was_busy {
                self.remember_saved(&view.phase);
            }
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
        self.recovery.update(storage::pending_sessions);
        self.library.update(recent_videos);
        self.update_copy(ctx);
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
                        self.library_error = delete_video(&path, self.videos()).err();
                        if self.library_error.is_none() && self.saved.as_ref() == Some(&path) {
                            self.saved = None;
                        }
                        self.refresh_library();
                    }
                });
            });
        }
        let closing = ctx.input(|input| input.viewport().close_requested());
        if closing && self.copy.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if closing && self.busy() {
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
        self.recovery.queue(self.path().ok());
        self.refresh_library();
    }

    fn remember_saved(&mut self, phase: &Phase) {
        if let Phase::Saved(path) = phase {
            self.saved = Some(path.clone());
        }
    }

    fn library_path(&self) -> Option<PathBuf> {
        self.library_folder.clone().or_else(|| self.path().ok())
    }

    fn refresh_library(&mut self) {
        self.library.queue(self.library_path());
    }

    fn videos(&self) -> &[RecentVideo] {
        match &self.library.result {
            Some(Ok(videos)) => videos,
            _ => &[],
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
            self.recovery.queue(None);
            if self.library_folder.is_none() {
                self.reset_page();
                self.library.queue(None);
                self.library_error = None;
                self.confirm_delete = None;
            }
        }
        let scan = ui.add_enabled(!busy, egui::Button::new("Tìm phiên dang dở"));
        if response.lost_focus() || scan.clicked() {
            self.recovery.queue(self.path().ok());
            if self.library_folder.is_none() {
                self.refresh_library();
            }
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
            ui.horizontal_wrapped(|ui| {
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
                    Phase::Finishing => "Đang hoàn tất video…",
                    Phase::Saved(_) => "Sẵn sàng ghi hình",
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
                || matches!(view.phase, Phase::Failed(_))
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
            if let Phase::Failed(error) = &view.phase {
                ui.label(error);
            }
            if let Some(folder) = &view.session && !matches!(view.phase, Phase::Saved(_)) {
                ui.label(RichText::new(format!("Thư mục phiên · {}", folder.display())).color(MUTED));
            }
        }
    }

    fn show_recovery(&mut self, ui: &mut Ui) {
        if self.recovery.loading() {
            ui.label(RichText::new("Đang tìm phiên dang dở…").color(MUTED));
        }
        if let Some(Err(error)) = &self.recovery.result {
            ui.colored_label(STOP, error);
        }
        if let Some(Ok(pending)) = &self.recovery.result && !pending.is_empty() {
            ui.separator();
            ui.label(RichText::new("Phiên có thể phục hồi").strong());
            let mut chosen = None;
            for folder in pending {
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

    fn video_buttons(ui: &mut Ui, can_copy: bool) -> Option<VideoAction> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Xem video").clicked() {
                action = Some(VideoAction::Play);
            }
            if ui.button("Mở vị trí video").clicked() {
                action = Some(VideoAction::Reveal);
            }
            if ui.add_enabled(can_copy, egui::Button::new("Lưu bản sao…")).clicked() {
                action = Some(VideoAction::Copy);
            }
        });
        action
    }

    fn run_action(&mut self, action: VideoAction, path: PathBuf) {
        self.action_feedback = None;
        let result = match action {
            VideoAction::Play => video_files::play(&path).map(|()| None),
            VideoAction::Reveal => video_files::reveal(&path),
            VideoAction::Copy => {
                self.copy_feedback = None;
                let target = video_files::metadata(&path).and_then(|_| video_files::choose_copy_path(&path))
                    .and_then(|target| CopyTarget::from_selection(&path, target));
                match target {
                    Ok(Some(target)) if target.needs_confirmation() => self.confirm_copy = Some((path, target)),
                    Ok(Some(target)) => self.start_copy(path, target, false),
                    Ok(None) => self.copy_feedback = Some(Ok("Đã hủy lưu bản sao.".into())),
                    Err(error) => self.copy_feedback = Some(Err(error)),
                }
                return;
            }
        };
        match result {
            Ok(None) => {}
            Ok(Some(message)) => self.action_feedback = Some((path, Ok(message))),
            Err(error) => self.action_feedback = Some((path, Err(error))),
        }
    }

    fn start_copy(&mut self, source: PathBuf, target: CopyTarget, confirmed: bool) {
        let (send, receive) = sync_channel(1);
        match thread::Builder::new().name("copy-video".into()).spawn(move || {
            let _ = send.send(video_files::save_copy(&source, target, confirmed));
        }) {
            Ok(_) => self.copy = Some(receive),
            Err(error) => self.copy_feedback = Some(Err(format!("Không bắt đầu được lưu bản sao. {error}"))),
        }
    }

    fn update_copy(&mut self, ctx: &Context) {
        if let Some(receiver) = &self.copy {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err("Lưu bản sao bị gián đoạn.".into())),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.copy = None;
                self.copy_feedback = Some(match result {
                    Ok(Some(path)) => {
                        self.refresh_library();
                        Ok(format!("Đã lưu bản sao tại {}", path.display()))
                    }
                    Ok(None) => Ok("Đã hủy lưu bản sao.".into()),
                    Err(error) => Err(error),
                });
            }
        }
        if let Some((_, target)) = &self.confirm_copy {
            let mut confirmed = false;
            let modal = egui::Modal::new(egui::Id::new("replace-video-copy")).show(ctx, |ui| {
                ui.heading("Thay thế tệp đã có?");
                ui.label(target.path.display().to_string());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Hủy").clicked() {
                        ui.close();
                    }
                    confirmed = ui.button("Thay thế tệp").clicked();
                });
            });
            if confirmed && let Some((source, target)) = self.confirm_copy.take() {
                self.start_copy(source, target, true);
            } else if modal.should_close() {
                self.confirm_copy = None;
                self.copy_feedback = Some(Ok("Đã hủy lưu bản sao.".into()));
            }
        }
    }

    fn show_action_feedback(&self, ui: &mut Ui, path: &Path) {
        if let Some((source, result)) = &self.action_feedback && source == path {
            show_result(ui, result);
        }
    }

    pub(super) fn show_saved(&mut self, ui: &mut Ui) {
        if let Some(path) = self.saved.clone() {
            ui.separator();
            let action = section(ui, |ui| {
                ui.label(RichText::new(if self.busy() { "Đã lưu video trước đó" } else { "Đã lưu video" })
                    .size(18.0).strong().color(PRIMARY));
                ui.label(RichText::new(path.file_name().unwrap_or_default().to_string_lossy()).strong());
                let location = path.parent().unwrap_or(&path);
                ui.label(RichText::new(location.display().to_string()).small().color(MUTED));
                let action = Self::video_buttons(ui, self.copy.is_none());
                self.show_action_feedback(ui, &path);
                action
            }).inner;
            if let Some(action) = action {
                self.run_action(action, path);
            }
        }
        if self.copy.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label("Đang lưu bản sao…");
            });
        } else if let Some(result) = &self.copy_feedback {
            show_result(ui, result);
        }
    }

    fn reset_page(&mut self) {
        self.visible = PAGE_SIZE;
        self.reset_scroll = true;
    }

    pub(super) fn show_library(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Thư viện video").size(16.0).strong().color(INK));
        ui.horizontal_wrapped(|ui| {
            if ui.button("Làm mới").clicked() {
                self.library_error = None;
                self.refresh_library();
            }
            if ui.button("Chọn thư mục video…").clicked() {
                self.library_error = None;
                match video_files::choose_folder(&self.library_path().unwrap_or_default()) {
                    Ok(Some(folder)) => {
                        self.library_folder = Some(folder);
                        self.confirm_delete = None;
                        self.reset_page();
                        self.refresh_library();
                    }
                    Ok(None) => {}
                    Err(error) => self.library_error = Some(error),
                }
            }
        });
        if let Some(path) = self.library_path() {
            ui.label(RichText::new(path.display().to_string()).small().color(MUTED));
        }
        let previous_filter = self.filter;
        ui.horizontal_wrapped(|ui| {
            for (filter, label) in [
                (LibraryFilter::All, "Tất cả"),
                (LibraryFilter::Guide, "Hướng dẫn"),
                (LibraryFilter::Meeting, "Cuộc họp"),
            ] {
                ui.selectable_value(&mut self.filter, filter, label);
            }
        });
        if previous_filter != self.filter {
            self.reset_page();
        }
        ui.separator();
        if let Some(error) = &self.library_error {
            ui.colored_label(STOP, error);
        }
        if self.library.loading() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label("Đang tìm video…");
            });
            return;
        }
        if let Some(Err(error)) = &self.library.result {
            ui.colored_label(STOP, error);
            return;
        }
        if self.library_path().is_none() {
            ui.label("Chọn thư mục để tìm video.");
            return;
        }
        let reset_scroll = self.reset_scroll;
        let (page, total) = library_page(self.videos(), self.filter, self.visible);
        if total == 0 {
            let message = if self.videos().is_empty() {
                "Chưa tìm thấy video MP4 trong thư mục này."
            } else {
                "Chưa có video phù hợp. Video chưa có nhãn hiện ở mục Tất cả."
            };
            ui.label(RichText::new(message).color(MUTED));
            return;
        }
        ui.label(RichText::new(format!("Hiển thị {} / {total} video", page.len())).small().color(MUTED));
        let busy = self.busy();
        let mut chosen_action = None;
        let mut selected_delete = None;
        let mut load_more = false;
        let mut scroll = egui::ScrollArea::vertical();
        if reset_scroll {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show(ui, |ui| {
            for video in page {
                let path = &video.path;
                super::card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new(path.file_name().unwrap_or_default().to_string_lossy()).strong())
                        .on_hover_text(path.display().to_string());
                    if let Some(parent) = path.parent().and_then(Path::file_name).filter(|_| video.session_output) {
                        ui.label(RichText::new(parent.to_string_lossy()).small().color(MUTED));
                    }
                    ui.label(RichText::new(format!("{} · {}",
                        video_files::local_date(video.modified).unwrap_or_else(|| "Chưa rõ ngày".into()),
                        readable_size(video.size))).small().color(MUTED));
                    ui.separator();
                    if let Some(action) = Self::video_buttons(ui, self.copy.is_none()) {
                        chosen_action = Some((action, path.clone()));
                    }
                    if video.session_output && ui.add_enabled(!busy, egui::Button::new("Xóa")).clicked() {
                        selected_delete = Some(path.clone());
                    }
                    self.show_action_feedback(ui, path);
                });
                ui.add_space(7.0);
            }
            if self.visible < total {
                load_more = ui.button("Tải thêm video").clicked();
            }
        });
        self.reset_scroll = false;
        if load_more {
            self.visible += PAGE_SIZE;
        }
        if let Some(path) = selected_delete {
            self.confirm_delete = Some(path);
        }
        if let Some((action, path)) = chosen_action {
            self.run_action(action, path);
        }
    }
}

fn show_result(ui: &mut Ui, result: &Result<String, String>) {
    match result {
        Ok(message) => { ui.colored_label(MUTED, message); }
        Err(error) => { ui.colored_label(STOP, error); }
    }
}

fn library_page(videos: &[RecentVideo], filter: LibraryFilter, limit: usize) -> (Vec<&RecentVideo>, usize) {
    let mut page = Vec::new();
    let mut total = 0;
    for video in videos.iter().filter(|video| filter.matches(video.purpose.as_deref())) {
        if total < limit {
            page.push(video);
        }
        total += 1;
    }
    (page, total)
}

fn readable_size(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    match bytes {
        GIB.. => format!("{:.1} GB", bytes as f64 / GIB as f64),
        MIB.. => format!("{:.1} MB", bytes as f64 / MIB as f64),
        1024.. => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{bytes} byte"),
    }
}

fn delete_video(path: &Path, recent: &[RecentVideo]) -> Result<(), String> {
    if !recent.iter().any(|video| video.session_output && video.path == path) {
        return Err("Video không còn trong thư viện; hãy làm mới danh sách.".into());
    }
    video_files::metadata(path)?;
    std::fs::remove_file(path).map_err(|error| format!("Không xóa được {}: {error}", path.display()))
}

fn recent_videos(parent: &Path) -> std::io::Result<Vec<RecentVideo>> {
    let mut videos = Vec::new();
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        let path = entry.path();
        if video_files::is_mp4(&path)
            && storage::segment_name(&entry.file_name().to_string_lossy().to_ascii_lowercase()).is_none() {
            add_video(&mut videos, path, None, false);
        } else if entry.file_name().to_string_lossy().starts_with("quay-")
            && entry.metadata().is_ok_and(|metadata| metadata.is_dir() && metadata.file_attributes() & 0x400 == 0)
            && let Ok(files) = std::fs::read_dir(&path) {
            let purpose = std::fs::read_to_string(path.join("purpose.txt")).ok()
                .filter(|value| value == "guide" || value == "meeting");
            for file in files {
                let Ok(file) = file else { continue };
                let name = file.file_name();
                let name = name.to_string_lossy();
                if name == "joined.mp4" || name.starts_with("recovered-") && name.ends_with(".mp4") {
                    add_video(&mut videos, file.path(), purpose.clone(), true);
                }
            }
        }
    }
    videos.sort_unstable_by(|left, right| right.modified.cmp(&left.modified).then_with(|| left.path.cmp(&right.path)));
    Ok(videos)
}

fn add_video(videos: &mut Vec<RecentVideo>, path: PathBuf, purpose: Option<String>, session_output: bool) {
    if let Ok(metadata) = video_files::metadata(&path) {
        videos.push(RecentVideo {
            path, purpose, size: metadata.len(), modified: metadata.last_write_time(), session_output,
        });
    }
}

#[cfg(test)]
mod library_tests {
    use super::{FolderScan, LibraryFilter, PAGE_SIZE, RecentVideo, delete_video, library_page, recent_videos};

    #[test]
    fn discovers_all_exports_and_direct_mp4_without_session_segments() {
        let root = std::env::temp_dir().join(format!("studio-discovery-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let session = root.join("quay-example");
        std::fs::create_dir(&session).unwrap();
        for index in 1..=22 {
            std::fs::write(session.join(format!("recovered-{index:03}.mp4")), b"fixture").unwrap();
        }
        std::fs::write(session.join("segment-00000000000000000001.mp4"), b"fixture").unwrap();
        let exported = root.join("Video cũ.MP4");
        std::fs::write(&exported, b"fixture").unwrap();
        let videos = recent_videos(&root).unwrap();
        let counts = (videos.len(), videos.iter().any(|video| video.path == exported));
        let session_count = recent_videos(&session).unwrap().len();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(counts, (23, true));
        assert_eq!(session_count, 22);
    }

    #[test]
    fn unlabelled_old_videos_are_only_in_all() {
        assert!(LibraryFilter::All.matches(None));
        assert!(!LibraryFilter::Guide.matches(None));
        assert!(!LibraryFilter::Meeting.matches(None));
        assert!(LibraryFilter::Guide.matches(Some("guide")));
        assert!(!LibraryFilter::Meeting.matches(Some("guide")));
    }

    #[test]
    fn pagination_counts_filtered_videos_before_limiting_results() {
        let videos: Vec<_> = (0..45).map(|index| RecentVideo {
            path: format!("{index}.mp4").into(), purpose: (index >= 22).then(|| "guide".into()),
            size: 1, modified: 0, session_output: false,
        }).collect();
        let (first, total) = library_page(&videos, LibraryFilter::Guide, PAGE_SIZE);
        assert_eq!(total, 23);
        assert_eq!(first.len(), 20);
        assert_eq!(first[0].path, std::path::Path::new("22.mp4"));
        assert_eq!(library_page(&videos, LibraryFilter::Guide, PAGE_SIZE * 2).0.len(), 23);
        assert_eq!(library_page(&videos, LibraryFilter::Meeting, PAGE_SIZE).1, 0);
    }

    #[test]
    fn a_queued_scan_discards_an_old_result_and_missing_folders_report_errors() {
        let root = std::env::temp_dir().join(format!("studio-missing-library-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let missing = root.join("missing");
        let mut scan = FolderScan::new();
        let (old, receive) = std::sync::mpsc::sync_channel(1);
        scan.running = Some(receive);
        scan.queue(Some(missing));
        old.send(Ok(Vec::new())).unwrap();
        scan.update(recent_videos);
        assert!(scan.result.is_none());
        let result = scan.running.take().unwrap().recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        assert!(result.unwrap_err().contains("Không tìm thấy thư mục"));
        std::fs::remove_dir(root).unwrap();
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
        let recent = vec![RecentVideo {
            path: selected.clone(), purpose: None, size: 10, modified: 0, session_output: true,
        }];
        assert!(delete_video(&other, &recent).is_err());
        assert!(other.is_file());
        delete_video(&selected, &recent).unwrap();
        assert!(!selected.exists());
        assert!(other.is_file());
        std::fs::remove_file(other).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
