//! Decodes cover art with the Windows Imaging Component, which ships with Windows.

use super::gfx::Image;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

/// Decodes an image and shrinks it to at most `max` pixels on its longer side, as
/// premultiplied BGRA for Direct2D. A cover is shown at most 52 points wide, so this
/// keeps each one to a few kilobytes.
pub fn decode(bytes: &[u8], max: u32) -> Option<Image> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height).ok()?;
        let source: IWICBitmapSource = if width.max(height) > max {
            let scale = max as f32 / width.max(height) as f32;
            let (w, h) = (((width as f32 * scale).round() as u32).max(1), ((height as f32 * scale).round() as u32).max(1));
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler.Initialize(&frame, w, h, WICBitmapInterpolationModeHighQualityCubic).ok()?;
            (width, height) = (w, h);
            scaler.into()
        } else {
            frame.into()
        };
        let pixels_source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source).ok()?;
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        pixels_source.CopyPixels(std::ptr::null(), width * 4, &mut pixels).ok()?;
        Some(Image { width, height, pixels })
    }
}
