use std::ffi::c_void;
use std::path::Path;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, Context, Frame, Key, Layout, Modifiers, PointerButton, Rect, RichText,
    ViewportId,
    Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, pos2, vec2,
};

use crate::capture::{self, Selection, Snapshot, Source, Target};
use crate::effects::{Annotation, Tool};
use crate::media_foundation::webcam::Webcam;
use crate::region::{Region, fit_preview, normalized_point};

mod audio;
mod recording;
mod screenshot;
use audio::AudioControls;
use recording::Recording;

const BACKGROUND: Color32 = Color32::from_rgb(239, 246, 255);
const INK: Color32 = Color32::from_rgb(23, 50, 77);
const MUTED: Color32 = Color32::from_rgb(72, 96, 119);
const BORDER: Color32 = Color32::from_rgb(192, 214, 237);
const ACCENT: Color32 = Color32::from_rgb(148, 193, 250);
const PRIMARY: Color32 = Color32::from_rgb(29, 78, 216);
const DARK: Color32 = Color32::from_rgb(255, 255, 255);
const STAGE: Color32 = Color32::from_rgb(26, 46, 69);
const RECORD: Color32 = Color32::from_rgb(165, 45, 60);
const SURFACE: Color32 = Color32::from_rgb(255, 255, 255);
// Từ LOGO.png: cắt theo bbox kênh alpha, resize Lanczos, lưu RGBA 8 bit không premultiply.
const LOGO_SIZE: [usize; 2] = [112, 111];
const LOGO: &[u8; LOGO_SIZE[0] * LOGO_SIZE[1] * 4] = include_bytes!("ui/logo.rgba");
const LIST_INTERVAL: Duration = Duration::from_secs(1);
const FRAME_INTERVAL: Duration = Duration::from_millis(150);
const FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const RECORDING_OVERLAY_TITLE: &str = "Phong quay - Thanh dieu khien ghi";
const WDA_EXCLUDEFROMCAPTURE: u32 = 0x11;

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(window: *mut c_void, verb: *const u16, file: *const u16, args: *const u16,
        directory: *const u16, show: i32) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(callback: unsafe extern "system" fn(*mut c_void, isize) -> i32, data: isize) -> i32;
    fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
    fn GetWindowTextW(window: *mut c_void, text: *mut u16, max_len: i32) -> i32;
    fn SetWindowDisplayAffinity(window: *mut c_void, affinity: u32) -> i32;
    fn GetWindowDisplayAffinity(window: *mut c_void, affinity: *mut u32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLastError() -> u32;
}

fn exclude_recording_overlay() -> Result<Option<()>, String> {
    struct Match {
        found: bool,
        error: Option<String>,
    }
    unsafe extern "system" fn visit(window: *mut c_void, data: isize) -> i32 {
        let matched = unsafe { &mut *(data as *mut Match) };
        let mut pid = 0;
        if unsafe { GetWindowThreadProcessId(window, &mut pid) } == 0
            || pid != std::process::id()
        {
            return 1;
        }
        let mut title = [0_u16; 256];
        let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
        if length <= 0 || String::from_utf16_lossy(&title[..length as usize]) != RECORDING_OVERLAY_TITLE {
            return 1;
        }
        matched.found = true;
        if unsafe { SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) } == 0 {
            matched.error = Some(format!(
                "Windows không thể ẩn thanh điều khiển khỏi hình ghi (mã {}).",
                unsafe { GetLastError() },
            ));
            return 0;
        }
        let mut affinity = 0;
        if unsafe { GetWindowDisplayAffinity(window, &mut affinity) } == 0
            || affinity != WDA_EXCLUDEFROMCAPTURE
        {
            matched.error = Some("Windows không xác nhận được chế độ loại trừ thanh khỏi hình ghi.".into());
            return 0;
        }
        0
    }

    let mut matched = Match { found: false, error: None };
    unsafe { EnumWindows(visit, &mut matched as *mut _ as isize) };
    if let Some(error) = matched.error {
        Err(error)
    } else if matched.found {
        Ok(Some(()))
    } else {
        Ok(None)
    }
}

fn open_path(path: &Path) -> Result<(), String> {
    let path = path.to_string_lossy();
    let shell_path = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
    };
    let file: Vec<_> = shell_path.encode_utf16().chain([0]).collect();
    let status = unsafe { ShellExecuteW(std::ptr::null_mut(), null(), file.as_ptr(), null(), null(), 1) };
    if status <= 32 {
        return Err(format!("Windows không mở được đường dẫn (mã {status})"));
    }
    Ok(())
}

pub fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1480.0, 920.0])
            .with_min_inner_size([760.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Phòng quay · V3",
        options,
        Box::new(|cc| {
            configure(&cc.egui_ctx);
            let logo = cc.egui_ctx.load_texture(
                "Logo Phòng quay",
                egui::ColorImage::from_rgba_unmultiplied(LOGO_SIZE, LOGO),
                TextureOptions::LINEAR,
            );
            Ok(Box::new(Studio::new(logo)))
        }),
    )
}

fn configure(ctx: &Context) {
    ctx.set_theme(egui::Theme::Light);
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = BACKGROUND;
    visuals.widgets.noninteractive.fg_stroke.color = INK;
    visuals.widgets.inactive.fg_stroke.color = INK;
    visuals.widgets.inactive.bg_fill = DARK;
    visuals.widgets.inactive.weak_bg_fill = DARK;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(224, 238, 255);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(224, 238, 255);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.fg_stroke.color = INK;
    visuals.widgets.active.weak_bg_fill = ACCENT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, ACCENT);
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0_f32, INK);
    visuals.window_corner_radius = 14.into();
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        use egui::{FontId, TextStyle};
        style.text_styles.extend([
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(15.0)),
            (TextStyle::Heading, FontId::proportional(22.0)),
            (TextStyle::Monospace, FontId::monospace(14.0)),
        ]);
        style.spacing.item_spacing = vec2(10.0, 10.0);
        style.spacing.button_padding = vec2(13.0, 10.0);
        style.spacing.interact_size.y = 40.0;
        style.spacing.icon_width = 18.0;
    });
    if let Some(font) = std::env::var_os("WINDIR").and_then(|windows| {
        std::fs::read(std::path::PathBuf::from(windows).join("Fonts").join("segoeui.ttf")).ok()
    }) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("Segoe UI".into(), egui::FontData::from_owned(font).into());
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "Segoe UI".into());
        ctx.set_fonts(fonts);
    }
}

