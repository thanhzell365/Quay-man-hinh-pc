use std::ffi::{c_char, c_void};
use std::io;
use std::mem::{size_of, transmute};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use eframe::egui::{Color32, ColorImage};

use crate::region::Region;

type Handle = *mut c_void;
type SetDpiContext = unsafe extern "system" fn(Handle) -> Handle;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Monitor { handle: isize, device: [u16; 32] },
    Window { handle: isize, pid: u32, thread: u32 },
}

pub struct Source {
    pub target: Target,
    pub label: String,
    pub minimized: bool,
}

pub struct Snapshot {
    pub size: [u32; 2],
    pub image: ColorImage,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Bounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct CursorInfo {
    size: u32,
    flags: u32,
    cursor: Handle,
    position: Point,
}

#[repr(C)]
struct IconInfo {
    is_icon: i32,
    hotspot_x: u32,
    hotspot_y: u32,
    mask: Handle,
    color: Handle,
}

impl Bounds {
    fn size(self) -> Result<[u32; 2], String> {
        let width = i64::from(self.right) - i64::from(self.left);
        let height = i64::from(self.bottom) - i64::from(self.top);
        if width <= 0 || height <= 0 || width.saturating_mul(height) > 40_000_000 {
            return Err("Kích thước nguồn nằm ngoài giới hạn GDI.".into());
        }
        Ok([width as u32, height as u32])
    }
}

#[repr(C)]
struct MonitorInfo {
    size: u32,
    monitor: Bounds,
    work: Bounds,
    flags: u32,
    device: [u16; 32],
}

#[repr(C)]
struct BitmapInfo {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    image_size: u32,
    x_pixels_per_meter: i32,
    y_pixels_per_meter: i32,
    colors_used: u32,
    colors_important: u32,
    colors: [u32; 1],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleA(name: *const c_char) -> Handle;
    fn GetProcAddress(module: Handle, name: *const c_char) -> *mut c_void;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumDisplayMonitors(
        dc: Handle,
        clip: *const Bounds,
        callback: unsafe extern "system" fn(Handle, Handle, *mut Bounds, isize) -> i32,
        data: isize,
    ) -> i32;
    fn GetMonitorInfoW(monitor: Handle, info: *mut MonitorInfo) -> i32;
    fn EnumWindows(callback: unsafe extern "system" fn(Handle, isize) -> i32, data: isize) -> i32;
    fn GetWindowTextW(window: Handle, text: *mut u16, max_len: i32) -> i32;
    fn GetWindowThreadProcessId(window: Handle, pid: *mut u32) -> u32;
    fn IsWindowVisible(window: Handle) -> i32;
    fn IsIconic(window: Handle) -> i32;
    fn GetWindowRect(window: Handle, bounds: *mut Bounds) -> i32;
    fn PrintWindow(window: Handle, dc: Handle, flags: u32) -> i32;
    fn GetDC(window: Handle) -> Handle;
    fn ReleaseDC(window: Handle, dc: Handle) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetCursorInfo(info: *mut CursorInfo) -> i32;
    fn GetIconInfo(icon: Handle, info: *mut IconInfo) -> i32;
    fn DrawIconEx(dc: Handle, x: i32, y: i32, icon: Handle,
        width: i32, height: i32, step: u32, brush: Handle, flags: u32) -> i32;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(window: Handle, attr: u32, value: *mut c_void, size: u32) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(dc: Handle) -> Handle;
    fn DeleteDC(dc: Handle) -> i32;
    fn CreateDIBSection(
        dc: Handle,
        info: *const BitmapInfo,
        color_use: u32,
        bits: *mut *mut c_void,
        section: Handle,
        offset: u32,
    ) -> Handle;
    fn SelectObject(dc: Handle, object: Handle) -> Handle;
    fn DeleteObject(object: Handle) -> i32;
    fn BitBlt(
        dest: Handle,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        source: Handle,
        src_x: i32,
        src_y: i32,
        rop: u32,
    ) -> i32;
    fn GdiFlush() -> i32;
    fn SetTextColor(dc: Handle, color: u32) -> u32;
    fn SetBkMode(dc: Handle, mode: i32) -> i32;
    fn TextOutW(dc: Handle, x: i32, y: i32, text: *const u16, len: i32) -> i32;
}

fn api_error(api: &str) -> String {
    let error = io::Error::last_os_error();
    format!("{api} không thành công ({error}).")
}

struct DpiContext {
    set: SetDpiContext,
    previous: Handle,
}

impl DpiContext {
    fn enter() -> Result<Self, String> {
        static API: OnceLock<Option<SetDpiContext>> = OnceLock::new();
        let set = (*API.get_or_init(|| unsafe {
            let module = GetModuleHandleA(c"user32.dll".as_ptr());
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"SetThreadDpiAwarenessContext".as_ptr());
            (!proc.is_null()).then(|| transmute::<*mut c_void, SetDpiContext>(proc))
        }))
        .ok_or("Windows thiếu API DPI theo từng màn hình.")?;

        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 keeps Win32 coordinates in physical pixels.
        let previous = unsafe { set(-4_isize as Handle) };
        if previous.is_null() {
            return Err(api_error("Khởi tạo DPI theo từng màn hình"));
        }
        Ok(Self { set, previous })
    }
}

