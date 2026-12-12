use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::ColorImage;

use crate::capture::{self, Selection};
use crate::effects::{self, Annotation, CameraCorner, CameraShape};
use crate::media_foundation::webcam::CameraFrame;

pub(super) fn start(selection: Selection, folder: PathBuf,
    annotations: Vec<Annotation>, webcam: Option<CameraFrame>, camera_shape: CameraShape,
    camera_corner: CameraCorner)
    -> io::Result<Receiver<Result<PathBuf, String>>> {
    let (send, receive) = sync_channel(1);
    thread::Builder::new().name("studio-screenshot".into()).spawn(move || {
        let result = (|| {
            let frame = capture::snapshot_with_text(selection.target, &annotations)?
                .ok_or("Nguồn đang đổi kích thước; hãy thử chụp lại.")?;
            let region = selection.region.map(|(region, size)| {
                if size == frame.size {
                    Ok(region)
                } else {
                    Err("Nguồn đã đổi kích thước; hãy chọn lại vùng.")
                }
            }).transpose()?;
            let (offset, size, mut pixels) = if let Some(region) = region {
                let width = region.right - region.left;
                let height = region.bottom - region.top;
                let mut cropped = Vec::with_capacity((width * height * 4) as usize);
                for y in region.top..region.bottom {
                    for x in region.left..region.right {
                        let color = frame.image.pixels[(y * frame.size[0] + x) as usize];
                        cropped.extend_from_slice(&[color.b(), color.g(), color.r(), 255]);
                    }
                }
                ([region.left, region.top], [width, height], cropped)
            } else {
                ([0, 0], frame.size, frame.image.pixels.iter().flat_map(|color|
                    [color.b(), color.g(), color.r(), 255]).collect())
            };
            effects::draw_annotations(&mut pixels, size, frame.size, offset, &annotations);
            if let Some(camera) = webcam {
                effects::webcam_pip(&mut pixels, size, &camera, camera_shape, camera_corner);
            }
            let image = effects::color_image(&pixels, size);
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)
                .map_err(|error| error.to_string())?.as_millis();
            for index in 0..100 {
                let path = folder.join(format!("anh-chup-{stamp}-{index:02}.bmp"));
                match OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(mut file) => {
                        if let Err(error) = write_bmp(&mut file, &image, None) {
                            // Leave the partial file in place rather than silently deleting user data.
                            return Err(format!("Ảnh chưa ghi xong ở {}: {error}", path.display()));
                        }
                        file.sync_all().map_err(|error| error.to_string())?;
                        return Ok(path);
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error.to_string()),
                }
            }
            Err("Không tìm được tên ảnh mới trong thư mục lưu.".into())
        })();
        let _ = send.send(result);
    })?;
    Ok(receive)
}

fn write_bmp(file: &mut File, image: &ColorImage, region: Option<crate::region::Region>) -> io::Result<()> {
    let [source_width, source_height] = image.size;
    let (left, top, right, bottom) = region.map_or(
        (0, 0, source_width, source_height),
        |r| (r.left as usize, r.top as usize, r.right as usize, r.bottom as usize),
    );
    if left >= right || top >= bottom || right > source_width || bottom > source_height {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Vùng ảnh không hợp lệ"));
    }
    let width = right - left;
    let height = bottom - top;
    let pixels = width.checked_mul(height).and_then(|v| v.checked_mul(4))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Ảnh quá lớn"))?;
    let total = 54usize.checked_add(pixels).and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Ảnh quá lớn"))?;
    let mut header = [0u8; 54];
    header[0..2].copy_from_slice(b"BM");
    header[2..6].copy_from_slice(&total.to_le_bytes());
    header[10..14].copy_from_slice(&54u32.to_le_bytes());
    header[14..18].copy_from_slice(&40u32.to_le_bytes());
    header[18..22].copy_from_slice(&(width as u32).to_le_bytes());
    header[22..26].copy_from_slice(&(height as u32).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&32u16.to_le_bytes());
    header[34..38].copy_from_slice(&(pixels as u32).to_le_bytes());
    file.write_all(&header)?;
    for y in (top..bottom).rev() {
        for x in left..right {
            let pixel = image.pixels[y * source_width + x];
            file.write_all(&[pixel.b(), pixel.g(), pixel.r(), 255])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;
    use crate::region::Region;

    #[test]
    fn bitmap_header_and_crop_keep_expected_pixel() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("studio-bmp-test-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("crop.bmp");
        let image = ColorImage::new([2, 2], vec![
            Color32::RED, Color32::GREEN, Color32::BLUE, Color32::WHITE,
        ]);
        write_bmp(&mut File::create(&path).unwrap(), &image,
            Some(Region { left: 1, top: 0, right: 2, bottom: 1 })).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..2], b"BM");
        assert_eq!(u32::from_le_bytes(bytes[18..22].try_into().unwrap()), 1);
        assert_eq!(&bytes[54..58], &[0, 255, 0, 255]);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