fn card() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(14)
        .inner_margin(16)
}

fn section<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        content(ui)
    })
}

fn step_title(ui: &mut Ui, number: u8, title: &str) {
    ui.horizontal(|ui| {
        Frame::new().fill(Color32::from_rgb(228, 240, 255)).corner_radius(7)
            .inner_margin(egui::Margin::symmetric(9, 5)).show(ui, |ui| {
                ui.label(RichText::new(format!("{number:02}")).monospace().strong().color(PRIMARY));
            });
        ui.label(RichText::new(title).size(17.0).strong().color(INK));
    });
    ui.add_space(8.0);
}

fn source_card(ui: &mut Ui, scope: Scope, title: &str, description: &str, selected: bool) -> bool {
    let width = ui.available_width();
    let response = ui.add_sized([width, 148.0], egui::Button::new(title)
        .fill(SURFACE).stroke(Stroke::new(if selected { 2.0_f32 } else { 1.0 }, if selected { PRIMARY } else { BORDER })));
    let bounds = response.rect.shrink(2.0);
    let painter = ui.painter_at(bounds);
    painter.rect_filled(bounds, 5, SURFACE);
    let art = Rect::from_min_max(bounds.min + vec2(10.0, 10.0), pos2(bounds.right()-10.0, bounds.top()+73.0));
    painter.rect_filled(art, 6, BACKGROUND);
    let icon = Rect::from_center_size(art.center(), vec2(56.0, 34.0));
    let stroke = Stroke::new(2.0_f32, PRIMARY);
    painter.rect_stroke(icon, 3, stroke, StrokeKind::Inside);
    match scope {
        Scope::Screen => {
            let base = icon.center_bottom() + vec2(0.0, 6.0);
            painter.line_segment([icon.center_bottom(), base], stroke);
            painter.line_segment([base - vec2(12.0, 0.0), base + vec2(12.0, 0.0)], stroke);
        }
        Scope::Window => {
            let front = icon.translate(vec2(8.0, 6.0));
            painter.rect_filled(front, 3, SURFACE);
            painter.rect_stroke(front, 3, stroke, StrokeKind::Inside);
            painter.hline(front.x_range(), front.top()+8.0, stroke);
        }
        Scope::Region => {
            let region = icon.shrink(7.0);
            painter.rect_filled(region, 1, ACCENT);
            for corner in [region.left_top(), region.right_bottom()] {
                painter.circle_filled(corner, 3.0, PRIMARY);
            }
        }
    }
    let origin = pos2(art.left(), art.bottom()+7.0);
    painter.text(origin, egui::Align2::LEFT_TOP, title, egui::FontId::proportional(18.0), INK);
    let copy = painter.layout(description.to_owned(), egui::FontId::proportional(14.0), MUTED, art.width());
    painter.galley(origin+vec2(0.0, 26.0), copy, MUTED);
    if response.has_focus() || response.hovered() {
        painter.rect_stroke(bounds, 5, stroke, StrokeKind::Inside);
    }
    response.clicked()
}

fn action_button(label: &str, fill: Color32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(Color32::WHITE).strong())
        .fill(fill)
        .corner_radius(9)
        .min_size(vec2(140.0, 44.0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Meeting,
    Tutorial,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Screen,
    Window,
    Region,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Screen => "Toàn màn hình",
            Self::Window => "Một cửa sổ",
            Self::Region => "Vùng kéo chọn",
        }
    }
}

struct PreviewWorker {
    requests: SyncSender<Target>,
    snapshots: Receiver<Result<Option<Snapshot>, String>>,
    pending: Option<(u64, Instant)>,
}

