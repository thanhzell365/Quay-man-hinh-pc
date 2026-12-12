use eframe::egui::{Pos2, Rect, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

pub fn fit_preview(bounds: Rect, size: [u32; 2]) -> Rect {
    let source = vec2(size[0] as f32, size[1] as f32);
    let scale = (bounds.width() / source.x).min(bounds.height() / source.y);
    Rect::from_center_size(bounds.center(), source * scale)
}

pub fn normalized_point(preview: Rect, point: Pos2) -> [f64; 2] {
    let normalized = |value: f32, min: f32, max: f32| {
        ((f64::from(value) - f64::from(min)) / (f64::from(max) - f64::from(min))).clamp(0.0, 1.0)
    };
    [
        normalized(point.x, preview.left(), preview.right()),
        normalized(point.y, preview.top(), preview.bottom()),
    ]
}

impl Region {
    pub fn from_drag(start: [f64; 2], end: [f64; 2], size: [u32; 2]) -> Option<Self> {
        let [x1, y1] = start;
        let [x2, y2] = end;
        if x1 == x2 || y1 == y2 {
            return None;
        }

        // The right and bottom edges are exclusive in source pixels.
        let width = f64::from(size[0]);
        let height = f64::from(size[1]);
        Some(Self {
            left: (x1.min(x2) * width).floor() as u32,
            top: (y1.min(y2) * height).floor() as u32,
            right: (x1.max(x2) * width).ceil() as u32,
            bottom: (y1.max(y2) * height).ceil() as u32,
        })
    }

    pub fn in_preview(self, preview: Rect, size: [u32; 2]) -> Rect {
        Rect::from_min_max(
            preview.min
                + vec2(self.left as f32 / size[0] as f32, self.top as f32 / size[1] as f32)
                    * preview.size(),
            preview.min
                + vec2(self.right as f32 / size[0] as f32, self.bottom as f32 / size[1] as f32)
                    * preview.size(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn drag(bounds: Rect, start: Pos2, end: Pos2, size: [u32; 2]) -> Option<Region> {
        let preview = fit_preview(bounds, size);
        Region::from_drag(
            normalized_point(preview, start),
            normalized_point(preview, end),
            size,
        )
    }

    #[test]
    fn reverse_drag_clamps_to_letterboxed_landscape() {
        let bounds = Rect::from_min_size(pos2(100.0, 200.0), vec2(400.0, 400.0));
        let size = [1920, 1080];
        let preview = fit_preview(bounds, size);
        assert_eq!(preview.size(), vec2(400.0, 225.0));
        let start = pos2(520.0, 590.0);
        let end = pos2(200.0, 225.0);
        let expected = Some(Region { left: 480, top: 0, right: 1920, bottom: 1080 });
        assert_eq!(drag(bounds, start, end, size), expected);
        assert_eq!(drag(bounds, end, start, size), expected);
    }

    #[test]
    fn portrait_and_scaled_preview_use_source_pixels() {
        let size = [1080, 1920];
        let bounds = Rect::from_min_size(pos2(-400.0, 0.0), vec2(800.0, 600.0));
        let preview = fit_preview(bounds, size);
        assert_eq!(preview.size(), vec2(337.5, 600.0));
        let selected = drag(bounds, pos2(-300.0, 150.0), pos2(0.0, 450.0), size).unwrap();
        assert_eq!(selected, Region { left: 0, top: 480, right: 540, bottom: 1440 });
        assert_eq!(selected.in_preview(preview, size).max, pos2(0.0, 450.0));
    }

    #[test]
    fn drag_outside_same_edge_and_zero_width_have_no_region() {
        let bounds = Rect::from_min_max(Pos2::ZERO, pos2(400.0, 400.0));
        assert_eq!(drag(bounds, pos2(10.0, 30.0), pos2(70.0, 80.0), [1920, 1080]), None);
        assert_eq!(drag(bounds, pos2(30.0, 150.0), pos2(30.0, 250.0), [1920, 1080]), None);
    }

    #[test]
    fn small_drag_rounds_out_to_pixel_edges() {
        assert_eq!(
            Region::from_drag([0.11, 0.21], [0.12, 0.22], [10, 10]),
            Some(Region { left: 1, top: 2, right: 2, bottom: 3 }),
        );
    }

    #[test]
    fn exact_pixel_boundary_does_not_include_next_pixel() {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 337.5));
        let selected = drag(bounds, Pos2::ZERO, pos2(60.0, 33.75), [1920, 1080]).unwrap();
        assert_eq!(selected, Region { left: 0, top: 0, right: 192, bottom: 108 });
    }
}
