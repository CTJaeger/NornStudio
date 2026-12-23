//! Clipboard image capture (Phase 1g).
//!
//! Screenshots and copied pictures enter a chat turn through one command:
//! `clipboard_read_image` grabs the system clipboard's image (the clipboard
//! hands us raw RGBA), downscales it to at most 1024 px on the longest edge and
//! JPEG-encodes it HERE — on the blocking thread — so the webview never decodes
//! or re-encodes a full-resolution capture on the main thread. The frontend
//! base64-encodes the result for the wire; Rust never sees the base64, and the
//! payload is never logged.
//!
//! Only IMAGE capture lives here. Text pastes stay in the webview (a plain
//! paste event), and the file dialog / drag-drop paths carry their own bytes
//! — this module exists because the webview cannot read the clipboard's
//! image selection on its own.

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{FilterType, resize};
use tauri::ipc::Response;

/// Pixel cap for a clipboard image: 8K (7680x4320) covers every legitimate
/// screen capture; beyond it the paste is refused instead of allocating the
/// ~130 MB RGBA buffer an 8K+ image would need.
const MAX_CLIPBOARD_PIXELS: u64 = 7680 * 4320;

/// Longest-edge cap for the captured image, in pixels. Matches the frontend's
/// downscale ceiling so a clipboard capture and a pasted file end up at the
/// same resolution; also keeps the bridge payload small (a 1024 px JPEG is a
/// few hundred KB, a 4K PNG several MB).
const MAX_CLIPBOARD_EDGE: u32 = 1024;

/// JPEG quality for the capture. Matches the frontend canvas downscale (0.82)
/// so both paths produce comparable files.
const JPEG_QUALITY: u8 = 82;

/// Reads the system clipboard's image and returns it as a downscaled JPEG.
///
/// Fails with a clear message when the clipboard holds no image, when the
/// platform clipboard is unreadable, or when the image exceeds the pixel cap.
/// The bytes cross the bridge as an `ipc::Response` (an ArrayBuffer), never
/// as a giant JSON array, and are never logged.
#[tauri::command]
pub async fn clipboard_read_image() -> Result<Response, String> {
    tokio::task::spawn_blocking(read_clipboard_image_blocking)
        .await
        .map_err(|e| format!("clipboard read task failed: {e}"))?
}

fn read_clipboard_image_blocking() -> Result<Response, String> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| format!("system clipboard unavailable: {e}"))?;
    let image = clipboard
        .get_image()
        .map_err(|e| format!("clipboard holds no image: {e}"))?;
    let width = image.width as u64;
    let height = image.height as u64;
    if width == 0 || height == 0 {
        return Err("clipboard image has no pixels".to_string());
    }
    if width * height > MAX_CLIPBOARD_PIXELS {
        return Err(format!(
            "clipboard image too large ({}x{}); capture a smaller region",
            image.width, image.height
        ));
    }
    // arboard hands out a borrowed RGBA slice; the encoder wants ownership.
    let rgba = image::RgbaImage::from_raw(
        image.width as u32,
        image.height as u32,
        image.bytes.to_vec(),
    )
    .ok_or_else(|| "clipboard image buffer is incomplete".to_string())?;
    let jpeg = downscale_to_jpeg(rgba)?;
    Ok(Response::new(jpeg))
}

/// Downscale an RGBA capture to at most `MAX_CLIPBOARD_EDGE` on its longest
/// edge (aspect preserved, never upscaled) and encode it as JPEG. Split out of
/// the clipboard read so the resize+encode path is testable headless.
///
/// JPEG has no alpha channel: see-through pixels are laid on white first.
fn downscale_to_jpeg(mut rgba: image::RgbaImage) -> Result<Vec<u8>, String> {
    flatten_on_white(&mut rgba);
    let (w, h) = (rgba.width(), rgba.height());
    let longest = w.max(h);
    let resized = if longest > MAX_CLIPBOARD_EDGE {
        let scale = MAX_CLIPBOARD_EDGE as f32 / longest as f32;
        let tw = ((w as f32 * scale).round().max(1.0)) as u32;
        let th = ((h as f32 * scale).round().max(1.0)) as u32;
        resize(&rgba, tw, th, FilterType::Lanczos3)
    } else {
        rgba
    };
    let rgb = image::DynamicImage::ImageRgba8(resized).to_rgb8();
    let mut jpeg: Vec<u8> = Vec::new();
    // write_with_encoder owns the encoder and flushes it on return.
    let encoder = JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
    image::DynamicImage::ImageRgb8(rgb)
        .write_with_encoder(encoder)
        .map_err(|e| format!("JPEG encoding failed: {e}"))?;
    Ok(jpeg)
}

/// Lays the picture on white. Merely dropping the alpha keeps the colour
/// stored under see-through pixels, usually black: a copied logo or diagram
/// with dark lines then arrives black on black. A capture whose alpha is 0
/// everywhere stays as it is — some Windows screenshots come like that and
/// are opaque pictures.
fn flatten_on_white(rgba: &mut image::RgbaImage) {
    if rgba.pixels().all(|p| p[3] == 0) {
        return;
    }
    for p in rgba.pixels_mut() {
        let alpha = u32::from(p[3]);
        if alpha < 255 {
            for c in 0..3 {
                p[c] = ((u32::from(p[c]) * alpha + 255 * (255 - alpha)) / 255) as u8;
            }
            p[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dark content on a see-through background stays readable: the
    /// background turns white, not black.
    #[test]
    fn transparent_areas_are_laid_on_white() {
        let mut rgba = image::RgbaImage::from_pixel(32, 16, image::Rgba([0, 0, 0, 0]));
        for y in 0..16 {
            for x in 16..32 {
                rgba.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }
        let jpeg = downscale_to_jpeg(rgba).unwrap();
        let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();
        assert!(decoded.get_pixel(4, 8)[0] > 200, "background must be white");
        assert!(decoded.get_pixel(27, 8)[0] < 60, "content must stay dark");

        // Alpha 0 everywhere: an opaque screenshot with an unset channel.
        let rgba = image::RgbaImage::from_pixel(16, 16, image::Rgba([120, 120, 120, 0]));
        let jpeg = downscale_to_jpeg(rgba).unwrap();
        let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();
        let grey = decoded.get_pixel(8, 8)[0];
        assert!((100..140).contains(&grey), "{grey}");
    }

    /// A capture larger than the edge cap is downscaled (longest edge = 1024,
    /// aspect preserved) and encoded as a decodable JPEG.
    #[test]
    fn large_captures_downscale_to_jpeg() {
        let rgba = image::RgbaImage::from_raw(2048, 1024, vec![128; 2048 * 1024 * 4]).unwrap();
        let jpeg = downscale_to_jpeg(rgba).unwrap();
        // JPEG start-of-image marker.
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!(decoded.width(), 1024);
        assert_eq!(decoded.height(), 512);
    }

    /// A capture already within the cap is passed through at its own size
    /// (never upscaled) and still encodes to a valid JPEG.
    #[test]
    fn small_captures_are_not_upscaled() {
        let rgba = image::RgbaImage::from_raw(64, 32, vec![200; 64 * 32 * 4]).unwrap();
        let jpeg = downscale_to_jpeg(rgba).unwrap();
        let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!(decoded.width(), 64);
        assert_eq!(decoded.height(), 32);
    }
}
