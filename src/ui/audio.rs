use std::sync::mpsc::{Receiver, TryRecvError, TrySendError, sync_channel};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Color32, RichText, Ui};

use super::{ACCENT, MUTED};
use crate::audio::{Source, Status, TestWorker};
use crate::wasapi::{self, Endpoint, EndpointCatalog, Flow, ProcessApp, ProcessSupport, ProcessTarget};

const CATALOG_INTERVAL: Duration = Duration::from_secs(1);
const TEST_REFRESH: Duration = Duration::from_millis(80);
const ERROR: Color32 = Color32::from_rgb(153, 42, 34);
const MEET_NOTICE: &str = "Thu theo cây tiến trình Chrome/Edge, có thể gồm tiếng các tab khác ngoài Meet.";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SystemSound {
    Zoom,
    Meet,
    #[default]
    WholeMachine,
}

impl SystemSound {
    fn label(self) -> &'static str {
        match self {
            Self::Zoom => "Zoom (cây tiến trình desktop)",
            Self::Meet => "Google Meet (cây tiến trình Chrome/Edge)",
            Self::WholeMachine => "Toàn bộ tiếng máy (endpoint phát đã chọn)",
        }
    }

    fn blocker(self, support: ProcessSupport) -> Option<String> {
        match self {
            Self::Zoom | Self::Meet => support.blocker(),
            Self::WholeMachine => None,
        }
    }

    fn accepts(self, app: ProcessApp) -> bool {
        matches!((self, app), (Self::Zoom, ProcessApp::Zoom) | (Self::Meet, ProcessApp::Chrome | ProcessApp::Edge))
    }
}

#[derive(Default)]
struct Input {
    enabled: bool,
    selected: Option<Endpoint>,
    worker: Option<TestWorker>,
    start_error: Option<String>,
}

impl Input {
    fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(TestWorker::busy)
    }

    fn endpoint_source(&self, flow: Flow) -> Option<Source> {
        self.selected.clone().map(|endpoint| Source::Endpoint(flow, endpoint))
    }

    fn start(&mut self, source: Option<Source>) {
        if let Some(source) = source {
            self.start_error = None;
            match TestWorker::start(source) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => self.start_error = Some(format!("Không tạo được luồng kiểm tra ({error})")),
            }
        }
    }

    fn stop(&mut self) {
        self.start_error = None;
        if let Some(worker) = &self.worker {
            worker.stop();
        }
    }

    fn toggle(&mut self, ui: &mut Ui, label: &str) {
        if ui.checkbox(&mut self.enabled, RichText::new(label).strong()).changed() && !self.enabled {
            self.stop();
        }
    }

    fn endpoint(&mut self, ui: &mut Ui, id: &str, catalog: &Result<EndpointCatalog, String>) {
        let catalog = match catalog {
            Ok(catalog) => catalog,
            Err(error) => {
                if let Some(selected) = &self.selected {
                    ui.label(&selected.name);
                }
                ui.label(RichText::new(error).color(MUTED));
                return;
            }
        };
        let current_id = self.selected.as_ref().map(|selected| &selected.id);
        let current = catalog.endpoints.iter().find(|endpoint| Some(&endpoint.id) == current_id);
        let label = current.or(self.selected.as_ref()).map_or("Chọn endpoint", |endpoint| &endpoint.name);
        let mut selection = None;
        egui::ComboBox::from_id_salt(id).width(ui.available_width()).truncate()
            .selected_text(label)
            .show_ui(ui, |ui| {
                for endpoint in &catalog.endpoints {
                    let is_default = catalog.default_id.as_ref() == Some(&endpoint.id);
                    let label = if is_default { format!("{} · Mặc định Windows", endpoint.name) } else { endpoint.name.clone() };
                    let tooltip = String::from_utf16_lossy(&endpoint.id[..endpoint.id.len() - 1]);
                    if ui.selectable_label(Some(&endpoint.id) == current_id, label).on_hover_text(tooltip).clicked() {
                        selection = Some(endpoint);
                    }
                }
            });
        if let Some(endpoint) = selection {
            if current_id != Some(&endpoint.id) {
                self.stop();
            }
            self.selected = Some(endpoint.clone());
        } else if self.selected.is_some() && current.is_none() {
            ui.label(RichText::new("Endpoint đã chọn không có trong danh sách hoạt động.").color(ERROR));
        } else if catalog.endpoints.is_empty() {
            ui.label(RichText::new("Chưa có endpoint hoạt động.").color(MUTED));
        }
        if let Some(default) = catalog.endpoints.iter().find(|endpoint| catalog.default_id.as_ref() == Some(&endpoint.id)) {
            ui.label(RichText::new(format!("Mặc định Windows hiện tại · {}", default.name)).color(MUTED));
        }
    }

    fn status(&self, ui: &mut Ui) {
        let status = self.start_error.as_ref().map(|error| Status::Failed(error.clone()))
            .or_else(|| self.worker.as_ref().map(TestWorker::status)).unwrap_or(Status::Idle);
        match status {
            Status::Idle => {}
            Status::Opening => { ui.label("Đang mở nguồn đã chọn…"); }
            Status::Active(peak) => {
                let (fraction, label) = if peak > 0.0 {
                    let db = 20.0 * peak.log10();
                    (((db + 60.0) / 60.0).clamp(0.0, 1.0), format!("Đỉnh {db:.0} dBFS"))
                } else {
                    (0.0, "Đỉnh −∞ dBFS".into())
                };
                ui.add(egui::ProgressBar::new(fraction).fill(ACCENT).text(label));
            }
            Status::Retrying { error, attempt, total } => {
                ui.label(RichText::new(format!("{error} · Đang thử nối lại nguồn đã chọn ({attempt}/{total})…")).color(ERROR));
            }
            Status::Failed(error) => {
                ui.label(RichText::new(format!("Đã dừng nguồn này · {error}")).color(ERROR));
            }
            Status::Stopping => { ui.label("Đang dừng kiểm tra…"); }
        }
    }
}