impl PreviewWorker {
    fn new() -> Result<Self, String> {
        let (requests, jobs) = sync_channel(1);
        let (results, snapshots) = sync_channel(1);
        thread::Builder::new()
            .name("gdi-preview".into())
            .spawn(move || {
                while let Ok(target) = jobs.recv() {
                    if results.send(capture::snapshot(target)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Không mở được luồng xem trước GDI ({error})."))?;
        Ok(Self { requests, snapshots, pending: None })
    }
}

struct Preview {
    texture: TextureHandle,
    size: [u32; 2],
}

struct Studio {
    logo: TextureHandle,
    purpose: Purpose,
    scope: Scope,
    monitors: Result<Vec<Source>, String>,
    windows: Result<Vec<Source>, String>,
    selected: Option<Target>,
    catalog_at: Instant,
    frame_at: Instant,
    generation: u64,
    worker: Result<PreviewWorker, String>,
    updating: bool,
    status: String,
    preview: Option<Preview>,
    drag_start: Option<[f64; 2]>,
    region: Option<Region>,
    region_source_size: Option<[u32; 2]>,
    audio: AudioControls,
    recording: Recording,
    library_open: bool,
    choosing_source: bool,
    advanced_open: bool,
    screenshot: Option<Receiver<Result<std::path::PathBuf, String>>>,
    screenshot_status: Option<String>,
    zoom_cursor: bool,
    zoom_key: i32,
    show_cursor: bool,
    highlight_clicks: bool,
    click_sound: bool,
    click_volume: f32,
    countdown: Option<Instant>,
    overlay_wait_deadline: Option<Instant>,
    overlay_active: bool,
    overlay_exclusion: Option<Result<(), String>>,
    annotations: Arc<Mutex<Vec<Annotation>>>,
    active_annotation: Option<Annotation>,
    annotation_tool: Tool,
    annotation_text: String,
    webcam: Option<Webcam>,
    camera_shape: crate::effects::CameraShape,
    camera_corner: crate::effects::CameraCorner,
    webcam_error: Option<String>,
    settings_open: bool,
    fps: u32,
}

impl Studio {
    fn new(logo: TextureHandle) -> Self {
        let now = Instant::now();
        Self {
            logo,
            purpose: Purpose::Meeting,
            scope: Scope::Screen,
            monitors: Ok(Vec::new()),
            windows: Ok(Vec::new()),
            selected: None,
            catalog_at: now,
            frame_at: now,
            generation: 0,
            worker: PreviewWorker::new(),
            updating: false,
            status: "Chọn nguồn để xem trước.".into(),
            preview: None,
            drag_start: None,
            region: None,
            region_source_size: None,
            audio: AudioControls::new(),
            recording: Recording::new(),
            library_open: false,
            choosing_source: false,
            advanced_open: false,
            screenshot: None,
            screenshot_status: None,
            zoom_cursor: true,
            zoom_key: 'Z' as i32,
            show_cursor: true,
            highlight_clicks: true,
            click_sound: false,
            click_volume: 0.5,
            countdown: None,
            overlay_wait_deadline: None,
            overlay_active: false,
            overlay_exclusion: None,
            annotations: Arc::new(Mutex::new(Vec::new())),
            active_annotation: None,
            annotation_tool: Tool::Cursor,
            annotation_text: String::new(),
            webcam: None,
            camera_shape: crate::effects::CameraShape::default(),
            camera_corner: crate::effects::CameraCorner::default(),
            webcam_error: None,
            settings_open: false,
            fps: 30,
        }
    }

    fn sources(&self) -> &Result<Vec<Source>, String> {
        match self.scope {
            Scope::Window => &self.windows,
            Scope::Screen | Scope::Region => &self.monitors,
        }
    }

    fn selected_available(&self) -> Result<(), String> {
        let sources = self.sources().as_ref().map_err(Clone::clone)?;
        let source = sources.iter().find(|source| Some(source.target) == self.selected)
            .ok_or_else(|| match self.scope {
                Scope::Window => "Cửa sổ đã đóng hoặc bị ẩn. Hãy chọn lại nguồn.".to_owned(),
                _ => "Màn hình không còn kết nối. Hãy chọn lại nguồn.".to_owned(),
            })?;
        if source.minimized {
            return Err("Cửa sổ đã thu nhỏ. Mở lại cửa sổ rồi thử lại.".into());
        }
        Ok(())
    }

    fn clear_frame(&mut self) {
        self.preview = None;
        self.drag_start = None;
        self.region = None;
        self.region_source_size = None;
    }

    fn stop(&mut self, status: impl Into<String>) {
        self.generation += 1;
        self.updating = false;
        self.clear_frame();
        self.status = status.into();
    }

    fn begin(&mut self) {
        self.stop("Đang lấy khung hình từ Windows…");
        if let Err(error) = self.selected_available().and_then(|()| {
            self.worker.as_ref().map(|_| ()).map_err(Clone::clone)
        }) {
            self.status = error;
            return;
        }
        self.updating = true;
        self.frame_at = Instant::now();
    }

    fn refresh_catalog(&mut self) {
        self.monitors = capture::monitors();
        self.windows = capture::windows();
        self.catalog_at = Instant::now() + LIST_INTERVAL;
        if self.selected.is_some() && self.updating
            && let Err(error) = self.selected_available()
        {
            self.stop(error);
        }
    }

    fn update_preview(&mut self, ctx: &Context) {
        let Ok(worker) = &mut self.worker else { return; };
        match worker.snapshots.try_recv() {
            Ok(result) => {
                if let Some((generation, _)) = worker.pending.take()
                    && generation == self.generation && self.updating
                {
                    match result {
                        Ok(Some(frame)) => {
                            if let Err(payload) = catch_unwind(AssertUnwindSafe(||
                                self.show_snapshot(ctx, frame))) {
                                let detail = payload.downcast_ref::<String>()
                                    .map(String::as_str)
                                    .or_else(|| payload.downcast_ref::<&str>().copied())
                                    .unwrap_or("lỗi không xác định");
                                self.stop(format!("Không hiển thị được khung xem trước: {detail}"));
                            }
                        }
                        Ok(None) => {
                            self.clear_frame();
                            self.status = "Kích thước nguồn đang thay đổi…".into();
                        }
                        Err(error) => self.stop(error),
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                let error = "Luồng xem trước GDI đã dừng.";
                self.worker = Err(error.into());
                if self.updating {
                    self.stop(error);
                }
                return;
            }
        }
        if !self.updating {
            return;
        }
        let Ok(worker) = &mut self.worker else { return; };
        if let Some((_, started)) = worker.pending {
            if started.elapsed() >= FRAME_TIMEOUT {
                self.stop("Windows chưa trả khung hình. Chờ cửa sổ phản hồi rồi thử lại.");
            }
        } else if let Some(target) = self.selected
            && Instant::now() >= self.frame_at
        {
            if worker.requests.try_send(target).is_ok() {
                let now = Instant::now();
                worker.pending = Some((self.generation, now));
                self.frame_at = now + FRAME_INTERVAL;
            } else {
                self.stop("Không gửi được yêu cầu xem trước đến GDI.");
            }
        }
    }

    fn show_snapshot(&mut self, ctx: &Context, mut frame: Snapshot) {
        if let Some(camera) = self.webcam.as_ref().and_then(Webcam::frame) {
            frame.image = crate::effects::webcam_preview(frame.image, &camera,
                self.camera_shape, self.camera_corner);
        }
        if let Some(preview) = &mut self.preview
            && preview.size == frame.size
        {
            preview.texture.set(frame.image, TextureOptions::LINEAR);
        } else {
            self.clear_frame();
            self.preview = Some(Preview {
                texture: ctx.load_texture("GDI preview", frame.image, TextureOptions::LINEAR),
                size: frame.size,
            });
        }
        self.status = "Đang xem trước nguồn đã chọn.".into();
    }

    fn settings(&mut self, ui: &mut Ui) -> bool {
        ui.label(RichText::new("PHIÊN QUAY MỚI").color(PRIMARY).strong());
        ui.heading(RichText::new("Thầy muốn quay gì?").size(32.0));
        ui.label(RichText::new("Chọn phần màn hình sẽ xuất hiện trong video.").color(MUTED));
        let previous_scope = self.scope;
        ui.columns(3, |columns| {
            for (ui, (scope, title, description)) in columns.iter_mut().zip([
                (Scope::Screen, "Toàn màn hình", "Ghi cả bài trình chiếu và các thao tác."),
                (Scope::Window, "Một cửa sổ", "Chỉ ghi ứng dụng thầy chọn."),
                (Scope::Region, "Chọn vùng", "Khoanh một phần cần minh họa."),
            ]) {
                if source_card(ui, scope, title, description, self.choosing_source && self.scope == scope) {
                    self.scope = scope;
                    self.choosing_source = true;
                }
            }
        });
        if !self.choosing_source { return false; }
        if (previous_scope == Scope::Window) != (self.scope == Scope::Window) {
            self.selected = None;
            self.stop("Chọn nguồn để xem trước.");
        } else if previous_scope != self.scope {
            self.drag_start = None;
            self.region = None;
            self.region_source_size = None;
        }

        ui.label(RichText::new(if self.scope == Scope::Window { "Cửa sổ" } else { "Màn hình" }).strong());
        let mut selected = self.selected;
        match self.sources() {
            Ok(sources) if !sources.is_empty() => {
                let label = match selected {
                    Some(target) => sources.iter().find(|source| source.target == target)
                        .map_or("Nguồn không còn sẵn sàng", |source| source.label.as_str()),
                    None => "Chọn nguồn",
                };
                egui::ComboBox::from_id_salt("source")
                    .width(ui.available_width())
                    .truncate()
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for source in sources {
                            let label = if source.minimized {
                                format!("{} · Đã thu nhỏ", source.label)
                            } else {
                                source.label.clone()
                            };
                            ui.selectable_value(&mut selected, Some(source.target), label);
                        }
                    });
            }
            Ok(_) => { ui.label("Chưa tìm thấy nguồn khả dụng."); }
            Err(error) => { ui.label(error); }
        }
        if selected != self.selected {
            self.selected = selected;
            self.stop("Bấm Xem trước để lấy hình nguồn đã chọn.");
            self.annotations.lock().unwrap().clear();
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Làm mới nguồn").clicked() {
                self.refresh_catalog();
            }
        });
        if self.selected.is_none() {
            ui.label(RichText::new("Chọn nguồn, sau đó bật xem trước ở khung hình bên dưới.").color(MUTED));
        } else if self.scope == Scope::Region && self.region.is_none() && !self.updating {
            ui.label(RichText::new("Bật xem trước bên dưới rồi kéo chọn vùng trong ảnh.").color(MUTED));
        }

        false
    }

    fn recording_selection(&self) -> Result<Selection, String> {
        let target = self.selected.ok_or("Chọn nguồn hình để quay.")?;
        self.selected_available()?;
        let region = if self.scope == Scope::Region {
            Some(self.region.zip(self.region_source_size.or_else(|| self.preview.as_ref().map(|preview| preview.size)))
                .ok_or("Bấm Xem trước rồi kéo chọn vùng cần quay.")?)
        } else {
            None
        };
        Ok(Selection { target, region })
    }

    fn capture_screenshot(&mut self) {
        if let (Ok(selection), Ok(folder)) = (self.recording_selection(), self.recording.path()) {
            match screenshot::start(selection, folder, self.annotations.lock().unwrap().clone(),
                        self.webcam.as_ref().and_then(Webcam::frame), self.camera_shape,
                        self.camera_corner) {
                Ok(result) => {
                    self.screenshot = Some(result);
                    self.screenshot_status = Some("Đang lưu ảnh…".into());
                }
                Err(error) => self.screenshot_status = Some(format!("Không chụp được ảnh: {error}")),
            }
        }
    }

    fn recording_bar(&mut self, ui: &mut Ui, show_details: &mut bool) -> bool {
        let sources = self.recording_selection().and_then(|picture| {
            Ok((picture, self.audio.recording_sources()?))
        });
        let blocker = sources.as_ref().err().cloned().or_else(|| self.recording.path().err());
        let countdown_blocker = self.countdown.map(|_| "Đang đếm ngược…");
        let start = self.recording.show_actions(ui, blocker.as_deref().or(countdown_blocker), show_details);
        if let Some(deadline) = self.countdown {
            let remaining = deadline.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u32;
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Bắt đầu quay sau {remaining}…")).strong().color(PRIMARY));
                if ui.button("Hủy").clicked() {
                    self.countdown = None;
                }
            });
        }
        if start {
            self.overlay_exclusion = None;
            self.overlay_active = true;
            let deadline = Instant::now() + Duration::from_secs(3);
            self.overlay_wait_deadline = Some(deadline);
            self.countdown = Some(deadline);
        }
        start
    }

