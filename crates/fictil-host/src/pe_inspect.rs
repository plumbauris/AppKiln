use crate::{is_reparse_or_symlink, write_atomic, HostError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::mem::size_of;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

/// Maximum executable size accepted for portable inspection (512 MiB).
pub const MAX_INSPECTABLE_EXE_BYTES: u64 = 512 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_ICON_DIMENSION: u32 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeSubsystem {
    Gui,
    Console,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeSignatureStatus {
    Signed,
    Unsigned,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeMetadata {
    pub file_name: String,
    pub file_size_bytes: u64,
    pub sha256: String,
    pub is_64bit: bool,
    pub subsystem: PeSubsystem,
    pub requires_admin: bool,
    pub signature_status: PeSignatureStatus,
    pub has_authenticode_table: bool,
}

/// Inspects a Windows PE32 / PE32+ executable file safely in pure Rust:
/// verifies magic headers, computes SHA-256, classifies GUI vs Console subsystem,
/// checks bitness, detects embedded UAC `requireAdministrator` manifests, and
/// checks Authenticode Security Directory presence.
pub fn inspect_pe_file(path: &Path) -> Result<PeMetadata, HostError> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        HostError::InvalidInput(format!("cannot access executable {}: {e}", path.display()))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(HostError::PathEscape(path.to_path_buf()));
    }
    if !meta.is_file() {
        return Err(HostError::InvalidInput(format!(
            "executable path is not a regular file: {}",
            path.display()
        )));
    }
    let file_size_bytes = meta.len();
    if file_size_bytes < 64 {
        return Err(HostError::InvalidInput(
            "file is too small to be a valid Windows PE executable".into(),
        ));
    }
    if file_size_bytes > MAX_INSPECTABLE_EXE_BYTES {
        return Err(HostError::InvalidInput(format!(
            "executable exceeds maximum supported size ({} bytes > {MAX_INSPECTABLE_EXE_BYTES})",
            file_size_bytes
        )));
    }

    let mut file = File::open(path)?;

    // 1. Parse DOS header (`MZ`) and locate PE signature (`PE\0\0`).
    let mut dos_hdr = [0u8; 64];
    file.read_exact(&mut dos_hdr)?;
    if &dos_hdr[0..2] != b"MZ" {
        return Err(HostError::InvalidInput(
            "file does not start with DOS MZ header (not a Windows PE executable)".into(),
        ));
    }
    let pe_offset = u32::from_le_bytes([dos_hdr[60], dos_hdr[61], dos_hdr[62], dos_hdr[63]]) as u64;
    if pe_offset + 24 > file_size_bytes {
        return Err(HostError::InvalidInput(
            "invalid PE header offset (e_lfanew out of bounds)".into(),
        ));
    }

    file.seek(SeekFrom::Start(pe_offset))?;
    let mut pe_coff = [0u8; 24];
    file.read_exact(&mut pe_coff)?;
    if &pe_coff[0..4] != b"PE\0\0" {
        return Err(HostError::InvalidInput(
            "missing PE\\0\\0 signature (not a valid Windows PE executable)".into(),
        ));
    }

    let opt_hdr_size = u16::from_le_bytes([pe_coff[20], pe_coff[21]]) as usize;
    if opt_hdr_size < 72 || pe_offset + 24 + (opt_hdr_size as u64) > file_size_bytes {
        return Err(HostError::InvalidInput(
            "truncated or invalid PE optional header".into(),
        ));
    }
    let read_opt_len = opt_hdr_size.min(512);
    let mut opt_hdr = vec![0u8; read_opt_len];
    file.read_exact(&mut opt_hdr)?;

    let magic = u16::from_le_bytes([opt_hdr[0], opt_hdr[1]]);
    let is_64bit = match magic {
        0x010b => false, // PE32
        0x020b => true,  // PE32+
        other => {
            return Err(HostError::InvalidInput(format!(
                "unsupported PE optional header magic: 0x{other:04x}"
            )));
        }
    };

    let subsystem_raw = u16::from_le_bytes([opt_hdr[68], opt_hdr[69]]);
    let subsystem = match subsystem_raw {
        2 => PeSubsystem::Gui,     // IMAGE_SUBSYSTEM_WINDOWS_GUI
        3 => PeSubsystem::Console, // IMAGE_SUBSYSTEM_WINDOWS_CUI
        _ => PeSubsystem::Unknown,
    };

    // DataDirectory[4] is the Certificate Table (Authenticode).
    let (num_rva_offset, sec_dir_offset) = if is_64bit {
        (108usize, 112usize + 4 * 8) // 144
    } else {
        (92usize, 96usize + 4 * 8) // 128
    };
    let mut has_authenticode_table = false;
    let mut signature_status = PeSignatureStatus::Unsigned;
    if opt_hdr.len() >= sec_dir_offset + 8 {
        let num_rva = u32::from_le_bytes([
            opt_hdr[num_rva_offset],
            opt_hdr[num_rva_offset + 1],
            opt_hdr[num_rva_offset + 2],
            opt_hdr[num_rva_offset + 3],
        ]);
        if num_rva > 4 {
            let cert_offset = u32::from_le_bytes([
                opt_hdr[sec_dir_offset],
                opt_hdr[sec_dir_offset + 1],
                opt_hdr[sec_dir_offset + 2],
                opt_hdr[sec_dir_offset + 3],
            ]) as u64;
            let cert_size = u32::from_le_bytes([
                opt_hdr[sec_dir_offset + 4],
                opt_hdr[sec_dir_offset + 5],
                opt_hdr[sec_dir_offset + 6],
                opt_hdr[sec_dir_offset + 7],
            ]) as u64;
            if cert_offset != 0 && cert_size >= 8 {
                has_authenticode_table = true;
                if cert_offset.saturating_add(cert_size) <= file_size_bytes {
                    signature_status = PeSignatureStatus::Signed;
                } else {
                    signature_status = PeSignatureStatus::Unknown;
                }
            }
        }
    }

    // 2. Stream full file once to compute SHA-256 and scan for UAC elevation markers
    // (`requireAdministrator` / `highestAvailable`) in embedded XML manifests.
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut tail = Vec::<u8>::new();
    let mut requires_admin = false;
    const NEEDLE_ADMIN: &[u8] = b"requireAdministrator";
    const NEEDLE_HIGHEST: &[u8] = b"highestAvailable";
    const OVERLAP: usize = 32;

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        hasher.update(chunk);

        if !requires_admin {
            if !tail.is_empty() {
                let mut combined = Vec::with_capacity(tail.len() + chunk.len().min(OVERLAP));
                combined.extend_from_slice(&tail);
                combined.extend_from_slice(&chunk[..chunk.len().min(OVERLAP)]);
                if contains_subslice(&combined, NEEDLE_ADMIN)
                    || contains_subslice(&combined, NEEDLE_HIGHEST)
                {
                    requires_admin = true;
                }
            }
            if !requires_admin
                && (contains_subslice(chunk, NEEDLE_ADMIN)
                    || contains_subslice(chunk, NEEDLE_HIGHEST))
            {
                requires_admin = true;
            }
            let keep = chunk.len().min(OVERLAP);
            tail.clear();
            tail.extend_from_slice(&chunk[chunk.len() - keep..]);
        }
    }

    let digest = hasher.finalize();
    let mut sha256 = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut sha256, "{b:02x}");
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app.exe")
        .to_string();

    Ok(PeMetadata {
        file_name,
        file_size_bytes,
        sha256,
        is_64bit,
        subsystem,
        requires_admin,
        signature_status,
        has_authenticode_table,
    })
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Extracts the primary application icon embedded inside a Windows `.exe` / `.dll`
/// and encodes it as `.ico` bytes. Returns `Ok(None)` when the executable embeds
/// no icon resource (common for pure CLI tools).
pub fn extract_pe_icon_bytes(exe_path: &Path) -> Result<Option<Vec<u8>>, HostError> {
    let meta = fs::symlink_metadata(exe_path).map_err(|e| {
        HostError::Icon(format!("cannot access executable {}: {e}", exe_path.display()))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(HostError::PathEscape(exe_path.to_path_buf()));
    }
    if !meta.is_file() {
        return Ok(None);
    }

    let wide: Vec<u16> = exe_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut large_raw = HICON::default();
    let mut small_raw = HICON::default();
    // SAFETY: `wide` is null-terminated UTF-16 and output icon pointers are valid.
    let extracted_count = unsafe {
        ExtractIconExW(
            PCWSTR(wide.as_ptr()),
            0,
            Some(&mut large_raw),
            Some(&mut small_raw),
            1,
        )
    };
    let large_guard = OwnedIcon(large_raw);
    let small_guard = OwnedIcon(small_raw);

    if extracted_count == 0 || (large_guard.0.is_invalid() && small_guard.0.is_invalid()) {
        return Ok(None);
    }

    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    let mut added_sizes = Vec::<(u32, u32)>::new();

    for hicon in [large_guard.0, small_guard.0] {
        if hicon.is_invalid() {
            continue;
        }
        if let Some((w, h, rgba)) = hicon_to_rgba(hicon) {
            if added_sizes.contains(&(w, h)) {
                continue;
            }
            let image = ico::IconImage::from_rgba_data(w, h, rgba);
            if let Ok(entry) = ico::IconDirEntry::encode(&image) {
                dir.add_entry(entry);
                added_sizes.push((w, h));
            }
        }
    }

    if dir.entries().is_empty() {
        return Ok(None);
    }

    let mut out = Vec::new();
    dir.write(&mut out)
        .map_err(|e| HostError::Icon(format!("failed to encode PE icon to .ico: {e}")))?;
    Ok(Some(out))
}

/// Extracts the primary PE icon from `exe_path` and atomically writes it to `out_ico_path`.
/// Returns `Ok(true)` if an icon was extracted and written, `Ok(false)` if none was embedded.
pub fn extract_pe_icon_to_ico(exe_path: &Path, out_ico_path: &Path) -> Result<bool, HostError> {
    match extract_pe_icon_bytes(exe_path)? {
        Some(bytes) => {
            write_atomic(out_ico_path, &bytes)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

struct OwnedIcon(HICON);
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an HICON owned exclusively by this guard.
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a GDI HBITMAP owned exclusively by this guard.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was acquired from `GetDC(HWND::default())`.
            unsafe {
                let _ = ReleaseDC(HWND::default(), self.0);
            }
        }
    }
}

fn hicon_to_rgba(hicon: HICON) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = ICONINFO::default();
    // SAFETY: `hicon` is a valid icon handle and `info` is writable.
    unsafe { GetIconInfo(hicon, &mut info).ok()? };
    let color_bm = OwnedBitmap(info.hbmColor);
    let mask_bm = OwnedBitmap(info.hbmMask);

    let dc = ScreenDc(unsafe { GetDC(HWND::default()) });
    if dc.0.is_invalid() {
        return None;
    }

    if !color_bm.0.is_invalid() {
        let mut bmp = BITMAP::default();
        let got = unsafe {
            GetObjectW(
                HGDIOBJ(color_bm.0.0),
                size_of::<BITMAP>() as i32,
                Some((&mut bmp as *mut BITMAP).cast::<c_void>()),
            )
        };
        if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
            return None;
        }
        let width = bmp.bmWidth as u32;
        let height = bmp.bmHeight as u32;
        if width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
            return None;
        }

        let mut bgra = read_bitmap_top_down_bgra(dc.0, color_bm.0, width, height)?;
        let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
        if !has_alpha {
            if !mask_bm.0.is_invalid() {
                if let Some(mask_bgra) = read_bitmap_top_down_bgra(dc.0, mask_bm.0, width, height) {
                    for (px, mpx) in bgra.chunks_exact_mut(4).zip(mask_bgra.chunks_exact(4)) {
                        // In Win32 icon masks, black (0) = opaque, white (255) = transparent.
                        px[3] = if mpx[0] == 0 { 255 } else { 0 };
                    }
                } else {
                    for px in bgra.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                }
            } else {
                for px in bgra.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }

        // Convert BGRA -> RGBA in place.
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        return Some((width, height, bgra));
    }

    // Monochrome icon (only `hbmMask`, double-height: top half AND mask, bottom half XOR mask).
    if !mask_bm.0.is_invalid() {
        let mut bmp = BITMAP::default();
        let got = unsafe {
            GetObjectW(
                HGDIOBJ(mask_bm.0.0),
                size_of::<BITMAP>() as i32,
                Some((&mut bmp as *mut BITMAP).cast::<c_void>()),
            )
        };
        if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight < 2 {
            return None;
        }
        let width = bmp.bmWidth as u32;
        let full_height = bmp.bmHeight as u32;
        let height = full_height / 2;
        if width > MAX_ICON_DIMENSION || height == 0 || height > MAX_ICON_DIMENSION {
            return None;
        }
        let full_bgra = read_bitmap_top_down_bgra(dc.0, mask_bm.0, width, full_height)?;
        let half_bytes = (width as usize) * (height as usize) * 4;
        if full_bgra.len() < half_bytes * 2 {
            return None;
        }
        let and_mask = &full_bgra[..half_bytes];
        let xor_mask = &full_bgra[half_bytes..half_bytes * 2];
        let mut rgba = vec![0u8; half_bytes];
        for i in (0..half_bytes).step_by(4) {
            let opaque = and_mask[i] == 0;
            let color = xor_mask[i];
            rgba[i] = color;
            rgba[i + 1] = color;
            rgba[i + 2] = color;
            rgba[i + 3] = if opaque { 255 } else { 0 };
        }
        return Some((width, height, rgba));
    }

    None
}

fn read_bitmap_top_down_bgra(
    hdc: HDC,
    hbm: HBITMAP,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let total_bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let mut pixels = vec![0u8; total_bytes];
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: -(height as i32), // top-down DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    // SAFETY: `pixels` holds `width * height * 4` writable bytes matching `bi`.
    let scanlines = unsafe {
        GetDIBits(
            hdc,
            hbm,
            0,
            height,
            Some(pixels.as_mut_ptr().cast::<c_void>()),
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    if scanlines == 0 {
        return None;
    }
    Some(pixels)
}
