use crate::bridge::{CaptureSource, ScreenshotCapture, WindowError};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::mpsc;
use std::time::Duration;
use windows::core::{factory, Interface};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetWindowDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow, PW_RENDERFULLCONTENT};

/// Maximum encoded PNG size accepted by multimodal model requests (8 MiB).
pub const MAX_CAPTURE_PNG_BYTES: usize = 8 * 1024 * 1024;
const MAX_CAPTURE_WIDTH_BEFORE_DOWNSCALE: u32 = 1920;
const WGC_FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(2);

struct RoMtaGuard {
    initialized: bool,
}

impl RoMtaGuard {
    fn new() -> Result<Self, WindowError> {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self { initialized: true }),
            Err(err) => Err(WindowError::CaptureFailed(format!(
                "RoInitialize(RO_INIT_MULTITHREADED) failed: {err}"
            ))),
        }
    }
}

impl Drop for RoMtaGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct CaptureSessionGuard {
    session: GraphicsCaptureSession,
    frame_pool: Direct3D11CaptureFramePool,
    token: EventRegistrationToken,
    closed: bool,
}

impl CaptureSessionGuard {
    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.session.Close();
            let _ = self.frame_pool.RemoveFrameArrived(self.token);
            let _ = self.frame_pool.Close();
        }
    }
}

impl Drop for CaptureSessionGuard {
    fn drop(&mut self) {
        self.close();
    }
}

struct MappedTextureGuard<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
}

impl Drop for MappedTextureGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.context.Unmap(self.texture, 0);
        }
    }
}

struct WindowDcGuard {
    hwnd: HWND,
    hdc: HDC,
}

impl Drop for WindowDcGuard {
    fn drop(&mut self) {
        if !self.hdc.is_invalid() {
            unsafe {
                let _ = ReleaseDC(self.hwnd, self.hdc);
            }
        }
    }
}

struct MemDcGuard(HDC);

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct SelectedDibGuard {
    mem_dc: HDC,
    old_obj: HGDIOBJ,
    bitmap: HBITMAP,
}

impl Drop for SelectedDibGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() && !self.old_obj.is_invalid() {
                let _ = SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
        }
    }
}

/// Captures a single top-level window as a PNG on an isolated MTA thread.
///
/// Uses WinRT `Windows.Graphics.Capture` as the primary path and falls back to
/// `PrintWindow(PW_RENDERFULLCONTENT)` only when WGC fails (e.g. headless/remote sessions).
pub fn capture_window_png(hwnd: usize) -> Result<ScreenshotCapture, WindowError> {
    if hwnd == 0 || !unsafe { IsWindow(HWND(hwnd as *mut c_void)).as_bool() } {
        return Err(WindowError::InvalidWindowHandle(hwnd));
    }

    let handle = std::thread::Builder::new()
        .name("fictil-wgc-capture".into())
        .spawn(move || {
            let _mta = RoMtaGuard::new()?;
            match capture_via_wgc(hwnd) {
                Ok(capture) => Ok(capture),
                Err(err @ WindowError::CaptureTooLarge { .. }) => Err(err),
                Err(wgc_err) => capture_via_print_window(hwnd).map_err(|pw_err| {
                    WindowError::CaptureFailed(format!(
                        "WGC capture failed ({wgc_err}); PrintWindow fallback failed ({pw_err})"
                    ))
                }),
            }
        })
        .map_err(|e| WindowError::CaptureFailed(format!("failed to spawn capture thread: {e}")))?;

    handle
        .join()
        .map_err(|_| WindowError::CaptureFailed("capture thread panicked".into()))?
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), WindowError> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    let mut last_err = None;
    for driver_type in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver_type,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match (res, device, context) {
            (Ok(()), Some(dev), Some(ctx)) => return Ok((dev, ctx)),
            (Err(err), _, _) => last_err = Some(err.to_string()),
            _ => last_err = Some("D3D11CreateDevice returned null device or context".into()),
        }
    }
    Err(WindowError::CaptureFailed(format!(
        "D3D11CreateDevice failed for hardware and WARP: {}",
        last_err.unwrap_or_default()
    )))
}