    fn recording_overlay(&mut self, ctx: &Context) {
        let active = self.countdown.is_some() || self.recording.busy();
        let id = ViewportId::from_hash_of("phong-quay-recording-overlay");
        if !active {
            if self.overlay_active {
                ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Close);
                self.overlay_active = false;
                self.overlay_exclusion = None;
                self.overlay_wait_deadline = None;
            }
            return;
        }

        self.overlay_active = true;
        let builder = egui::ViewportBuilder::default()
            .with_title(RECORDING_OVERLAY_TITLE)
            .with_inner_size([470.0, 88.0])
            .with_min_inner_size([470.0, 88.0])
            .with_max_inner_size([470.0, 88.0])
            .with_position(pos2(40.0, 70.0))
            .with_always_on_top()
            .with_resizable(false)
            .with_close_button(false)
            .with_taskbar(false);
        let mut pause = false;
        let mut stop = false;
        let mut cancel_countdown = false;
        let mut close_requested = false;
        let was_excluded = self.overlay_exclusion.as_ref().is_some_and(Result::is_ok);
        ctx.show_viewport_immediate(id, builder, |overlay_ctx, class| {
            let exclusion = if class == egui::ViewportClass::Immediate {
                exclude_recording_overlay()
            } else {
                Err("Bộ dựng giao diện hiện tại không hỗ trợ thanh trạng thái an toàn.".into())
            };
            self.overlay_exclusion = match exclusion {
                Ok(Some(())) => Some(Ok(())),
                Ok(None) if !was_excluded => None,
                Ok(None) => Some(Err("Không tìm thấy cửa sổ thanh điều khiển để xác minh chế độ ẩn.".into())),
                Err(error) => Some(Err(error)),
            };
            if matches!(self.overlay_exclusion.as_ref(), Some(Err(_))) {
                overlay_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            close_requested = overlay_ctx.input(|input| input.viewport().close_requested());
            if close_requested {
                overlay_ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            egui::CentralPanel::default()
                .frame(Frame::new().fill(Color32::from_rgb(232, 242, 255))
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(egui::Margin::symmetric(14, 8)))
                .show(overlay_ctx, |ui| {
                    if let Some(deadline) = self.countdown {
                        let remaining = deadline.saturating_duration_since(Instant::now())
                            .as_secs_f32().ceil() as u32;
                        ui.horizontal(|ui| {
                            ui.colored_label(PRIMARY, "●");
                            ui.label(RichText::new(format!("BẮT ĐẦU SAU  {remaining}"))
                                .strong().color(INK));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                cancel_countdown = ui.button("Hủy").clicked();
                            });
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.colored_label(if self.recording.paused() { MUTED } else { RECORD }, "●");
                            ui.vertical(|ui| {
                                ui.label(RichText::new(self.recording.overlay_status()).strong().color(INK));
                                ui.label(RichText::new(self.recording.overlay_elapsed()).monospace().color(MUTED));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if self.recording.overlay_can_stop() {
                                    stop = ui.add(action_button("Dừng & lưu", RECORD))
                                        .on_hover_text("Kết thúc ghi hình, lưu và ghép video")
                                        .clicked();
                                }
                                if self.recording.overlay_can_pause() {
                                    let label = if self.recording.paused() { "Tiếp tục" } else { "Tạm dừng" };
                                    pause = ui.button(label).clicked();
                                }
                            });
                        });
                    }
                    if let Some(Err(error)) = &self.overlay_exclusion {
                        ui.colored_label(RECORD, error);
                    }
                });
        });
        if cancel_countdown || close_requested && self.countdown.is_some() {
            self.countdown = None;
            self.overlay_wait_deadline = None;
        }
        if pause {
            self.recording.overlay_toggle_pause();
        }
        if stop || close_requested && self.recording.busy() {
            self.recording.overlay_stop();
        }
        if let Some(Err(error)) = &self.overlay_exclusion {
            self.status = error.clone();
            self.screenshot_status = Some(error.clone());
            if self.recording.busy() {
                self.recording.overlay_stop();
            } else {
                self.countdown = None;
                self.overlay_wait_deadline = None;
            }
        }
    }

    fn start_after_countdown(&mut self) {
        let sources = self.recording_selection().and_then(|picture| {
            if self.webcam.as_ref().is_some_and(|camera| camera.frame().is_none()) {
                return Err("Webcam chưa trả khung hình. Tắt webcam hoặc kiểm tra quyền truy cập.".into());
            }
            Ok((picture, self.audio.recording_sources()?, self.recording.path()?))
        });
        if let Err(error) = &sources {
            self.status = format!("Không bắt đầu quay: {error}");
            self.screenshot_status = Some(self.status.clone());
        }
        if let Ok((picture, audio, folder)) = sources && !self.recording.busy() {
            self.generation += 1;
            self.updating = false;
            self.status = "Đã tạm dừng xem trước.".into();
            let audio_tests = self.audio.stop_tests_for_recording();
            let purpose = match self.purpose {
                Purpose::Meeting => "meeting",
                Purpose::Tutorial => "guide",
            };
            let effects = crate::recording::EffectsConfig {
                zoom: self.zoom_cursor,
                zoom_key: self.zoom_key,
                show_cursor: self.show_cursor,
                highlight_clicks: self.highlight_clicks,
                click_sound: if self.click_sound { self.click_volume } else { 0.0 },
                camera_shape: self.camera_shape,
                camera_corner: self.camera_corner,
            };
            self.recording.start(crate::recording::Config {
                picture, audio, folder, audio_tests, purpose, effects,
                annotations: Arc::clone(&self.annotations),
                webcam: self.webcam.as_ref().map(Webcam::shared),
                fps: self.fps,
            });
        }
    }

    fn preview(&mut self, ui: &mut Ui, locked: bool, max_height: f32) {
        let mut capture_clicked = false;
        let mut preview_clicked = false;
        let mut stop_preview_clicked = false;
        ui.horizontal_wrapped(|ui| {
            let (color, label) = if self.recording.paused() {
                (BORDER, "Đã tạm dừng")
            } else if locked {
                (Color32::from_rgb(220, 38, 38), "Đang ghi hình")
            } else if self.updating {
                (ACCENT, "Xem trước trực tiếp")
            } else {
                (BORDER, "Chưa bật xem trước")
            };
            ui.colored_label(color, "●");
            ui.label(RichText::new(format!("{} · {label}", self.scope.label())).color(INK).strong());
            if let Some(preview) = &self.preview {
                ui.label(RichText::new(format!("  ·  {} × {}  ·  xuất {} fps",
                    preview.size[0], preview.size[1], self.fps))
                    .monospace().color(MUTED));
            }
            if locked && self.recording.zoomed() {
                ui.label(RichText::new("ZOOM 2×").color(ACCENT).strong());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !locked {
                    if self.updating {
                        stop_preview_clicked = ui.button("Dừng xem trước").clicked();
                    } else {
                        preview_clicked = ui.add_enabled(
                            self.selected.is_some(),
                            action_button("Xem trước", PRIMARY),
                        ).clicked();
                    }
                }
                let can_capture = !locked && self.preview.is_some() && self.screenshot.is_none()
                    && self.recording_selection().is_ok() && self.recording.path().is_ok();
                capture_clicked = ui.add_enabled(can_capture, egui::Button::new("Chụp ảnh"))
                    .clicked();
            });
        });
        if preview_clicked {
            self.begin();
        }
        if stop_preview_clicked {
            self.stop("Đã dừng xem trước.");
        }
        if capture_clicked {
            self.capture_screenshot();
        }
        ui.add_space(14.0);
        let width = ui.available_width().max(1.0);
        let height = (width * 9.0 / 16.0).clamp(150.0, max_height);
        let (bounds, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        ui.painter().rect_filled(bounds, 12, STAGE);
        ui.painter().rect_stroke(bounds, 12, Stroke::new(1.0_f32, Color32::from_rgb(60, 81, 89)), StrokeKind::Inside);

        let Some(preview) = self.preview.as_ref() else {
            let text = if self.updating { "Đang chờ khung hình…" } else { "Chọn nguồn và bấm Xem trước" };
            ui.painter().text(bounds.center(), egui::Align2::CENTER_CENTER, text,
                egui::FontId::proportional(20.0), Color32::WHITE);
            ui.label(RichText::new(&self.status).color(MUTED));
            return;
        };

        let size = preview.size;
        let image_bounds = fit_preview(bounds.shrink(4.0), size);
        ui.painter().image(
            preview.texture.id(), image_bounds,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE,
        );
        if self.scope == Scope::Region && !locked && self.annotation_tool == Tool::Cursor {
            self.select_region(ui, image_bounds, size, locked);
        }
        self.annotation_canvas(ui, image_bounds, locked);
        if let Some(deadline) = self.countdown {
            let remaining = deadline.saturating_duration_since(Instant::now())
                .as_secs_f32().ceil() as u32;
            if remaining > 0 {
                let card = Rect::from_center_size(bounds.center(), vec2(200.0, 190.0));
                ui.painter().rect_filled(card, 18.0, Color32::from_black_alpha(185));
                ui.painter().text(card.center() - vec2(0.0, 20.0),
                    egui::Align2::CENTER_CENTER, remaining.to_string(),
                    egui::FontId::proportional(112.0), Color32::WHITE);
                ui.painter().text(pos2(card.center().x, card.bottom() - 28.0),
                    egui::Align2::CENTER_CENTER, "BẮT ĐẦU QUAY",
                    egui::FontId::proportional(17.0), ACCENT);
            }
        }

        let [width, height] = size;
        if self.scope == Scope::Region {
            let dimensions = self.region.map_or_else(
                || format!("Nguồn {width} × {height} px"),
                |region| format!(
                    "Vùng {} × {} px · X {} · Y {}",
                    region.right - region.left, region.bottom - region.top, region.left, region.top,
                ),
            );
            ui.label(RichText::new(dimensions).strong());
            if !locked {
            ui.label(RichText::new("Kéo trong ảnh của một màn hình. Nhấn Esc để hủy vùng.")
                .color(MUTED));
            }
        } else {
            ui.label(RichText::new(format!("Nguồn {width} × {height} px"))
                .color(MUTED));
        }
        if locked {
            ui.label(RichText::new(format!("Hình ghi{}; Ctrl + Alt + {} để bật/tắt zoom.",
                if self.recording.paused() { " đã tạm dừng" } else { " trực tiếp" },
                char::from_u32(self.zoom_key as u32).unwrap_or('Z'))).color(MUTED));
        }
        if let Some(status) = &self.screenshot_status {
            ui.label(RichText::new(status).small().color(MUTED));
        }
        ui.add_space(8.0);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Chú thích:").color(INK));
            for (tool, name) in [
                (Tool::Cursor, "Con trỏ"), (Tool::Pen, "Bút vẽ"),
                (Tool::Arrow, "Mũi tên"), (Tool::Box, "Khung nhấn"), (Tool::Text, "Chữ"),
            ] {
                ui.selectable_value(&mut self.annotation_tool, tool, name);
            }
            if ui.button("Xóa nét").clicked() {
                self.annotations.lock().unwrap().clear();
                self.active_annotation = None;
            }
        });
        if self.annotation_tool == Tool::Text {
            ui.add(egui::TextEdit::singleline(&mut self.annotation_text)
                .desired_width(220.0).hint_text("Nhập chữ, rồi nhấp vào ảnh"));
        }
        if locked && self.recording.zoomed() {
            ui.label(RichText::new("Tắt zoom trước khi đặt chú thích mới.").color(MUTED));
        }
    }

    fn annotation_canvas(&mut self, ui: &mut Ui, image: Rect, locked: bool) {
        let cropped = self.region.zip(self.region_source_size).filter(|(region, _)| {
            self.scope == Scope::Region && self.preview.as_ref().is_some_and(|preview|
                preview.size == [region.right - region.left, region.bottom - region.top])
        });
        let to_stage = |point: [f32; 2]| -> [f32; 2] {
            if let Some((region, original)) = cropped {
                [(point[0] * original[0] as f32 - region.left as f32)
                    / (region.right - region.left) as f32,
                 (point[1] * original[1] as f32 - region.top as f32)
                    / (region.bottom - region.top) as f32]
            } else { point }
        };
        let stored = if locked { Vec::new() } else { self.annotations.lock().unwrap().clone() };
        for annotation in stored.iter().chain(self.active_annotation.iter()) {
            let points = annotation.points.iter()
                .map(|point| {
                    let point = to_stage(*point);
                    pos2(image.left() + point[0] * image.width(),
                        image.top() + point[1] * image.height())
                }).collect::<Vec<_>>();
            let stroke = Stroke::new(2.0_f32, Color32::from_rgb(220, 38, 38));
            match annotation.tool {
                Tool::Pen | Tool::Arrow => {
                    for pair in points.windows(2) { ui.painter().line_segment([pair[0], pair[1]], stroke); }
                    if annotation.tool == Tool::Arrow && points.len() > 1 {
                        let end = *points.last().unwrap();
                        let d = (end - points[0]).normalized();
                        for side in [-1.0_f32, 1.0] {
                            let tail = end - d * 13.0 + vec2(-d.y, d.x) * side * 7.0;
                            ui.painter().line_segment([end, tail], stroke);
                        }
                    }
                }
                Tool::Box if points.len() > 1 => {
                    ui.painter().rect_stroke(Rect::from_two_pos(points[0], *points.last().unwrap()),
                        0, stroke, StrokeKind::Inside);
                }
                Tool::Text if !points.is_empty() => {
                    ui.painter().text(points[0], egui::Align2::LEFT_TOP, &annotation.text,
                        egui::FontId::proportional(16.0), Color32::from_rgb(220, 38, 38));
                }
                _ => {}
            }
        }
        if self.annotation_tool == Tool::Cursor || locked && self.recording.zoomed() {
            return;
        }
        let response = ui.interact(image, ui.id().with("studio-annotation"), Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::Crosshair);
        let point = |position: egui::Pos2| {
            let stage = [((position.x - image.left()) / image.width()).clamp(0.0, 1.0),
                ((position.y - image.top()) / image.height()).clamp(0.0, 1.0)];
            if let Some((region, original)) = cropped {
                [(region.left as f32 + stage[0] * (region.right - region.left) as f32) / original[0] as f32,
                 (region.top as f32 + stage[1] * (region.bottom - region.top) as f32) / original[1] as f32]
            } else { stage }
        };
        if self.annotation_tool == Tool::Text {
            if response.clicked() && !self.annotation_text.trim().is_empty()
                && let Some(position) = response.interact_pointer_pos() {
                let mut annotations = self.annotations.lock().unwrap();
                if annotations.len() < 128 {
                    annotations.push(Annotation {
                        tool: Tool::Text, points: vec![point(position)],
                        text: self.annotation_text.chars().take(120).collect(),
                    });
                }
            }
            return;
        }
        if response.drag_started() && let Some(position) = response.interact_pointer_pos() {
            self.active_annotation = Some(Annotation {
                tool: self.annotation_tool, points: vec![point(position)], text: String::new(),
            });
        }
        if let Some(annotation) = &mut self.active_annotation
            && let Some(position) = response.interact_pointer_pos() {
            let next = point(position);
            if annotation.tool != Tool::Pen && annotation.points.len() > 1 {
                annotation.points.pop();
            }
            if annotation.points.len() < 2048 && annotation.points.last() != Some(&next) {
                annotation.points.push(next);
            }
        }
        if response.drag_stopped() {
            if let Some(annotation) = self.active_annotation.take()
                && annotation.points.len() > 1 {
                let mut annotations = self.annotations.lock().unwrap();
                if annotations.len() < 128 {
                    annotations.push(annotation);
                }
            }
        }
    }

    fn audio_and_folder(&mut self, ui: &mut Ui, locked: bool, starting: bool) {
        section(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Thiết bị");
                ui.add_enabled_ui(!locked, |ui| self.audio.toggles(ui));
                let mut camera_enabled = self.webcam.is_some();
                if ui.add_enabled(!locked, egui::Checkbox::new(&mut camera_enabled, "Webcam"))
                    .changed() {
                    if camera_enabled {
                        match Webcam::start(0) {
                            Ok(camera) => {
                                self.webcam = Some(camera);
                                self.webcam_error = None;
                            }
                            Err(error) => self.webcam_error = Some(format!("Không mở được webcam: {error}")),
                        }
                    } else {
                        self.webcam = None;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.selectable_label(self.advanced_open, "Tùy chỉnh").clicked() {
                        self.advanced_open = !self.advanced_open;
                    }
                });
            });
            ui.add_enabled_ui(!locked, |ui| self.audio.show(ui));
            if let Some(camera) = &self.webcam {
                ui.label(RichText::new(camera.status()).color(MUTED));
            }
            if self.webcam.is_some() {
                ui.add_enabled_ui(!locked, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Viền camera:");
                        ui.selectable_value(&mut self.camera_shape,
                            crate::effects::CameraShape::Circle, "Tròn");
                        ui.selectable_value(&mut self.camera_shape,
                            crate::effects::CameraShape::RoundedSquare, "Vuông bo góc");
                    });
                    ui.vertical_centered(|ui| {
                        ui.label("Vị trí camera trong video");
                        egui::Grid::new("camera-corner-grid")
                            .num_columns(2)
                            .spacing(vec2(10.0, 6.0))
                            .show(ui, |ui| {
                                for (corner, label) in [
                                    (crate::effects::CameraCorner::TopLeft, "↖  Trên trái"),
                                    (crate::effects::CameraCorner::TopRight, "Trên phải  ↗"),
                                    (crate::effects::CameraCorner::BottomLeft, "↙  Dưới trái"),
                                    (crate::effects::CameraCorner::BottomRight, "Dưới phải  ↘"),
                                ] {
                                    let selected = self.camera_corner == corner;
                                    if ui.add_sized(
                                        [142.0, 36.0],
                                        egui::Button::selectable(selected, label),
                                    ).clicked() {
                                        self.camera_corner = corner;
                                    }
                                    if matches!(corner, crate::effects::CameraCorner::TopRight
                                        | crate::effects::CameraCorner::BottomRight) {
                                        ui.end_row();
                                    }
                                }
                            });
                    });
                });
            }
            if let Some(error) = &self.webcam_error {
                ui.colored_label(Color32::from_rgb(157, 37, 49), error);
            }
            if !self.advanced_open { return; }
            ui.separator();
            if ui.button("Phím tắt và thông tin").clicked() {
                self.settings_open = true;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label("Mục đích");
                ui.selectable_value(&mut self.purpose, Purpose::Meeting, "Cuộc họp");
                ui.selectable_value(&mut self.purpose, Purpose::Tutorial, "Hướng dẫn");
            });
            step_title(ui, 1, "Lưu & chất lượng");
            ui.label(RichText::new("MP4 · H.264 · tối đa 1080p").color(MUTED));
            self.recording.show_folder(ui, starting);
            ui.add_enabled_ui(!locked, |ui| {
                egui::ComboBox::from_id_salt("video-fps")
                    .selected_text(format!("Chất lượng chuyển động · {} fps", self.fps))
                    .show_ui(ui, |ui| {
                        for fps in [30, 60] {
                            ui.selectable_value(&mut self.fps, fps, format!("{fps} fps"));
                        }
                    });
                if self.fps == 60 {
                    ui.label(RichText::new("60 fps cần máy đủ nhanh; nếu quá tải, bộ ghi sẽ báo khung trễ.")
                        .small().color(MUTED));
                }
            });
            ui.add_space(4.0);
            ui.separator();
            ui.label(RichText::new("Công cụ hướng dẫn").size(17.0).strong().color(INK));
            ui.add_enabled_ui(!locked, |ui| {
                ui.checkbox(&mut self.zoom_cursor,
                    format!("Zoom 2× theo con trỏ · Ctrl + Alt + {}",
                        char::from_u32(self.zoom_key as u32).unwrap_or('Z')));
                ui.checkbox(&mut self.show_cursor, "Hiện con trỏ trong video");
                ui.checkbox(&mut self.highlight_clicks, "Làm nổi bật lần nhấp chuột");
                ui.checkbox(&mut self.click_sound, "Âm thanh nhấp chuột trong video");
                if self.click_sound {
                    ui.add(egui::Slider::new(&mut self.click_volume, 0.1..=1.0).text("Âm lượng"));
                }
            });
        });
    }

    fn content(&mut self, ui: &mut Ui, starting: bool, show_details: bool) {
        let locked = self.recording.busy();
        let height = (ui.available_height() - 180.0).max(150.0);
        egui::ScrollArea::vertical().id_salt("session-workspace")
            .scroll_source(egui::scroll_area::ScrollSource { drag: false, ..Default::default() })
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let width = ui.available_width().min(1056.0);
                    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(width);
                        let mut focus = false;
                        if !locked {
                            focus = self.settings(ui);
                            self.audio_and_folder(ui, locked, starting);
                        }
                        if locked || self.selected.is_some() {
                            let response = section(ui, |ui| self.preview(ui, locked, height));
                            if focus { response.response.scroll_to_me(Some(Align::TOP)); }
                        }
                        self.recording.show_feedback(ui, show_details);
                    });
                });
            });
    }

    fn select_region(&mut self, ui: &mut Ui, image: Rect, size: [u32; 2], locked: bool) {
        let dragging = if locked {
            None
        } else {
            let response = ui.interact(image, ui.id().with("region"), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::Crosshair);
            let primary = PointerButton::Primary;
            if response.drag_started_by(primary)
                && let Some(origin) = ui.input(|i| i.pointer.press_origin())
            {
                self.drag_start = Some(normalized_point(image, origin));
                self.region = None;
            }
            let dragging = self.drag_start.and_then(|start| {
                let position = response.interact_pointer_pos()?;
                Region::from_drag(start, normalized_point(image, position), size)
            });
            if response.drag_stopped_by(primary) {
                self.region = dragging;
                self.region_source_size = self.preview.as_ref().map(|preview| preview.size);
                self.drag_start = None;
            } else if !ui.input(|i| i.pointer.button_down(primary)) {
                self.drag_start = None;
            }
            dragging
        };
        if let Some(region) = dragging.or(self.region) {
            let selected = region.in_preview(image, size);
            let shade = Color32::from_black_alpha(155);
            for area in [
                Rect::from_min_max(image.min, pos2(image.right(), selected.top())),
                Rect::from_min_max(pos2(image.left(), selected.bottom()), image.max),
                Rect::from_min_max(pos2(image.left(), selected.top()), selected.left_bottom()),
                Rect::from_min_max(selected.right_top(), pos2(image.right(), selected.bottom())),
            ] {
                ui.painter().rect_filled(area, 0, shade);
            }
            ui.painter().rect_stroke(selected, 0, Stroke::new(1.5_f32, ACCENT), StrokeKind::Inside);
        }
    }
}