impl Drop for DpiContext {
    fn drop(&mut self) {
        unsafe { (self.set)(self.previous) };
    }
}

fn monitor_info(handle: Handle) -> Option<MonitorInfo> {
    let mut info = MonitorInfo {
        size: size_of::<MonitorInfo>() as u32,
        monitor: Bounds::default(),
        work: Bounds::default(),
        flags: 0,
        device: [0; 32],
    };
    (unsafe { GetMonitorInfoW(handle, &mut info) } != 0).then_some(info)
}

fn visible(window: Handle) -> bool {
    const DWMWA_CLOAKED: u32 = 14;
    if unsafe { IsWindowVisible(window) } == 0 {
        return false;
    }
    let mut cloaked = 0_u32;
    let result = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    result < 0 || cloaked == 0
}

pub fn monitors() -> Result<Vec<Source>, String> {
    struct Enumeration {
        sources: Vec<Source>,
        failures: usize,
    }

    unsafe extern "system" fn visit(
        handle: Handle,
        _: Handle,
        _: *mut Bounds,
        data: isize,
    ) -> i32 {
        let list = unsafe { &mut *(data as *mut Enumeration) };
        let Some(info) = monitor_info(handle) else {
            list.failures += 1;
            return 1;
        };
        let name_end = info.device.iter().position(|&c| c == 0).unwrap_or(info.device.len());
        let device = String::from_utf16_lossy(&info.device[..name_end]);
        let name = match device.strip_prefix(r"\\.\DISPLAY") {
            Some(number) => format!("Màn hình {number}"),
            None => device,
        };
        let width = i64::from(info.monitor.right) - i64::from(info.monitor.left);
        let height = i64::from(info.monitor.bottom) - i64::from(info.monitor.top);
        let primary = if info.flags & 1 != 0 { " · Chính" } else { "" };
        list.sources.push(Source {
            target: Target::Monitor { handle: handle as isize, device: info.device },
            label: format!("{name} · {width} × {height}{primary}"),
            minimized: false,
        });
        1
    }

    let _dpi = DpiContext::enter()?;
    let mut list = Enumeration { sources: Vec::new(), failures: 0 };
    if unsafe { EnumDisplayMonitors(null_mut(), null(), visit, &mut list as *mut _ as isize) }
        == 0
    {
        return Err(api_error("Liệt kê màn hình"));
    }
    if list.sources.is_empty() && list.failures > 0 {
        return Err("Không đọc được thông tin màn hình Windows.".into());
    }
    list.sources.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(list.sources)
}

pub fn windows() -> Result<Vec<Source>, String> {
    unsafe extern "system" fn visit(window: Handle, data: isize) -> i32 {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
        if thread == 0 || pid == std::process::id() || !visible(window) {
            return 1;
        }
        let mut title = [0_u16; 512];
        let len = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
        if len > 0 {
            let label = String::from_utf16_lossy(&title[..len as usize]);
            if !label.trim().is_empty() {
                let sources = unsafe { &mut *(data as *mut Vec<Source>) };
                sources.push(Source {
                    target: Target::Window { handle: window as isize, pid, thread },
                    label,
                    minimized: unsafe { IsIconic(window) } != 0,
                });
            }
        }
        1
    }

    let mut sources = Vec::new();
    if unsafe { EnumWindows(visit, &mut sources as *mut _ as isize) } == 0 {
        return Err(api_error("Liệt kê cửa sổ"));
    }
    sources.sort_by(|a: &Source, b| a.label.cmp(&b.label));
    Ok(sources)
}

