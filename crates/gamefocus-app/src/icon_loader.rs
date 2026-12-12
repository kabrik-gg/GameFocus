use egui::IconData;
use image::ImageFormat;

static APP_ICO_BYTES: &[u8] = include_bytes!("../../../assets/app.ico");

pub fn load_window_icon() -> Option<IconData> {
    let img = image::load_from_memory_with_format(APP_ICO_BYTES, ImageFormat::Ico).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}