impl eframe::App for Studio {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.recording.update(ctx);
        if self.countdown.is_some_and(|deadline| Instant::now() >= deadline) {
            match self.overlay_exclusion.as_ref() {
                Some(Ok(())) => {
                    self.countdown = None;
                    self.overlay_wait_deadline = None;
                    self.start_after_countdown();
                }
                Some(Err(error)) => {
                    self.countdown = None;
                    self.overlay_wait_deadline = None;
                    self.status = format!("Không bắt đầu quay: {error}");
                    self.screenshot_status = Some(self.status.clone());
                }
                None if self.overlay_wait_deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
                    self.countdown = None;
                    self.overlay_wait_deadline = None;
                    self.status = "Không bắt đầu quay: chưa xác minh được chế độ ẩn thanh điều khiển.".into();
                    self.screenshot_status = Some(self.status.clone());
                }
                None => self.countdown = Some(Instant::now() + Duration::from_millis(100)),
            }
        }
        if let Some(frame) = self.recording.take_preview() {
            let texture = ctx.load_texture("Recorded picture", frame.image, TextureOptions::LINEAR);
            self.preview = Some(Preview { texture, size: frame.size });
        }
        if let Some(receiver) = &self.screenshot {
            match receiver.try_recv() {
                Ok(Ok(path)) => {
                    self.screenshot_status = Some(format!("Đã lưu ảnh: {}", path.display()));
                    self.screenshot = None;
                }
                Ok(Err(error)) => {
                    self.screenshot_status = Some(format!("Không chụp được ảnh: {error}"));
                    self.screenshot = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.screenshot_status = Some("Luồng chụp ảnh đã dừng.".into());
                    self.screenshot = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if !self.recording.busy() && Instant::now() >= self.catalog_at {
            self.refresh_catalog();
        }
        self.update_preview(ctx);
        egui::TopBottomPanel::top("studio-header")
            .frame(Frame::new().fill(SURFACE).stroke(Stroke::new(1.0_f32, BORDER))
                .inner_margin(egui::Margin::symmetric(18, 8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let size = vec2(34.0, 34.0 * LOGO_SIZE[1] as f32 / LOGO_SIZE[0] as f32);
                    ui.image((self.logo.id(), size));
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Phòng quay").size(17.0).strong().color(INK));
                        ui.label(RichText::new("Trường TH Lương Thế Vinh").small().color(MUTED));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.selectable_label(self.library_open, "Thư viện video").clicked() {
                            self.library_open = !self.library_open;
                        }
                    });
                });
            });
        if self.settings_open {
            egui::Window::new("Cài đặt Phòng quay")
                .open(&mut self.settings_open).resizable(false).show(ctx, |ui| {
                    ui.label(format!("Chất lượng hiện tại · MP4 H.264, tối đa 1920 × 1080, {} fps", self.fps));
                    ui.label("Phím zoom khi đang quay:");
                    ui.add_enabled_ui(!self.recording.busy(), |ui| {
                        egui::ComboBox::from_id_salt("zoom-key").selected_text(
                            format!("Ctrl + Alt + {}", char::from_u32(self.zoom_key as u32).unwrap_or('Z')))
                            .show_ui(ui, |ui| {
                                for key in ['Z', 'X', 'Q'] {
                                    ui.selectable_value(&mut self.zoom_key, key as i32,
                                        format!("Ctrl + Alt + {key}"));
                                }
                            });
                    });
                    ui.label("Đổi thư mục lưu ở mục Tùy chỉnh.");
                    ui.label("Webcam chỉ bật khi bạn tích chọn; micro chỉ mở khi kiểm tra hoặc quay.");
                });
        }
        let mut show_details = false;
        let starting = egui::TopBottomPanel::bottom("recording")
            .frame(Frame::new().fill(SURFACE).stroke(Stroke::new(1.0_f32, BORDER))
                .inner_margin(egui::Margin::symmetric(18, 6)))
            .show(ctx, |ui| self.recording_bar(ui, &mut show_details))
            .inner;
        if !self.recording.busy() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.drag_start = None;
            self.region = None;
            self.region_source_size = None;
        }
        if self.library_open {
            egui::SidePanel::left("video-library").resizable(false).default_width(258.0)
                .frame(Frame::new().fill(BACKGROUND)
                    .stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(16))
                .show(ctx, |ui| self.recording.show_library(ui));
        }
        egui::CentralPanel::default().frame(Frame::new().fill(BACKGROUND)).show(ctx, |ui| {
            Frame::new().inner_margin(egui::Margin::symmetric(14, 12))
                .show(ui, |ui| self.content(ui, starting, show_details));
        });
        self.recording_overlay(ctx);
        ctx.request_repaint_after(if self.updating || self.recording.busy() || self.recording.refreshing()
            || self.screenshot.is_some() || self.countdown.is_some() || self.webcam.is_some() {
            FRAME_INTERVAL
        } else {
            LIST_INTERVAL
        });
    }
}