struct Catalogs {
    endpoints: [Result<EndpointCatalog, String>; 2],
    processes: Result<Vec<ProcessTarget>, String>,
}

impl Catalogs {
    fn pending(message: String) -> Self {
        Self { endpoints: [Err(message.clone()), Err(message.clone())], processes: Err(message) }
    }
}

pub(super) struct AudioControls {
    mode: SystemSound,
    system: Input,
    microphone: Input,
    process_support: ProcessSupport,
    process: Option<ProcessTarget>,
    results: Option<Receiver<Catalogs>>,
    catalogs: Catalogs,
}

impl AudioControls {
    pub(super) fn new() -> Self {
        let (updates, results) = sync_channel(1);
        let process_support = ProcessSupport::detect();
        // Đọc metadata. Chỉ TestWorker mới kích hoạt và khởi chạy WASAPI.
        let catalog_thread = thread::Builder::new().name("audio-sources".into()).spawn(move || {
            loop {
                let catalogs = Catalogs {
                    endpoints: wasapi::enumerate(),
                    processes: if process_support == ProcessSupport::Available {
                        wasapi::enumerate_processes().map_err(|error| format!("Không đọc được danh sách tiến trình ({error})"))
                    } else {
                        Ok(Vec::new())
                    },
                };
                match updates.try_send(catalogs) {
                    Ok(()) | Err(TrySendError::Full(_)) => thread::sleep(CATALOG_INTERVAL),
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
        });
        let (results, message) = match catalog_thread {
            Ok(_) => (Some(results), "Đang tìm nguồn âm thanh…".into()),
            Err(error) => (None, format!("Không đọc được danh sách nguồn âm thanh ({error})")),
        };
        Self {
            mode: SystemSound::default(),
            system: Input::default(),
            microphone: Input::default(),
            process_support,
            process: None,
            results,
            catalogs: Catalogs::pending(message),
        }
    }

    fn select_process(&mut self, ui: &mut Ui) -> Option<Source> {
        let processes = match &self.catalogs.processes {
            Ok(processes) => processes,
            Err(error) => {
                if let Some(target) = &self.process {
                    ui.label(target.label());
                }
                ui.label(RichText::new(error).color(ERROR));
                return None;
            }
        };
        let mut candidates = processes.iter().filter(|target| self.mode.accepts(target.app)).peekable();
        let empty = candidates.peek().is_none();
        let label = self.process.as_ref().map_or_else(|| "Chọn tiến trình".into(), ProcessTarget::label);
        let mut selection = None;
        egui::ComboBox::from_id_salt("audio-target-pid").width(ui.available_width()).truncate()
            .selected_text(label).show_ui(ui, |ui| {
                for target in candidates {
                    if ui.selectable_label(self.process.as_ref() == Some(target), target.label()).clicked() {
                        selection = Some(target.clone());
                    }
                }
            });
        if let Some(target) = selection && self.process.as_ref() != Some(&target) {
            self.system.stop();
            self.process = Some(target);
        }
        if let Some(target) = &self.process {
            if processes.contains(target) {
                return Some(Source::Process(target.clone()));
            }
            ui.label(RichText::new("Tiến trình đã chọn không còn trong danh sách. Hãy chọn PID hiện tại.").color(ERROR));
        } else if empty {
            ui.label(RichText::new("Chưa tìm thấy tiến trình phù hợp trong phiên Windows này.").color(MUTED));
        }
        None
    }

    pub(super) fn recording_sources(&self) -> Result<[Option<Source>; 2], String> {
        let system = if !self.system.enabled {
            None
        } else {
            if let Some(reason) = self.mode.blocker(self.process_support) {
                return Err(reason);
            }
            let source = if self.mode == SystemSound::WholeMachine {
                self.system.endpoint_source(Flow::Render).ok_or("Chọn endpoint phát cho tiếng máy.")?
            } else {
                let processes = self.catalogs.processes.as_ref().map_err(Clone::clone)?;
                let target = self.process.as_ref()
                    .filter(|target| self.mode.accepts(target.app) && processes.contains(target))
                    .ok_or("Chọn PID đang chạy cho tiếng máy.")?;
                Source::Process(target.clone())
            };
            Some(source)
        };
        let microphone = if self.microphone.enabled {
            Some(self.microphone.endpoint_source(Flow::Capture).ok_or("Chọn endpoint micro.")?)
        } else {
            None
        };
        Ok([system, microphone])
    }

    pub(super) fn stop_tests_for_recording(&mut self) -> [Option<TestWorker>; 2] {
        self.system.stop();
        self.microphone.stop();
        [self.system.worker.take(), self.microphone.worker.take()]
    }

    pub(super) fn toggles(&mut self, ui: &mut Ui) {
        self.system.toggle(ui, "Tiếng máy");
        self.microphone.toggle(ui, "Micro");
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        if let Some(results) = &self.results {
            match results.try_recv() {
                Ok(catalogs) => self.catalogs = catalogs,
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.results = None;
                    self.catalogs = Catalogs::pending("Luồng danh sách nguồn âm thanh đã dừng.".into());
                }
            }
        }

        if !self.system.enabled && !self.microphone.enabled { return; }
        let mut system_source = None;
        if self.system.enabled {
            let previous = self.mode;
            egui::ComboBox::from_id_salt("system-audio-mode").width(ui.available_width()).truncate()
                .selected_text(self.mode.label()).show_ui(ui, |ui| {
                    for mode in [SystemSound::Zoom, SystemSound::Meet, SystemSound::WholeMachine] {
                        let blocker = mode.blocker(self.process_support);
                        let entry = egui::Button::selectable(self.mode == mode, mode.label());
                        let response = ui.add_enabled(blocker.is_none(), entry);
                        if let Some(reason) = blocker {
                            response.on_disabled_hover_text(reason);
                        } else if response.clicked() {
                            self.mode = mode;
                        }
                    }
                });
            if previous != self.mode {
                self.system.stop();
                self.process = None;
            }
            if self.mode == SystemSound::WholeMachine {
                self.system.endpoint(ui, "render-endpoint", &self.catalogs.endpoints[0]);
                system_source = self.system.endpoint_source(Flow::Render);
            } else if self.mode.blocker(self.process_support).is_none() {
                system_source = self.select_process(ui);
            }
        }
        if self.system.enabled && let Some(reason) = self.process_support.blocker() {
            ui.label(RichText::new(format!("Zoom / Google Meet · {reason}")).color(ERROR));
            ui.label(RichText::new("Để thu tiếng máy, chọn Toàn bộ tiếng máy rồi chọn thiết bị phát.").color(MUTED));
        }
        if self.system.enabled
            && (self.mode == SystemSound::Meet || self.process_support != ProcessSupport::Available)
        {
            ui.label(RichText::new(MEET_NOTICE).color(MUTED));
        }
        self.system.status(ui);

        ui.separator();
        let mut microphone_source = if self.microphone.enabled {
            self.microphone.endpoint(ui, "capture-endpoint", &self.catalogs.endpoints[1]);
            self.microphone.endpoint_source(Flow::Capture)
        } else {
            None
        };
        self.microphone.status(ui);

        if self.system.busy() {
            system_source = None;
        }
        if self.microphone.busy() {
            microphone_source = None;
        }
        let busy = self.system.busy() || self.microphone.busy();
        let can_test = system_source.is_some() || microphone_source.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(can_test, egui::Button::new("Kiểm tra âm thanh")).clicked() {
                self.system.start(system_source);
                self.microphone.start(microphone_source);
            }
            if busy && ui.button("Dừng kiểm tra").clicked() {
                self.system.stop();
                self.microphone.stop();
            }
        });
        if !can_test {
            let hint = if busy {
                "Chờ kiểm tra xong hoặc bấm Dừng kiểm tra để thử lại."
            } else if self.system.enabled || self.microphone.enabled {
                "Chọn nguồn cho tiếng máy hoặc micro để kiểm tra."
            } else {
                "Bật tiếng máy hoặc micro để chọn nguồn kiểm tra. Có thể quay không kèm âm thanh."
            };
            ui.label(RichText::new(hint).color(MUTED));
        }
        if busy || self.system.busy() || self.microphone.busy() {
            ui.ctx().request_repaint_after(TEST_REFRESH);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_build_disables_both_process_modes_and_leaves_endpoint_available() {
        let support = ProcessSupport::UnsupportedBuild(19045);
        for mode in [SystemSound::Zoom, SystemSound::Meet] {
            let blocker = mode.blocker(support).unwrap();
            assert!(blocker.contains("19045") && blocker.contains("20348"));
            assert!(mode.blocker(ProcessSupport::UnknownBuild).is_some());
            assert!(mode.blocker(ProcessSupport::Available).is_none());
        }
        assert!(SystemSound::WholeMachine.blocker(support).is_none());
    }

    #[test]
    fn source_labels_describe_scope_and_match_target_executables() {
        assert!(SystemSound::Zoom.label().contains("desktop"));
        assert!(SystemSound::Meet.label().contains("Chrome/Edge"));
        assert!(MEET_NOTICE.contains("các tab khác"));
        assert!(SystemSound::WholeMachine.label().contains("endpoint"));
        assert!(SystemSound::Zoom.accepts(ProcessApp::Zoom));
        assert!(!SystemSound::Zoom.accepts(ProcessApp::Chrome));
        assert!(SystemSound::Meet.accepts(ProcessApp::Chrome));
        assert!(SystemSound::Meet.accepts(ProcessApp::Edge));
        assert!(!SystemSound::Meet.accepts(ProcessApp::Zoom));
    }
}
