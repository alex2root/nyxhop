//! The NyxHop app icon (`assets/nyxhop.svg`, drawn by `scripts/make_icons.py`).

/// The icon for a window's title bar and the taskbar. 256 px: eframe scales it down to the
/// sizes the system asks for.
pub fn window_icon() -> egui::IconData {
    let png = include_bytes!("../assets/nyxhop-256.png");
    match image::load_from_memory_with_format(png, image::ImageFormat::Png) {
        Ok(im) => {
            let im = im.into_rgba8();
            let (width, height) = im.dimensions();
            egui::IconData { rgba: im.into_raw(), width, height }
        }
        Err(_) => egui::IconData::default(),
    }
}