fn target_bounds(target: Target) -> Result<Bounds, String> {
    match target {
        Target::Monitor { handle, device } => monitor_info(handle as Handle)
            .filter(|info| info.device == device)
            .map(|info| info.monitor)
            .ok_or_else(|| "Màn hình đã ngắt kết nối. Hãy chọn lại nguồn.".into()),
        Target::Window { handle, pid, thread } => {
            let window = handle as Handle;
            let mut current_pid = 0;
            let current_thread = unsafe { GetWindowThreadProcessId(window, &mut current_pid) };
            if current_thread != thread || current_pid != pid {
                return Err("Cửa sổ đã đóng. Hãy chọn lại nguồn.".into());
            }
            if unsafe { IsIconic(window) } != 0 {
                return Err("Cửa sổ đã thu nhỏ. Mở lại cửa sổ rồi thử lại.".into());
            }
            if !visible(window) {
                return Err("Cửa sổ đã ẩn hoặc chuyển sang desktop khác.".into());
            }
            let mut bounds = Bounds::default();
            if unsafe { GetWindowRect(window, &mut bounds) } == 0 {
                return Err(api_error("Đọc kích thước cửa sổ"));
            }
            Ok(bounds)
        }
    }
}

struct ScreenDc(Handle);

impl ScreenDc {
    fn open() -> Result<Self, String> {
        let dc = unsafe { GetDC(null_mut()) };
        if dc.is_null() {
            return Err(api_error("Mở GDI desktop"));
        }
        Ok(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe { ReleaseDC(null_mut(), self.0) };
    }
}

struct Surface {
    dc: Handle,
    bitmap: Handle,
    previous: Handle,
    pixels: *mut u8,
    size: [u32; 2],
}

impl Surface {
    fn new(screen: &ScreenDc, size: [u32; 2]) -> Result<Self, String> {
        let mut surface = Self {
            dc: unsafe { CreateCompatibleDC(screen.0) },
            bitmap: null_mut(),
            previous: null_mut(),
            pixels: null_mut(),
            size,
        };
        if surface.dc.is_null() {
            return Err(api_error("Tạo bộ đệm GDI"));
        }
        let [width, height] = size;
        let info = BitmapInfo {
            size: 40,
            width: width as i32,
            height: -(height as i32), // Top-down BGRA.
            planes: 1,
            bit_count: 32,
            compression: 0, // BI_RGB
            image_size: 0,
            x_pixels_per_meter: 0,
            y_pixels_per_meter: 0,
            colors_used: 0,
            colors_important: 0,
            colors: [0; 1],
        };
        let mut bits = null_mut();
        surface.bitmap =
            unsafe { CreateDIBSection(screen.0, &info, 0, &mut bits, null_mut(), 0) };
        if surface.bitmap.is_null() || bits.is_null() {
            return Err(api_error("Cấp phát ảnh xem trước"));
        }
        surface.pixels = bits.cast();
        let previous = unsafe { SelectObject(surface.dc, surface.bitmap) };
        if previous.is_null() || previous as isize == -1 {
            return Err(api_error("Chọn bộ đệm GDI"));
        }
        surface.previous = previous;
        // PrintWindow may leave parts of the buffer untouched.
        unsafe { surface.pixels.write_bytes(0, (width * height * 4) as usize) };
        Ok(surface)
    }

    fn image(&self) -> ColorImage {
        let [width, height] = self.size.map(|axis| axis as usize);
        let scale = (1280.0 / width as f64).min(720.0 / height as f64).min(1.0);
        let preview_width = (width as f64 * scale).round().max(1.0) as usize;
        let preview_height = (height as f64 * scale).round().max(1.0) as usize;
        // GdiFlush has completed before reading the DIB and the DC stays on this worker.
        let bgra = self.bgra();
        let mut pixels = Vec::with_capacity(preview_width * preview_height);
        for y in 0..preview_height {
            let source_row = y * height / preview_height * width;
            for x in 0..preview_width {
                let offset = (source_row + x * width / preview_width) * 4;
                pixels.push(Color32::from_rgb(bgra[offset + 2], bgra[offset + 1], bgra[offset]));
            }
        }
        ColorImage::new([preview_width, preview_height], pixels)
    }

