//! CPU compositing for the recording path. Input and output are top-down BGRA.
use eframe::egui::{Color32, ColorImage};
use crate::media_foundation::webcam::CameraFrame;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tool {
    Cursor,
    Pen,
    Arrow,
    Box,
    Text,
}

#[derive(Clone)]
pub(crate) struct Annotation {
    pub tool: Tool,
    pub points: Vec<[f32; 2]>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CameraShape {
    Circle,
    #[default]
    RoundedSquare,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CameraCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

pub(crate) fn local_point(point: [f32; 2], full: [u32; 2],
    offset: [u32; 2]) -> [i32; 2] {
    [(point[0] * full[0] as f32).round() as i32 - offset[0] as i32,
     (point[1] * full[1] as f32).round() as i32 - offset[1] as i32]
}

pub(crate) fn draw_annotations(bgra: &mut [u8], size: [u32; 2], full: [u32; 2],
    offset: [u32; 2], annotations: &[Annotation]) {
    for annotation in annotations {
        let points = annotation.points.iter().map(|point| local_point(*point, full, offset))
            .collect::<Vec<_>>();
        match annotation.tool {
            Tool::Pen => {
                for pair in points.windows(2) {
                    line(bgra, size, pair[0], pair[1]);
                }
            }
            Tool::Arrow if points.len() >= 2 => {
                let (start, end) = (points[0], *points.last().unwrap());
                line(bgra, size, start, end);
                let dx = (end[0] - start[0]) as f32;
                let dy = (end[1] - start[1]) as f32;
                let length = (dx * dx + dy * dy).sqrt().max(1.0);
                let (ux, uy) = (dx / length, dy / length);
                for side in [-1.0_f32, 1.0] {
                    line(bgra, size, end, [
                        end[0] - (ux * 14.0 + side * uy * 7.0) as i32,
                        end[1] - (uy * 14.0 - side * ux * 7.0) as i32,
                    ]);
                }
            }
            Tool::Box if points.len() >= 2 => {
                let (a, b) = (points[0], *points.last().unwrap());
                for (start, end) in [
                    ([a[0], a[1]], [b[0], a[1]]),
                    ([b[0], a[1]], [b[0], b[1]]),
                    ([b[0], b[1]], [a[0], b[1]]),
                    ([a[0], b[1]], [a[0], a[1]]),
                ] {
                    line(bgra, size, start, end);
                }
            }
            _ => {}
        }
    }
}

fn line(bgra: &mut [u8], size: [u32; 2], start: [i32; 2], end: [i32; 2]) {
    let (mut x, mut y) = (start[0], start[1]);
    let dx = (end[0] - x).abs();
    let dy = -(end[1] - y).abs();
    let sx = if x < end[0] { 1 } else { -1 };
    let sy = if y < end[1] { 1 } else { -1 };
    let mut error = dx + dy;
    // Clip the work as well as the pixels if endpoints are outside the source.
    let max_steps = (size[0] + size[1]) as usize * 3;
    for _ in 0..max_steps {
        for by in -1..=1 {
            for bx in -1..=1 {
                let px = x + bx;
                let py = y + by;
                if px >= 0 && py >= 0 && px < size[0] as i32 && py < size[1] as i32 {
                    let index = (py as usize * size[0] as usize + px as usize) * 4;
                    bgra[index..index + 4].copy_from_slice(&[38, 38, 220, 255]);
                }
            }
        }
        if x == end[0] && y == end[1] { break; }
        let twice = 2 * error;
        if twice >= dy { error += dy; x += sx; }
        if twice <= dx { error += dx; y += sy; }
    }
}

pub(crate) fn zoomed(source: &[u8], size: [u32; 2], focus: [i32; 2], factor: f32) -> Vec<u8> {
    let [width, height] = size.map(|axis| axis as usize);
    if factor <= 1.0 || width == 0 || height == 0 {
        return source.to_vec();
    }
    let crop_width = width as f32 / factor.clamp(1.0, 2.0);
    let crop_height = height as f32 / factor.clamp(1.0, 2.0);
    let left = (focus[0] as f32 - crop_width / 2.0).clamp(0.0, width as f32 - crop_width);
    let top = (focus[1] as f32 - crop_height / 2.0).clamp(0.0, height as f32 - crop_height);
    let mut output = vec![0; source.len()];
    for y in 0..height {
        let sy = (top + y as f32 * crop_height / height as f32) as usize;
        for x in 0..width {
            let sx = (left + x as f32 * crop_width / width as f32) as usize;
            let from = (sy * width + sx) * 4;
            let to = (y * width + x) * 4;
            output[to..to + 4].copy_from_slice(&source[from..from + 4]);
        }
    }
    output
}

/// Brief zoom badge composited into the same BGRA frame used by preview and MP4.
pub(crate) fn zoom_badge(pixels: &mut [u8], size: [u32; 2], zoom_on: bool, age: u32, fps: u32) {
    if age >= fps || size[0] < 88 || size[1] < 48 { return; }
    let width = size[0] as usize;
    let left = 12usize;
    let top = 12usize;
    for y in 0..28usize {
        for x in 0..64usize {
            let index = ((top + y) * width + left + x) * 4;
            let edge = x < 2 || y < 2 || x >= 62 || y >= 26;
            let color: [u8; 3] = if edge { [211, 253, 159] } else { [24, 24, 24] };
            for channel in 0..3 {
                pixels[index + channel] = ((u16::from(pixels[index + channel])
                    + u16::from(color[channel])) / 2) as u8;
            }
        }
    }
    let digit = if zoom_on {
        [0b111, 0b001, 0b001, 0b111, 0b100, 0b100, 0b111]
    } else {
        [0b010, 0b110, 0b010, 0b010, 0b010, 0b010, 0b111]
    };
    let times = [0b000, 0b101, 0b010, 0b010, 0b101, 0b000, 0b000];
    for (glyph, start_x) in [(digit, 27usize), (times, 37usize)] {
        for (row, bits) in glyph.into_iter().enumerate() {
            for column in 0..3usize {
                if bits & (1 << (2 - column)) == 0 { continue; }
                for dy in 0..2usize {
                    for dx in 0..2usize {
                        let index = ((top + 7 + row * 2 + dy) * width + left + start_x + column * 2 + dx) * 4;
                        pixels[index..index + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                }
            }
        }
    }
}

pub(crate) fn click_ring(pixels: &mut [u8], size: [u32; 2], focus: [i32; 2], age_frames: u32) {
    const DURATION: u32 = 15;
    if age_frames >= DURATION {
        return;
    }
    let radius = 10 + age_frames as i32;
    let inner = (radius - 2).pow(2);
    let outer = (radius + 2).pow(2);
    let [width, height] = size.map(|axis| axis as i32);
    for y in (focus[1] - radius - 2).max(0)..=(focus[1] + radius + 2).min(height - 1) {
        for x in (focus[0] - radius - 2).max(0)..=(focus[0] + radius + 2).min(width - 1) {
            let dist = (x - focus[0]).pow(2) + (y - focus[1]).pow(2);
            if (inner..=outer).contains(&dist) {
                let index = (y as usize * width as usize + x as usize) * 4;
                let alpha = (DURATION - age_frames) as u16 * 12;
                for (channel, color) in [38u8, 38, 220].into_iter().enumerate() {
                    pixels[index + channel] = ((u16::from(pixels[index + channel]) * (255 - alpha)
                        + u16::from(color) * alpha) / 255) as u8;
                }
            }
        }
    }
}

pub(crate) fn color_image(bgra: &[u8], size: [u32; 2]) -> ColorImage {
    let pixels = bgra.chunks_exact(4)
        .map(|pixel| Color32::from_rgb(pixel[2], pixel[1], pixel[0])).collect();
    ColorImage::new(size.map(|axis| axis as usize), pixels)
}

pub(crate) fn webcam_preview(image: ColorImage, webcam: &CameraFrame,
    shape: CameraShape, corner: CameraCorner) -> ColorImage {
    let size = [image.size[0] as u32, image.size[1] as u32];
    let mut bgra = image.pixels.iter()
        .flat_map(|color| [color.b(), color.g(), color.r(), 255]).collect::<Vec<_>>();
    webcam_pip(&mut bgra, size, webcam, shape, corner);
    color_image(&bgra, size)
}

pub(crate) fn webcam_pip(picture: &mut [u8], size: [u32; 2], webcam: &CameraFrame,
    shape: CameraShape, corner: CameraCorner) {
    let [width, height] = size.map(|axis| axis as usize);
    let [camera_width, camera_height] = webcam.size.map(|axis| axis as usize);
    if width < 120 || height < 120 || camera_width == 0 || camera_height == 0
        || webcam.bgra.len() < camera_width * camera_height * 4 {
        return;
    }
    let side = (width.min(height) / 4).clamp(64, 260);
    let margin = (width.min(height) / 36).max(8);
    let left = match corner {
        CameraCorner::TopLeft | CameraCorner::BottomLeft => margin,
        CameraCorner::TopRight | CameraCorner::BottomRight => width.saturating_sub(side + margin),
    };
    let top = match corner {
        CameraCorner::TopLeft | CameraCorner::TopRight => margin,
        CameraCorner::BottomLeft | CameraCorner::BottomRight => height.saturating_sub(side + margin),
    };
    let crop = camera_width.min(camera_height);
    let crop_x = (camera_width - crop) / 2;
    let crop_y = (camera_height - crop) / 2;
    for y in 0..side {
        for x in 0..side {
            let half = side as f32 / 2.0;
            let px = (x as f32 + 0.5 - half).abs();
            let py = (y as f32 + 0.5 - half).abs();
            let distance = match shape {
                CameraShape::Circle => px.hypot(py) - (half - 0.5),
                CameraShape::RoundedSquare => {
                    let radius = (side as f32 / 8.0).clamp(8.0, 32.0);
                    let dx = px - (half - radius - 0.5);
                    let dy = py - (half - radius - 0.5);
                    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
                }
            };
            let coverage = (0.5 - distance).clamp(0.0, 1.0);
            if coverage == 0.0 { continue; }
            let to = ((top + y) * width + left + x) * 4;
            let sx = crop_x + x * crop / side;
            let sy = crop_y + y * crop / side;
            let from = (sy * camera_width + sx) * 4;
            let border = (distance + 2.5).clamp(0.0, 1.0);
            for channel in 0..3 {
                let camera = webcam.bgra[from + channel] as f32;
                let overlay = camera * (1.0 - border) + 255.0 * border;
                picture[to + channel] = (picture[to + channel] as f32 * (1.0 - coverage)
                    + overlay * coverage).round() as u8;
            }
            picture[to + 3] = 255;
        }
    }
}

/// A short click at -18 dBFS, tapered to zero. The frame offset follows the recording clock.
pub(crate) fn click_pcm(mix: &mut [i32], first_sample: i64, click_sample: i64, volume: f32) {
    let frames = mix.len() / 2;
    for index in 0..frames {
        let offset = first_sample + index as i64 - click_sample;
        if !(0..960).contains(&offset) { continue; }
        let envelope = (1.0 - offset as f32 / 960.0).powi(2);
        let wave = (offset as f32 * std::f32::consts::TAU * 940.0 / 48_000.0).sin();
        let sample = (wave * envelope * volume * 4096.0) as i32;
        mix[index * 2] += sample;
        mix[index * 2 + 1] += sample;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_clamps_focus_and_keeps_dimensions() {
        let pixels = (0..16u8).flat_map(|index| [index, 0, 0, 255]).collect::<Vec<_>>();
        let result = zoomed(&pixels, [4, 4], [99, -10], 2.0);
        assert_eq!(result.len(), pixels.len());
        assert_eq!(result[0], 2);
        assert_eq!(result[(3 * 4 + 3) * 4], 7);
    }

    #[test]
    fn zoom_transition_and_badge_keep_frame_size_and_expire() {
        let pixels = (0..64u8).flat_map(|index| [index, 0, 0, 255]).collect::<Vec<_>>();
        assert_eq!(zoomed(&pixels, [8, 8], [4, 4], 1.0), pixels);
        let transition = zoomed(&pixels, [8, 8], [4, 4], 1.5);
        assert_eq!(transition.len(), pixels.len());
        assert_ne!(transition, pixels);
        assert_ne!(transition, zoomed(&pixels, [8, 8], [4, 4], 2.0));
        let mut frame = vec![10; 100 * 60 * 4];
        let original = frame.clone();
        zoom_badge(&mut frame, [100, 60], true, 0, 30);
        assert_ne!(frame, original);
        zoom_badge(&mut frame, [100, 60], false, 30, 30);
        let mut expired = original.clone();
        zoom_badge(&mut expired, [100, 60], false, 30, 30);
        assert_eq!(expired, original);
    }
    #[test]
    fn click_is_short_bounded_and_stereo() {
        let mut mix = vec![0; 1600 * 2];
        click_pcm(&mut mix, 0, 400, 1.0);
        assert_eq!(&mix[..800], &[0; 800]);
        assert!(mix[800..].iter().any(|sample| *sample != 0));
        assert_eq!(mix[802], mix[803]);
        assert_eq!(mix[3000], 0);
        let mut first = vec![0; 800 * 2];
        let mut second = vec![0; 800 * 2];
        click_pcm(&mut first, 0, 790, 1.0);
        click_pcm(&mut second, 800, 790, 1.0);
        assert!(first.iter().any(|sample| *sample != 0));
        assert!(second.iter().any(|sample| *sample != 0));
    }

    #[test]
    fn rectangle_uses_region_offset() {
        let mut image = vec![0; 8 * 8 * 4];
        let annotation = Annotation {
            tool: Tool::Box, points: vec![[0.25, 0.25], [0.5, 0.5]], text: String::new(),
        };
        draw_annotations(&mut image, [8, 8], [16, 16], [4, 4], &[annotation]);
        assert_eq!(&image[0..4], &[38, 38, 220, 255]);
    }

    #[test]
    fn webcam_overlay_stays_inside_picture() {
        let mut screen = vec![0; 160 * 120 * 4];
        let camera = CameraFrame { size: [2, 2], bgra: vec![80; 16] };
        webcam_pip(&mut screen, [160, 120], &camera, CameraShape::RoundedSquare,
            CameraCorner::BottomRight);
        assert_eq!(&screen[0..4], &[0; 4]);
        assert!(screen.iter().any(|pixel| *pixel == 80));
    }

    #[test]
    fn camera_shapes_keep_background_outside_and_white_border_inside() {
        let camera = CameraFrame { size: [2, 2], bgra: vec![80; 16] };
        let size = [160, 160];
        let side = 64usize;
        let left = 160 - side - 8;
        let top = left;
        let pixel = |screen: &[u8], x: usize, y: usize| -> [u8; 4] {
            let offset = ((top + y) * 160 + left + x) * 4;
            screen[offset..offset + 4].try_into().unwrap()
        };
        for shape in [CameraShape::Circle, CameraShape::RoundedSquare] {
            let mut screen = vec![20; 160 * 160 * 4];
            webcam_pip(&mut screen, size, &camera, shape, CameraCorner::BottomRight);
            assert_eq!(pixel(&screen, 0, 0), [20; 4]);
            assert_eq!(pixel(&screen, 32, 32), [80, 80, 80, 255]);
            assert!(pixel(&screen, 32, 1)[0] > 240);
            assert!(pixel(&screen, 1, 32)[0] > 240);
        }
        let mut circle = vec![20; 160 * 160 * 4];
        webcam_pip(&mut circle, size, &camera, CameraShape::Circle, CameraCorner::BottomRight);
        assert_eq!(pixel(&circle, 8, 8), [20; 4]);
        let mut square = vec![20; 160 * 160 * 4];
        webcam_pip(&mut square, size, &camera, CameraShape::RoundedSquare, CameraCorner::BottomRight);
        assert_ne!(pixel(&square, 8, 8), [20; 4]);
    }

    #[test]
    fn webcam_preview_uses_scaled_texture_dimensions_not_source_dimensions() {
        let image_size = [1280, 720];
        let base = ColorImage::new(image_size.map(|axis| axis as usize),
            vec![Color32::BLACK; image_size[0] as usize * image_size[1] as usize]);
        let camera = CameraFrame {
            size: [4, 2],
            bgra: [80, 100, 120, 255].repeat(8),
        };
        let output = webcam_preview(base, &camera, CameraShape::RoundedSquare,
            CameraCorner::BottomRight);
        assert_eq!(output.size, image_size.map(|axis| axis as usize));
        assert_eq!(output.pixels.len(), image_size[0] as usize * image_size[1] as usize);
        assert!(output.pixels.iter().any(|pixel| *pixel != Color32::BLACK));
    }

    #[test]
    fn webcam_overlay_moves_to_each_selected_corner() {
        let camera = CameraFrame { size: [2, 2], bgra: vec![80; 16] };
        let size = [160, 160];
        let side = 64usize;
        let margin = 8usize;
        let corners = [
            (CameraCorner::TopLeft, margin, margin),
            (CameraCorner::TopRight, 160 - side - margin, margin),
            (CameraCorner::BottomLeft, margin, 160 - side - margin),
            (CameraCorner::BottomRight, 160 - side - margin, 160 - side - margin),
        ];
        for (corner, left, top) in corners {
            let mut screen = vec![0; 160 * 160 * 4];
            webcam_pip(&mut screen, size, &camera, CameraShape::RoundedSquare, corner);
            let center = ((top + side / 2) * 160 + left + side / 2) * 4;
            assert_eq!(&screen[center..center + 3], &[80; 3]);
            let opposite_x = if left == margin { 160 - margin - 1 } else { margin };
            let opposite_y = if top == margin { 160 - margin - 1 } else { margin };
            let opposite = (opposite_y * 160 + opposite_x) * 4;
            assert_eq!(&screen[opposite..opposite + 3], &[0; 3]);
        }
    }
}
