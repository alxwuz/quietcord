//! Decode a downloaded image to RGBA at the size it is shown, with the Windows Imaging Component
//! (PNG, JPEG, GIF, BMP, and WebP on current Windows): no image codecs in our binary.

/// `(width, height, RGBA)` scaled to exactly `w`×`h`; `None` if the data is not a decodable image.
#[cfg(windows)]
pub fn decode(data: &[u8], w: u32, h: u32) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    // SAFETY: plain COM calls; `data` outlives the stream that reads it, which is dropped here.
    unsafe {
        // Once per blocking-pool thread; later calls return S_FALSE, which is fine.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let s = f.CreateStream().ok()?;
        s.InitializeFromMemory(data).ok()?;
        let d = f
            .CreateDecoderFromStream(&s, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = d.GetFrame(0).ok()?;
        let sc = f.CreateBitmapScaler().ok()?;
        sc.Initialize(&frame, w, h, WICBitmapInterpolationModeHighQualityCubic)
            .ok()?;
        let cv = f.CreateFormatConverter().ok()?;
        cv.Initialize(
            &sc,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        cv.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        Some((w, h, px))
    }
}

/// shortcut: Windows is the only target; elsewhere images stay placeholders.
#[cfg(not(windows))]
pub fn decode(_: &[u8], _: u32, _: u32) -> Option<(u32, u32, Vec<u8>)> {
    None
}