fn capture_via_wgc(hwnd: usize) -> Result<ScreenshotCapture, WindowError> {
    let (d3d_device, d3d_context) = create_d3d11_device()?;
    let dxgi_device: IDXGIDevice = d3d_device
        .cast()
        .map_err(|e| WindowError::CaptureFailed(format!("cast IDXGIDevice failed: {e}")))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(
        |e| WindowError::CaptureFailed(format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}")),
    )?;
    let direct3d_device: IDirect3DDevice = inspectable
        .cast()
        .map_err(|e| WindowError::CaptureFailed(format!("cast IDirect3DDevice failed: {e}")))?;

    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|e| {
        WindowError::CaptureFailed(format!("IGraphicsCaptureItemInterop factory failed: {e}"))
    })?;
    let item: GraphicsCaptureItem =
        unsafe { interop.CreateForWindow(HWND(hwnd as *mut c_void)) }.map_err(|e| {
            WindowError::CaptureFailed(format!("CreateForWindow failed: {e}"))
        })?;
    let size = item
        .Size()
        .map_err(|e| WindowError::CaptureFailed(format!("GraphicsCaptureItem::Size failed: {e}")))?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(WindowError::CaptureFailed(format!(
            "capture item reported empty dimensions: {}x{}",
            size.Width, size.Height
        )));
    }

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &direct3d_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )
    .map_err(|e| WindowError::CaptureFailed(format!("CreateFreeThreaded failed: {e}")))?;

    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let token = frame_pool
        .FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        }))
        .map_err(|e| {
            let _ = frame_pool.Close();
            WindowError::CaptureFailed(format!("FrameArrived registration failed: {e}"))
        })?;

    let session = match frame_pool.CreateCaptureSession(&item) {
        Ok(s) => s,
        Err(e) => {
            let _ = frame_pool.RemoveFrameArrived(token);
            let _ = frame_pool.Close();
            return Err(WindowError::CaptureFailed(format!(
                "CreateCaptureSession failed: {e}"
            )));
        }
    };
    let mut guard = CaptureSessionGuard {
        session,
        frame_pool,
        token,
        closed: false,
    };

    // Best-effort border/cursor suppression (IsBorderRequired requires Windows 11+).
    let _ = guard.session.SetIsBorderRequired(false);
    let _ = guard.session.SetIsCursorCaptureEnabled(false);

    guard
        .session
        .StartCapture()
        .map_err(|e| WindowError::CaptureFailed(format!("StartCapture failed: {e}")))?;

    rx.recv_timeout(WGC_FIRST_FRAME_TIMEOUT)
        .map_err(|_| WindowError::CaptureFailed("timed out waiting for WGC first frame".into()))?;

    let frame = guard
        .frame_pool
        .TryGetNextFrame()
        .map_err(|e| WindowError::CaptureFailed(format!("TryGetNextFrame failed: {e}")))?;

    let surface = frame
        .Surface()
        .map_err(|e| WindowError::CaptureFailed(format!("frame.Surface failed: {e}")))?;
    let dxgi_access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
        WindowError::CaptureFailed(format!("cast IDirect3DDxgiInterfaceAccess failed: {e}"))
    })?;
    let texture: ID3D11Texture2D = unsafe { dxgi_access.GetInterface() }
        .map_err(|e| WindowError::CaptureFailed(format!("GetInterface<ID3D11Texture2D> failed: {e}")))?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        texture.GetDesc(&mut desc);
    }
    let width = desc.Width;
    let height = desc.Height;
    if width == 0 || height == 0 {
        drop(frame);
        guard.close();
        return Err(WindowError::CaptureFailed(
            "captured texture has zero width or height".into(),
        ));
    }

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging_opt: Option<ID3D11Texture2D> = None;
    unsafe {
        d3d_device.CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
    }
    .map_err(|e| WindowError::CaptureFailed(format!("CreateTexture2D (staging) failed: {e}")))?;
    let staging = staging_opt.ok_or_else(|| {
        WindowError::CaptureFailed("CreateTexture2D returned null staging texture".into())
    })?;

    unsafe {
        d3d_context.CopyResource(&staging, &texture);
    }

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { d3d_context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| WindowError::CaptureFailed(format!("ID3D11DeviceContext::Map failed: {e}")))?;
    let map_guard = MappedTextureGuard {
        context: &d3d_context,
        texture: &staging,
    };

    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| WindowError::CaptureFailed("capture row byte size overflow".into()))?;
    let total_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| WindowError::CaptureFailed("capture buffer size overflow".into()))?;
    let mut rgba = vec![0u8; total_bytes];
    let pitch = mapped.RowPitch as usize;
    if pitch < row_bytes {
        return Err(WindowError::CaptureFailed(format!(
            "unexpected RowPitch {pitch} < row width {row_bytes}"
        )));
    }
    let src_base = mapped.pData.cast::<u8>();
    if src_base.is_null() {
        return Err(WindowError::CaptureFailed(
            "mapped staging texture pointer is null".into(),
        ));
    }

    for y in 0..height as usize {
        let src_row = unsafe { std::slice::from_raw_parts(src_base.add(y * pitch), row_bytes) };
        let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
        bgra_row_to_rgba(src_row, dst_row);
    }

    drop(map_guard);
    drop(frame);
    guard.close();

    normalize_all_zero_alpha(&mut rgba);
    encode_rgba_to_png(rgba, width, height, CaptureSource::WindowsGraphicsCapture)
}