    fn bgra(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.pixels, (self.size[0] * self.size[1] * 4) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_null() {
                SelectObject(self.dc, self.previous);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
    }
}

pub fn snapshot(target: Target) -> Result<Option<Snapshot>, String> {
    snapshot_with_text(target, &[])
}

pub(crate) fn snapshot_with_text(target: Target,
    annotations: &[crate::effects::Annotation]) -> Result<Option<Snapshot>, String> {
    let _dpi = DpiContext::enter()?;
    let bounds = target_bounds(target)?;
    let size = bounds.size()?;
    let screen = ScreenDc::open()?;
    let surface = Surface::new(&screen, size)?;
    draw(target, bounds, &screen, &surface)?;
    if matches!(target, Target::Window { .. })
        && surface.bgra().chunks_exact(4).all(|pixel| pixel[..3] == [0, 0, 0]) {
        return Err("GDI chỉ trả khung đen cho cửa sổ. Nội dung có thể trống, được bảo vệ hoặc không hỗ trợ.".into());
    }
    render_text(surface.dc, size, [0, 0], annotations);
    let current = target_bounds(target)?;
    if current.size()? != size || matches!(target, Target::Monitor { .. }) && bounds != current {
        return Ok(None);
    }
    let image = surface.image();
    Ok(Some(Snapshot { size, image }))
}

fn draw(target: Target, bounds: Bounds, screen: &ScreenDc, surface: &Surface) -> Result<(), String> {
    const SRCCOPY_WITH_LAYERED_WINDOWS: u32 = 0x40cc_0020;
    const PW_RENDERFULLCONTENT: u32 = 2;
    let size = surface.size;
    match target {
        Target::Monitor { .. } => {
            let ok = unsafe {
                BitBlt(
                    surface.dc, 0, 0, size[0] as i32, size[1] as i32, screen.0,
                    bounds.left, bounds.top, SRCCOPY_WITH_LAYERED_WINDOWS,
                )
            };
            if ok == 0 {
                return Err(api_error("Đọc pixel màn hình bằng GDI"));
            }
        }
        Target::Window { handle, .. } => {
            // PrintWindow may leave parts of the existing DIB untouched.
            unsafe { surface.pixels.write_bytes(0, (size[0] * size[1] * 4) as usize) };
            if unsafe { PrintWindow(handle as Handle, surface.dc, PW_RENDERFULLCONTENT) } == 0 {
                return Err("GDI không lấy được hình cửa sổ. Ứng dụng có thể hạn chế thu hình.".into());
            }
        }
    }
    if unsafe { GdiFlush() } == 0 {
        return Err(api_error("Hoàn tất khung hình GDI"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct Selection {
    pub target: Target,
    pub region: Option<(Region, [u32; 2])>,
}

pub(crate) struct GdiCapture {
    selection: Selection,
    surface: Surface,
    screen: ScreenDc,
    output: [u32; 2],
    _dpi: DpiContext,
}

impl GdiCapture {
    pub(crate) fn open(selection: Selection) -> Result<Self, String> {
        let dpi = DpiContext::enter()?;
        let size = selected_bounds(selection, target_bounds(selection.target)?)?.size()?;
        let output = fit_even(size, [1920, 1080]).map(|length| length.max(16));
        let screen = ScreenDc::open()?;
        let surface = Surface::new(&screen, size)?;
        Ok(Self { selection, surface, screen, output, _dpi: dpi })
    }

    pub(crate) fn size(&self) -> [u32; 2] {
        self.output
    }

    pub(crate) fn pointer(&self) -> Option<[i32; 2]> {
        let bounds = selected_bounds(self.selection, target_bounds(self.selection.target).ok()?).ok()?;
        let mut point = Point::default();
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        (point.x >= bounds.left && point.x < bounds.right
            && point.y >= bounds.top && point.y < bounds.bottom)
            .then_some([point.x - bounds.left, point.y - bounds.top])
    }

    pub(crate) fn frame(&mut self, annotations: &[crate::effects::Annotation],
        show_cursor: bool) -> Result<Option<(&[u8], [u32; 2])>, String> {
        let target = self.selection.target;
        let bounds = selected_bounds(self.selection, target_bounds(target)?)?;
        let size = bounds.size()?;
        if size != self.surface.size {
            self.surface = Surface::new(&self.screen, size)?;
        }
        draw(target, bounds, &self.screen, &self.surface)?;
        if show_cursor {
            self.draw_cursor(bounds);
        }
        let full = target_bounds(target)?.size()?;
        let offset = self.selection.region.map_or([0, 0], |(region, _)| [region.left, region.top]);
        render_text(self.surface.dc, full, offset, annotations);
        let current = selected_bounds(self.selection, target_bounds(target)?)?;
        if current.size()? != size || matches!(target, Target::Monitor { .. }) && current != bounds {
            return Ok(None);
        }
        Ok(Some((self.surface.bgra(), size)))
    }

    fn draw_cursor(&self, bounds: Bounds) {
        let mut cursor = CursorInfo {
            size: size_of::<CursorInfo>() as u32,
            flags: 0, cursor: null_mut(), position: Point::default(),
        };
        if unsafe { GetCursorInfo(&mut cursor) } == 0 || cursor.flags & 1 == 0
            || cursor.position.x < bounds.left || cursor.position.x >= bounds.right
            || cursor.position.y < bounds.top || cursor.position.y >= bounds.bottom {
            return;
        }
        let mut icon = IconInfo {
            is_icon: 0, hotspot_x: 0, hotspot_y: 0, mask: null_mut(), color: null_mut(),
        };
        if unsafe { GetIconInfo(cursor.cursor, &mut icon) } != 0 {
            unsafe {
                DrawIconEx(self.surface.dc,
                    cursor.position.x - bounds.left - icon.hotspot_x as i32,
                    cursor.position.y - bounds.top - icon.hotspot_y as i32,
                    cursor.cursor, 0, 0, 0, null_mut(), 3);
                if !icon.mask.is_null() { DeleteObject(icon.mask); }
                if !icon.color.is_null() { DeleteObject(icon.color); }
                GdiFlush();
            }
        }
    }
}

fn render_text(dc: Handle, full: [u32; 2], offset: [u32; 2],
    annotations: &[crate::effects::Annotation]) {
    if !annotations.iter().any(|annotation| annotation.tool == crate::effects::Tool::Text) {
        return;
    }
    unsafe {
        SetBkMode(dc, 1);
        SetTextColor(dc, 0x002626dc);
    }
    for annotation in annotations.iter().filter(|annotation| annotation.tool == crate::effects::Tool::Text) {
        if let Some(point) = annotation.points.first() {
            let [x, y] = crate::effects::local_point(*point, full, offset);
            let text: Vec<u16> = annotation.text.encode_utf16().take(120).collect();
            if !text.is_empty() {
                unsafe { TextOutW(dc, x, y, text.as_ptr(), text.len() as i32) };
            }
        }
    }
    unsafe { GdiFlush() };
}

pub(crate) fn key_down(key: i32) -> bool {
    unsafe { GetAsyncKeyState(key) as u16 & 0x8000 != 0 }
}

pub(crate) fn mouse_press_state() -> (bool, bool) {
    let state = unsafe { GetAsyncKeyState(0x01) } as u16;
    (state & 0x8000 != 0, state & 1 != 0)
}

fn selected_bounds(selection: Selection, bounds: Bounds) -> Result<Bounds, String> {
    let Some((region, original)) = selection.region else { return Ok(bounds) };
    if !matches!(selection.target, Target::Monitor { .. }) || original != bounds.size()?
        || region.left >= region.right || region.top >= region.bottom
        || region.right > original[0] || region.bottom > original[1]
    {
        return Err("Vùng chọn không còn hợp lệ với màn hình. Hãy chọn lại vùng.".into());
    }
    Ok(Bounds {
        left: bounds.left + region.left as i32, top: bounds.top + region.top as i32,
        right: bounds.left + region.right as i32, bottom: bounds.top + region.bottom as i32,
    })
}

fn fit_even(size: [u32; 2], limit: [u32; 2]) -> [u32; 2] {
    let scale = (f64::from(limit[0]) / f64::from(size[0]))
        .min(f64::from(limit[1]) / f64::from(size[1])).min(1.0);
    size.map(|axis| ((f64::from(axis) * scale / 2.0).round() as u32 * 2).max(2))
}

pub(crate) fn nv12(bgra: &[u8], size: [u32; 2], output: [u32; 2]) -> Vec<u8> {
    let [width, height] = output.map(|axis| axis as usize);
    let [src_width, src_height] = size.map(|axis| axis as usize);
    let [draw_width, draw_height] = fit_even(size, output).map(|axis| axis as usize);
    // Align bars to the 2x2 chroma sampling grid.
    let left = ((width - draw_width) / 2) & !1;
    let top = ((height - draw_height) / 2) & !1;
    let mut picture = vec![128; width * height * 3 / 2];
    let (luma, chroma) = picture.split_at_mut(width * height);
    luma.fill(16);
    for y in (0..draw_height).step_by(2) {
        let uv_row = (top + y) / 2 * width;
        for x in (0..draw_width).step_by(2) {
            let (mut u, mut v) = (0, 0);
            for dy in 0..2 {
                let source_row = ((y + dy) * src_height / draw_height) * src_width;
                let output_row = (top + y + dy) * width;
                for dx in 0..2 {
                    let pixel = (source_row + (x + dx) * src_width / draw_width) * 4;
                    let (b, g, r) = (i32::from(bgra[pixel]), i32::from(bgra[pixel + 1]), i32::from(bgra[pixel + 2]));
                    luma[output_row + left + x + dx] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                    u += -38 * r - 74 * g + 112 * b;
                    v += 112 * r - 94 * g - 18 * b;
                }
            }
            chroma[uv_row + left + x] = (((u + 512) >> 10) + 128) as u8;
            chroma[uv_row + left + x + 1] = (((v + 512) >> 10) + 128) as u8;
        }
    }
    picture
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    #[test]
    #[ignore = "reads one frame from the user's primary monitor; never saves the image"]
    fn primary_monitor_preview_smoke_test() {
        let monitors = monitors().unwrap();
        let source = monitors.iter().find(|source| source.label.contains("Chính"))
            .or_else(|| monitors.first()).expect("Không tìm thấy màn hình");
        let start = std::time::Instant::now();
        let frame = snapshot(source.target).unwrap().expect("Kích thước đổi trong lúc thử");
        println!("Khung xem trước GDI: {}x{}, {} ms; ảnh chỉ ở bộ nhớ",
            frame.size[0], frame.size[1], start.elapsed().as_millis());
    }

    #[test]
    fn crop_preserves_signed_monitor_origin_and_rejects_a_changed_display_mode() {
        let target = Target::Monitor { handle: 0, device: [0; 32] };
        let region = Region { left: 30, top: 20, right: 100, bottom: 80 };
        let selection = Selection { target, region: Some((region, [200, 100])) };
        let monitor = Bounds { left: -200, top: -20, right: 0, bottom: 80 };
        let cropped = selected_bounds(selection, monitor).unwrap();
        assert_eq!([cropped.left, cropped.top, cropped.right, cropped.bottom], [-170, 0, -100, 60]);
        assert!(selected_bounds(selection, Bounds { bottom: 50, ..monitor }).is_err());
        assert!(selected_bounds(Selection {
            region: Some((Region { right: 201, ..region }, [200, 100])), ..selection
        }, monitor).is_err());
    }

    #[test]
    fn nv12_uses_raw_pixels_and_even_letterbox() {
        assert_eq!(fit_even([3840, 2160], [1920, 1080]), [1920, 1080]);
        assert_eq!(fit_even([1080, 1920], [1920, 1080]), [608, 1080]);
        let red = [0, 0, 255, 0].repeat(8);
        let picture = nv12(&red, [4, 2], [4, 6]);
        assert_eq!(&picture[..8], &[16; 8]);
        assert_eq!(&picture[8..16], &[82; 8]);
        assert_eq!(&picture[16..24], &[16; 8]);
        assert_eq!(&picture[24..], &[128, 128, 128, 128, 90, 240, 90, 240, 128, 128, 128, 128]);
    }
}