fn capture_via_print_window(hwnd: usize) -> Result<ScreenshotCapture, WindowError> {
    let handle = HWND(hwnd as *mut c_void);
    let mut rect = RECT::default();
    unsafe { GetWindowRect(handle, &mut rect) }.map_err(|source| WindowError::Win32 {
        context: "GetWindowRect",
        source,
    })?;
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    if width <= 0 || height <= 0 {
        return Err(WindowError::CaptureFailed(format!(
            "window has empty rect: {width}x{height}"
        )));
    }

    let window_dc = unsafe { GetWindowDC(handle) };
    if window_dc.is_invalid() {
        return Err(WindowError::CaptureFailed("GetWindowDC returned null".into()));
    }
    let _window_dc_guard = WindowDcGuard {
        hwnd: handle,
        hdc: window_dc,
    };

    let mem_dc = unsafe { CreateCompatibleDC(window_dc) };
    if mem_dc.is_invalid() {
        return Err(WindowError::CaptureFailed(
            "CreateCompatibleDC returned null".into(),
        ));
    }
    let _mem_dc_guard = MemDcGuard(mem_dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }
        .map_err(|e| WindowError::CaptureFailed(format!("CreateDIBSection failed: {e}")))?;
    if bitmap.is_invalid() || bits_ptr.is_null() {
        if !bitmap.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
        }
        return Err(WindowError::CaptureFailed(
            "CreateDIBSection returned null buffer".into(),
        ));
    }
    let old_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(bitmap.0)) };
    let _dib_guard = SelectedDibGuard {
        mem_dc,
        old_obj,
        bitmap,
    };

    let ok = unsafe { PrintWindow(handle, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }
        .as_bool();
    if !ok {
        return Err(WindowError::CaptureFailed(
            "PrintWindow(PW_RENDERFULLCONTENT) returned FALSE".into(),
        ));
    }

    let uwidth = width as u32;
    let uheight = height as u32;
    let total_bytes = (uwidth as usize)
        .checked_mul(uheight as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| WindowError::CaptureFailed("DIB buffer size overflow".into()))?;
    let src = unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u8>(), total_bytes) };
    let mut rgba = vec![0u8; total_bytes];
    bgra_row_to_rgba(src, &mut rgba);
    normalize_all_zero_alpha(&mut rgba);

    encode_rgba_to_png(rgba, uwidth, uheight, CaptureSource::PrintWindowFallback)
}

fn bgra_row_to_rgba(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

fn normalize_all_zero_alpha(rgba: &mut [u8]) {
    if rgba.chunks_exact(4).all(|px| px[3] == 0) {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
}

fn downscale_2x_box(rgba: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let dst_w = (width / 2).max(1);
    let dst_h = (height / 2).max(1);
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let src_stride = (width as usize) * 4;

    for y in 0..dst_h as usize {
        let sy0 = (y * 2).min(height as usize - 1);
        let sy1 = (sy0 + 1).min(height as usize - 1);
        for x in 0..dst_w as usize {
            let sx0 = (x * 2).min(width as usize - 1);
            let sx1 = (sx0 + 1).min(width as usize - 1);
            let p00 = sy0 * src_stride + sx0 * 4;
            let p01 = sy0 * src_stride + sx1 * 4;
            let p10 = sy1 * src_stride + sx0 * 4;
            let p11 = sy1 * src_stride + sx1 * 4;
            let dst = (y * dst_w as usize + x) * 4;
            for c in 0..4 {
                let sum = u32::from(rgba[p00 + c])
                    + u32::from(rgba[p01 + c])
                    + u32::from(rgba[p10 + c])
                    + u32::from(rgba[p11 + c]);
                out[dst + c] = (sum / 4) as u8;
            }
        }
    }
    (out, dst_w, dst_h)
}

fn encode_rgba_to_png(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source: CaptureSource,
) -> Result<ScreenshotCapture, WindowError> {
    encode_rgba_to_png_with_limit(rgba, width, height, source, MAX_CAPTURE_PNG_BYTES)
}

fn encode_rgba_to_png_with_limit(
    mut rgba: Vec<u8>,
    mut width: u32,
    mut height: u32,
    source: CaptureSource,
    max_bytes: usize,
) -> Result<ScreenshotCapture, WindowError> {
    if width == 0 || height == 0 {
        return Err(WindowError::CaptureFailed(
            "cannot encode empty image dimensions".into(),
        ));
    }
    while width > MAX_CAPTURE_WIDTH_BEFORE_DOWNSCALE && width >= 2 && height >= 2 {
        let (scaled, nw, nh) = downscale_2x_box(&rgba, width, height);
        rgba = scaled;
        width = nw;
        height = nh;
    }

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| WindowError::CaptureFailed(format!("PNG header encode failed: {e}")))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| WindowError::CaptureFailed(format!("PNG body encode failed: {e}")))?;
    }

    if png_bytes.len() > max_bytes {
        return Err(WindowError::CaptureTooLarge {
            size_bytes: png_bytes.len(),
            limit_bytes: max_bytes,
        });
    }

    Ok(ScreenshotCapture {
        png_bytes,
        width,
        height,
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_row_swizzles_to_rgba() {
        let src = [10u8, 20, 30, 40, 255, 128, 0, 200];
        let mut dst = [0u8; 8];
        bgra_row_to_rgba(&src, &mut dst);
        assert_eq!(dst, [30, 20, 10, 40, 0, 128, 255, 200]);
    }

    #[test]
    fn normalize_alpha_only_promotes_all_zero_buffers() {
        let mut all_zero = [10u8, 20, 30, 0, 40, 50, 60, 0];
        normalize_all_zero_alpha(&mut all_zero);
        assert_eq!(all_zero, [10, 20, 30, 255, 40, 50, 60, 255]);

        let mut mixed = [10u8, 20, 30, 0, 40, 50, 60, 128];
        normalize_all_zero_alpha(&mut mixed);
        assert_eq!(mixed, [10, 20, 30, 0, 40, 50, 60, 128]);
    }

    #[test]
    fn downscale_2x_box_averages_2x2_blocks() {
        // 4x2 image:
        // row 0: (0,0,0,255)   (100,0,0,255)  | (0,200,0,255) (0,200,0,255)
        // row 1: (0,0,0,255)   (100,0,0,255)  | (0,0,100,255) (0,0,100,255)
        let rgba = vec![
            0, 0, 0, 255, 100, 0, 0, 255, 0, 200, 0, 255, 0, 200, 0, 255,
            0, 0, 0, 255, 100, 0, 0, 255, 0, 0, 100, 255, 0, 0, 100, 255,
        ];
        let (out, w, h) = downscale_2x_box(&rgba, 4, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out, vec![50, 0, 0, 255, 0, 100, 50, 255]);
    }

    #[test]
    fn encode_rgba_downscales_widths_above_1920() {
        let width = 3842u32; // 3842 -> 1921 -> 960
        let height = 20u32;
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[0xB8, 0x4A, 0x27, 0xFF]);
        }

        let shot = encode_rgba_to_png(rgba, width, height, CaptureSource::WindowsGraphicsCapture)
            .unwrap();
        assert_eq!(shot.width, 960);
        assert_eq!(shot.height, 5);
        assert_eq!(shot.source, CaptureSource::WindowsGraphicsCapture);

        let decoder = png::Decoder::new(std::io::Cursor::new(&shot.png_bytes));
        let mut reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 960);
        assert_eq!(reader.info().height, 5);
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..4], &[0xB8, 0x4A, 0x27, 0xFF]);
        assert!(info.buffer_size() >= 960 * 5 * 4);
    }

    #[test]
    fn encode_rgba_returns_capture_too_large_when_exceeding_limit() {
        let rgba = vec![127u8; 64 * 64 * 4];
        let err = encode_rgba_to_png_with_limit(
            rgba,
            64,
            64,
            CaptureSource::WindowsGraphicsCapture,
            16,
        )
        .unwrap_err();
        match err {
            WindowError::CaptureTooLarge {
                size_bytes,
                limit_bytes,
            } => {
                assert!(size_bytes > 16);
                assert_eq!(limit_bytes, 16);
            }
            other => panic!("expected CaptureTooLarge, got {other:?}"),
        }
    }
}
