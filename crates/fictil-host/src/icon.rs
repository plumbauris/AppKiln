use crate::{is_reparse_or_symlink, write_atomic, HostError};
use fictil_core::validate_app_id;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufReader, Cursor, Read};
use std::path::{Component, Path, PathBuf};

const MAX_ICON_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PNG_DIMENSION: u32 = 4096;
const MAX_PNG_DECODED_BYTES: usize = 64 * 1024 * 1024;
const FALLBACK_CANVAS_SIZE: u32 = 256;
const ICON_SIZES: &[u32] = &[16, 32, 48, 256];
const MAX_DISCOVERY_DEPTH: usize = 4;
const MAX_DISCOVERY_ENTRIES: usize = 1024;

const SKIP_DISCOVERY_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".venv",
    "venv",
    "env",
    "target",
    "dist",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    "__pycache__",
    ".pytest_cache",
    "test",
    "tests",
    "__tests__",
    "docs",
    "doc",
    "documentation",
    "documentation_images",
    "screenshots",
    "examples",
    "example",
    "fixtures",
    "testdata",
    "vendor",
    "third_party",
];

const ICO_CANDIDATES: &[&str] = &[
    "public/favicon.ico",
    "favicon.ico",
    "static/favicon.ico",
    "app/favicon.ico",
    "src/app/favicon.ico",
    "assets/icon.ico",
    "assets/favicon.ico",
    "build/icon.ico",
    "icon.ico",
];

const PNG_CANDIDATES: &[&str] = &[
    "public/favicon.png",
    "static/favicon.png",
    "favicon.png",
    "assets/favicon.png",
    "app/favicon.png",
    "src/app/favicon.png",
    "public/icon.png",
    "public/logo.png",
    "public/apple-touch-icon.png",
    "assets/icon.png",
    "assets/logo.png",
    "static/icon.png",
    "app/icon.png",
    "src/app/icon.png",
    "build/icon.png",
    "icon.png",
    "logo.png",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconSource {
    ExtractedIco,
    ConvertedPng,
    ExtractedPe,
    GeneratedFallback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppIconResult {
    pub icon_path: PathBuf,
    pub source: IconSource,
}

/// Ensures `<sandbox_dir>/.fictil/icon.ico` exists using a workspace `.ico`,
/// a converted workspace `.png`, or a procedurally generated fictil-arch emblem.
pub fn ensure_app_icon(
    sandbox_dir: &Path,
    app_id: &str,
    _app_name: &str,
    custom_icon_rel: Option<&str>,
) -> Result<AppIconResult, HostError> {
    validate_app_id(app_id).map_err(|e| HostError::InvalidAppId(e.to_string()))?;

    let icon_path = ensure_safe_output_path(sandbox_dir)?;
    let workspace_dir = sandbox_dir.join("workspace");

    if let Some(raw_rel) = custom_icon_rel.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = resolve_safe_workspace_file(&workspace_dir, raw_rel)?
            .ok_or_else(|| HostError::Icon(format!("custom icon not found: {raw_rel}")))?;
        let bytes = read_bounded_regular_file(&candidate)?;
        let (ico_bytes, source) = encode_custom_icon_bytes(&candidate, &bytes)?;
        write_atomic(&icon_path, &ico_bytes)?;
        return Ok(AppIconResult { icon_path, source });
    }

    if let Ok(ws_meta) = fs::symlink_metadata(&workspace_dir) {
        if ws_meta.is_dir() && !is_reparse_or_symlink(&ws_meta) {
            for rel in ICO_CANDIDATES {
                if let Ok(Some(path)) = resolve_safe_workspace_file(&workspace_dir, rel) {
                    if let Ok(bytes) = read_bounded_regular_file(&path) {
                        if is_valid_ico(&bytes) {
                            write_atomic(&icon_path, &bytes)?;
                            return Ok(AppIconResult {
                                icon_path,
                                source: IconSource::ExtractedIco,
                            });
                        }
                    }
                }
            }

            for rel in PNG_CANDIDATES {
                if let Ok(Some(path)) = resolve_safe_workspace_file(&workspace_dir, rel) {
                    if let Ok(bytes) = read_bounded_regular_file(&path) {
                        if let Ok(ico_bytes) = convert_png_bytes_to_ico(&bytes) {
                            write_atomic(&icon_path, &ico_bytes)?;
                            return Ok(AppIconResult {
                                icon_path,
                                source: IconSource::ConvertedPng,
                            });
                        }
                    }
                }
            }

            if let Some((ico_bytes, source)) = discover_nested_workspace_icon(&workspace_dir) {
                write_atomic(&icon_path, &ico_bytes)?;
                return Ok(AppIconResult { icon_path, source });
            }

            if let Some(ico_bytes) = discover_workspace_pe_icon(&workspace_dir) {
                write_atomic(&icon_path, &ico_bytes)?;
                return Ok(AppIconResult {
                    icon_path,
                    source: IconSource::ExtractedPe,
                });
            }
        }
    }

    let fallback_bytes = generate_fallback_ico(app_id)?;
    write_atomic(&icon_path, &fallback_bytes)?;
    Ok(AppIconResult {
        icon_path,
        source: IconSource::GeneratedFallback,
    })
}

/// Returns `true` when `<sandbox_dir>/.fictil/icon.ico` exists and its bytes match
/// the procedurally generated fictil-arch fallback icon for `app_id`.
pub fn is_generated_fallback_icon(sandbox_dir: &Path, app_id: &str) -> bool {
    if validate_app_id(app_id).is_err() {
        return false;
    }
    let icon_path = sandbox_dir.join(".fictil").join("icon.ico");
    let Ok(meta) = fs::symlink_metadata(&icon_path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta.is_file() || meta.len() > 64 * 1024 {
        return false;
    }
    let Ok(existing) = fs::read(&icon_path) else {
        return false;
    };
    let Ok(expected) = generate_fallback_ico(app_id) else {
        return false;
    };
    existing == expected
}

fn discover_nested_workspace_icon(workspace_dir: &Path) -> Option<(Vec<u8>, IconSource)> {
    let canon_ws = fs::canonicalize(workspace_dir).ok()?;
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((workspace_dir.to_path_buf(), 0));

    let mut ico_candidates: Vec<((u8, u8, usize, usize, String), PathBuf)> = Vec::new();
    let mut png_candidates: Vec<((u8, usize, usize, String), PathBuf)> = Vec::new();
    let mut scanned = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();

        for path in children {
            scanned += 1;
            if scanned > MAX_DISCOVERY_ENTRIES {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            let name_lc = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if name_lc.is_empty() {
                continue;
            }

            if meta.is_dir() {
                if depth < MAX_DISCOVERY_DEPTH
                    && !name_lc.starts_with('.')
                    && !SKIP_DISCOVERY_DIRS.contains(&name_lc.as_str())
                {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }

            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ICON_FILE_BYTES {
                continue;
            }

            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            let rel_key = path
                .strip_prefix(workspace_dir)
                .map(|p| p.to_string_lossy().replace('\\', "/").to_ascii_lowercase())
                .unwrap_or_else(|_| name_lc.clone());

            match ext.as_deref() {
                Some("ico") => {
                    let name_rank = if name_lc.contains("favicon")
                        || name_lc.contains("icon")
                        || name_lc.contains("logo")
                        || name_lc.contains("app")
                    {
                        0u8
                    } else {
                        1u8
                    };
                    let platform_rank = if name_lc.contains("windows") || name_lc.contains("win") {
                        0u8
                    } else if name_lc.contains("mac")
                        || name_lc.contains("osx")
                        || name_lc.contains("linux")
                    {
                        2u8
                    } else {
                        1u8
                    };
                    ico_candidates.push((
                        (name_rank, platform_rank, depth, rel_key.len(), rel_key),
                        path,
                    ));
                }
                Some("png") => {
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if is_excluded_png_stem(&stem) {
                        continue;
                    }
                    let rank = if stem.contains("favicon")
                        || stem.contains("apple-touch-icon")
                        || stem.contains("appicon")
                        || stem.contains("app-icon")
                        || stem.contains("app_icon")
                        || stem == "icon"
                        || stem.ends_with("_icon")
                        || stem.ends_with("-icon")
                    {
                        0u8
                    } else if stem.contains("logo") {
                        1u8
                    } else {
                        continue;
                    };
                    png_candidates.push(((rank, depth, rel_key.len(), rel_key), path));
                }
                _ => {}
            }
        }
        if scanned > MAX_DISCOVERY_ENTRIES {
            break;
        }
    }

    ico_candidates.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, path) in ico_candidates {
        let Ok(canon_file) = fs::canonicalize(&path) else {
            continue;
        };
        if !canon_file.starts_with(&canon_ws) {
            continue;
        }
        if let Ok(bytes) = read_bounded_regular_file(&path) {
            if is_valid_ico(&bytes) {
                return Some((bytes, IconSource::ExtractedIco));
            }
        }
    }

    png_candidates.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, path) in png_candidates {
        let Ok(canon_file) = fs::canonicalize(&path) else {
            continue;
        };
        if !canon_file.starts_with(&canon_ws) {
            continue;
        }
        if let Ok(bytes) = read_bounded_regular_file(&path) {
            if is_square_icon_png(&bytes) {
                if let Ok(ico_bytes) = convert_png_bytes_to_ico(&bytes) {
                    return Some((ico_bytes, IconSource::ConvertedPng));
                }
            }
        }
    }

    None
}

fn discover_workspace_pe_icon(workspace_dir: &Path) -> Option<Vec<u8>> {
    let entries = fs::read_dir(workspace_dir).ok()?;
    let mut exe_paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
        .collect();
    exe_paths.sort();

    for exe_path in exe_paths {
        let Ok(meta) = fs::symlink_metadata(&exe_path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            continue;
        }
        if let Ok(Some(bytes)) = crate::pe_inspect::extract_pe_icon_bytes(&exe_path) {
            return Some(bytes);
        }
    }
    None
}

fn is_excluded_png_stem(stem: &str) -> bool {
    const EXCLUDED: &[&str] = &[
        "screenshot",
        "banner",
        "preview",
        "demo",
        "diagram",
        "placeholder",
        "mock",
        "splash",
        "hero",
    ];
    EXCLUDED.iter().any(|word| stem.contains(word))
}

fn is_square_icon_png(bytes: &[u8]) -> bool {
    let decoder = png::Decoder::new(BufReader::new(Cursor::new(bytes)));
    let Ok(reader) = decoder.read_info() else {
        return false;
    };
    let info = reader.info();
    let w = info.width;
    let h = info.height;
    let min_dim = w.min(h);
    let max_dim = w.max(h);
    min_dim >= 32 && max_dim <= 2048 && max_dim.saturating_mul(2) <= min_dim.saturating_mul(3)
}

fn ensure_safe_output_path(sandbox_dir: &Path) -> Result<PathBuf, HostError> {
    let fictil_dir = sandbox_dir.join(".fictil");
    match fs::symlink_metadata(&fictil_dir) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                return Err(HostError::PathEscape(fictil_dir));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&fictil_dir)?;
        }
        Err(err) => return Err(HostError::Io(err)),
    }

    let icon_path = fictil_dir.join("icon.ico");
    if let Ok(meta) = fs::symlink_metadata(&icon_path) {
        if is_reparse_or_symlink(&meta) || meta.is_dir() {
            return Err(HostError::PathEscape(icon_path));
        }
    }
    Ok(icon_path)
}

fn resolve_safe_workspace_file(
    workspace_dir: &Path,
    raw_rel: &str,
) -> Result<Option<PathBuf>, HostError> {
    if raw_rel.is_empty() || raw_rel.contains('\0') {
        return Err(HostError::PathEscape(PathBuf::from(raw_rel)));
    }
    let rel_path = Path::new(raw_rel);
    if rel_path.is_absolute() {
        return Err(HostError::PathEscape(PathBuf::from(raw_rel)));
    }

    let ws_meta = match fs::symlink_metadata(workspace_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(HostError::Io(err)),
    };
    if is_reparse_or_symlink(&ws_meta) || !ws_meta.is_dir() {
        return Err(HostError::PathEscape(workspace_dir.to_path_buf()));
    }

    let mut cur = workspace_dir.to_path_buf();
    let mut has_normal = false;
    for comp in rel_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                has_normal = true;
                cur.push(seg);
                let meta = match fs::symlink_metadata(&cur) {
                    Ok(m) => m,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(HostError::Io(err)),
                };
                if is_reparse_or_symlink(&meta) {
                    return Err(HostError::PathEscape(cur));
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HostError::PathEscape(PathBuf::from(raw_rel)));
            }
        }
    }

    if !has_normal {
        return Err(HostError::PathEscape(PathBuf::from(raw_rel)));
    }

    let final_meta = match fs::symlink_metadata(&cur) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(HostError::Io(err)),
    };
    if is_reparse_or_symlink(&final_meta) {
        return Err(HostError::PathEscape(cur));
    }
    if !final_meta.is_file() {
        return Ok(None);
    }
    if final_meta.len() > MAX_ICON_FILE_BYTES {
        return Err(HostError::Icon(format!(
            "icon file exceeds {MAX_ICON_FILE_BYTES} bytes: {}",
            cur.display()
        )));
    }

    let canon_ws = fs::canonicalize(workspace_dir)?;
    let canon_file = fs::canonicalize(&cur)?;
    if !canon_file.starts_with(&canon_ws) {
        return Err(HostError::PathEscape(cur));
    }

    Ok(Some(cur))
}

fn read_bounded_regular_file(path: &Path) -> Result<Vec<u8>, HostError> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if meta.len() > MAX_ICON_FILE_BYTES {
        return Err(HostError::Icon(format!(
            "icon file exceeds {MAX_ICON_FILE_BYTES} bytes: {}",
            path.display()
        )));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_ICON_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_ICON_FILE_BYTES {
        return Err(HostError::Icon(format!(
            "icon file exceeds {MAX_ICON_FILE_BYTES} bytes: {}",
            path.display()
        )));
    }
    Ok(buf)
}

fn encode_custom_icon_bytes(path: &Path, bytes: &[u8]) -> Result<(Vec<u8>, IconSource), HostError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("ico") => {
            if !is_valid_ico(bytes) {
                return Err(HostError::Icon(format!(
                    "invalid .ico file: {}",
                    path.display()
                )));
            }
            Ok((bytes.to_vec(), IconSource::ExtractedIco))
        }
        Some("png") => {
            let ico_bytes = convert_png_bytes_to_ico(bytes)?;
            Ok((ico_bytes, IconSource::ConvertedPng))
        }
        _ => {
            if is_valid_ico(bytes) {
                Ok((bytes.to_vec(), IconSource::ExtractedIco))
            } else if let Ok(ico_bytes) = convert_png_bytes_to_ico(bytes) {
                Ok((ico_bytes, IconSource::ConvertedPng))
            } else {
                Err(HostError::Icon(format!(
                    "unsupported or corrupt icon file: {}",
                    path.display()
                )))
            }
        }
    }
}

fn is_valid_ico(bytes: &[u8]) -> bool {
    let Ok(dir) = ico::IconDir::read(Cursor::new(bytes)) else {
        return false;
    };
    let Some(entry) = dir
        .entries()
        .iter()
        .max_by_key(|e| u64::from(e.width()) * u64::from(e.height()))
    else {
        return false;
    };
    matches!(entry.decode(), Ok(image) if image.width() > 0 && image.height() > 0)
}

fn convert_png_bytes_to_ico(bytes: &[u8]) -> Result<Vec<u8>, HostError> {
    let mut decoder = png::Decoder::new(BufReader::new(Cursor::new(bytes)));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| HostError::Icon(format!("png decode header failed: {e}")))?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    if width == 0 || height == 0 || width > MAX_PNG_DIMENSION || height > MAX_PNG_DIMENSION {
        return Err(HostError::Icon(format!(
            "unsupported png dimensions: {width}x{height}"
        )));
    }
    let output_len = reader
        .output_buffer_size()
        .ok_or_else(|| HostError::Icon("png output buffer size overflow".into()))?;
    if output_len > MAX_PNG_DECODED_BYTES {
        return Err(HostError::Icon("decoded png exceeds safety limit".into()));
    }
    let mut raw = vec![0u8; output_len];
    let frame_info = reader
        .next_frame(&mut raw)
        .map_err(|e| HostError::Icon(format!("png decode frame failed: {e}")))?;
    let rgba = convert_to_rgba8(
        &raw[..frame_info.buffer_size()],
        frame_info.width,
        frame_info.height,
        frame_info.color_type,
    )?;

    encode_multi_size_ico(&rgba, frame_info.width, frame_info.height, ICON_SIZES)
}

fn convert_to_rgba8(
    src: &[u8],
    width: u32,
    height: u32,
    color_type: png::ColorType,
) -> Result<Vec<u8>, HostError> {
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| HostError::Icon("pixel count overflow".into()))?;
    let mut out = Vec::with_capacity(pixel_count * 4);
    match color_type {
        png::ColorType::Rgba => {
            if src.len() < pixel_count * 4 {
                return Err(HostError::Icon("truncated rgba png buffer".into()));
            }
            out.extend_from_slice(&src[..pixel_count * 4]);
        }
        png::ColorType::Rgb => {
            if src.len() < pixel_count * 3 {
                return Err(HostError::Icon("truncated rgb png buffer".into()));
            }
            for px in src[..pixel_count * 3].chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            if src.len() < pixel_count * 2 {
                return Err(HostError::Icon("truncated grayscale-alpha png buffer".into()));
            }
            for px in src[..pixel_count * 2].chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            if src.len() < pixel_count {
                return Err(HostError::Icon("truncated grayscale png buffer".into()));
            }
            for &g in &src[..pixel_count] {
                out.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => {
            return Err(HostError::Icon("indexed png was not expanded".into()));
        }
    }
    Ok(out)
}

fn encode_multi_size_ico(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    sizes: &[u32],
) -> Result<Vec<u8>, HostError> {
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for &size in sizes {
        let resized = resize_rgba_square(src_rgba, src_w, src_h, size);
        let image = ico::IconImage::from_rgba_data(size, size, resized);
        let entry = ico::IconDirEntry::encode(&image)
            .map_err(|e| HostError::Icon(format!("ico encode failed for {size}px: {e}")))?;
        dir.add_entry(entry);
    }
    let mut out = Vec::new();
    dir.write(&mut out)
        .map_err(|e| HostError::Icon(format!("ico write failed: {e}")))?;
    Ok(out)
}

/// Resizes an RGBA image to a square canvas using premultiplied-alpha area averaging
/// when downscaling and bilinear filtering when upscaling (letterboxing non-square inputs).
fn resize_rgba_square(src: &[u8], src_w: u32, src_h: u32, dst_size: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_size * dst_size * 4) as usize];
    if src_w == 0 || src_h == 0 || dst_size == 0 {
        return dst;
    }

    let max_dim = src_w.max(src_h) as f32;
    let fit_w = (src_w as f32 / max_dim * dst_size as f32).max(1.0);
    let fit_h = (src_h as f32 / max_dim * dst_size as f32).max(1.0);
    let offset_x = (dst_size as f32 - fit_w) * 0.5;
    let offset_y = (dst_size as f32 - fit_h) * 0.5;

    let scale_x = src_w as f32 / fit_w;
    let scale_y = src_h as f32 / fit_h;

    for dy in 0..dst_size {
        let fy0 = (dy as f32 - offset_y) * scale_y;
        let fy1 = (dy as f32 + 1.0 - offset_y) * scale_y;
        if fy1 <= 0.0 || fy0 >= src_h as f32 {
            continue;
        }
        for dx in 0..dst_size {
            let fx0 = (dx as f32 - offset_x) * scale_x;
            let fx1 = (dx as f32 + 1.0 - offset_x) * scale_x;
            if fx1 <= 0.0 || fx0 >= src_w as f32 {
                continue;
            }

            let rgba = if scale_x >= 1.0 || scale_y >= 1.0 {
                sample_area_premul(src, src_w, src_h, fx0, fy0, fx1, fy1)
            } else {
                sample_bilinear_premul(
                    src,
                    src_w,
                    src_h,
                    ((fx0 + fx1) * 0.5 - 0.5).clamp(0.0, (src_w - 1) as f32),
                    ((fy0 + fy1) * 0.5 - 0.5).clamp(0.0, (src_h - 1) as f32),
                )
            };

            let idx = ((dy * dst_size + dx) * 4) as usize;
            dst[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    dst
}

fn sample_area_premul(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    fx0: f32,
    fy0: f32,
    fx1: f32,
    fy1: f32,
) -> [u8; 4] {
    let x0 = fx0.max(0.0);
    let y0 = fy0.max(0.0);
    let x1 = fx1.min(src_w as f32);
    let y1 = fy1.min(src_h as f32);
    let ix0 = x0.floor() as u32;
    let iy0 = y0.floor() as u32;
    let ix1 = x1.ceil().min(src_w as f32) as u32;
    let iy1 = y1.ceil().min(src_h as f32) as u32;

    let mut r_acc = 0.0f32;
    let mut g_acc = 0.0f32;
    let mut b_acc = 0.0f32;
    let mut a_acc = 0.0f32;
    let mut w_acc = 0.0f32;

    for sy in iy0..iy1 {
        let wy = (y1.min((sy + 1) as f32) - y0.max(sy as f32)).max(0.0);
        for sx in ix0..ix1 {
            let wx = (x1.min((sx + 1) as f32) - x0.max(sx as f32)).max(0.0);
            let w = wx * wy;
            if w <= 0.0 {
                continue;
            }
            let idx = ((sy * src_w + sx) * 4) as usize;
            let a = src[idx + 3] as f32 / 255.0;
            r_acc += (src[idx] as f32 / 255.0) * a * w;
            g_acc += (src[idx + 1] as f32 / 255.0) * a * w;
            b_acc += (src[idx + 2] as f32 / 255.0) * a * w;
            a_acc += a * w;
            w_acc += w;
        }
    }

    unpremul_to_u8(r_acc, g_acc, b_acc, a_acc, w_acc)
}

fn sample_bilinear_premul(src: &[u8], src_w: u32, src_h: u32, fx: f32, fy: f32) -> [u8; 4] {
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(src_w - 1);
    let y1 = (y0 + 1).min(src_h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let coords = [
        (x0, y0, (1.0 - tx) * (1.0 - ty)),
        (x1, y0, tx * (1.0 - ty)),
        (x0, y1, (1.0 - tx) * ty),
        (x1, y1, tx * ty),
    ];

    let mut r_acc = 0.0f32;
    let mut g_acc = 0.0f32;
    let mut b_acc = 0.0f32;
    let mut a_acc = 0.0f32;
    for (sx, sy, w) in coords {
        let idx = ((sy * src_w + sx) * 4) as usize;
        let a = src[idx + 3] as f32 / 255.0;
        r_acc += (src[idx] as f32 / 255.0) * a * w;
        g_acc += (src[idx + 1] as f32 / 255.0) * a * w;
        b_acc += (src[idx + 2] as f32 / 255.0) * a * w;
        a_acc += a * w;
    }

    unpremul_to_u8(r_acc, g_acc, b_acc, a_acc, 1.0)
}

fn unpremul_to_u8(r_acc: f32, g_acc: f32, b_acc: f32, a_acc: f32, w_acc: f32) -> [u8; 4] {
    if w_acc <= 0.0 || a_acc <= 1e-6 {
        return [0, 0, 0, 0];
    }
    let a = (a_acc / w_acc).clamp(0.0, 1.0);
    let r = (r_acc / a_acc).clamp(0.0, 1.0);
    let g = (g_acc / a_acc).clamp(0.0, 1.0);
    let b = (b_acc / a_acc).clamp(0.0, 1.0);
    [
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
        (a * 255.0).round() as u8,
    ]
}

fn generate_fallback_ico(app_id: &str) -> Result<Vec<u8>, HostError> {
    let canvas = draw_terracotta_fictil_arch(app_id, FALLBACK_CANVAS_SIZE);
    encode_multi_size_ico(
        &canvas,
        FALLBACK_CANVAS_SIZE,
        FALLBACK_CANVAS_SIZE,
        ICON_SIZES,
    )
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn hsl_to_rgb(h_deg: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = (h_deg.rem_euclid(360.0)) / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    (r1 + m, g1 + m, b1 + m)
}

fn draw_terracotta_fictil_arch(app_id: &str, size: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let center = s * 0.5;

    // Warm terracotta base (#B84A27 is ~14.5 deg hue, 65% sat, 44% light) with subtle deterministic shift.
    let hash = fnv1a_hash(app_id);
    let hue_offset = ((hash % 29) as f32) - 14.0;
    let base_hue = 14.5 + hue_offset;
    let top_rgb = hsl_to_rgb(base_hue + 4.0, 0.67, 0.49);
    let bot_rgb = hsl_to_rgb(base_hue - 2.0, 0.66, 0.37);
    let cream = (1.0f32, 0.968f32, 0.949f32);

    // Rounded-square background geometry.
    let margin = s * 0.05;
    let half_box = s * 0.5 - margin;
    let corner_r = s * 0.21;

    // Fictil-arch emblem geometry (centered).
    let outer_half_w = s * 0.265;
    let arch_bottom = s * 0.725;
    let arch_spring_y = s * 0.51;
    let inner_half_w = s * 0.135;
    let inner_bottom = s * 0.725;
    let inner_spring_y = s * 0.545;
    let base_half_w = s * 0.325;
    let base_top = s * 0.725;
    let base_bottom = s * 0.79;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;

            let bg_d = sd_rounded_box(px - center, py - center, half_box, half_box, corner_r);
            let bg_alpha = (0.5 - bg_d).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }

            let t = ((py - margin) / (s - 2.0 * margin)).clamp(0.0, 1.0);
            let mut r = top_rgb.0 * (1.0 - t) + bot_rgb.0 * t;
            let mut g = top_rgb.1 * (1.0 - t) + bot_rgb.1 * t;
            let mut b = top_rgb.2 * (1.0 - t) + bot_rgb.2 * t;

            // Outer fictil dome/arch minus inner doorway cutout, plus hearth base bar.
            let outer_d = sd_arch(px - center, py, outer_half_w, arch_spring_y, arch_bottom);
            let inner_d = sd_arch(px - center, py, inner_half_w, inner_spring_y, inner_bottom);
            let shell_d = outer_d.max(-inner_d);

            let hearth_cy = (base_top + base_bottom) * 0.5;
            let hearth_hy = (base_bottom - base_top) * 0.5;
            let hearth_d = sd_rounded_box(px - center, py - hearth_cy, base_half_w, hearth_hy, s * 0.025);

            let emblem_d = shell_d.min(hearth_d);
            let emblem_alpha = (0.5 - emblem_d).clamp(0.0, 1.0);

            if emblem_alpha > 0.0 {
                r = r * (1.0 - emblem_alpha) + cream.0 * emblem_alpha;
                g = g * (1.0 - emblem_alpha) + cream.1 * emblem_alpha;
                b = b * (1.0 - emblem_alpha) + cream.2 * emblem_alpha;
            }

            let idx = ((y * size + x) * 4) as usize;
            pixels[idx] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[idx + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[idx + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[idx + 3] = (bg_alpha * 255.0).round() as u8;
        }
    }

    pixels
}

fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - hx + r;
    let qy = py.abs() - hy + r;
    let out_d = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    let in_d = qx.max(qy).min(0.0);
    out_d + in_d - r
}

fn sd_arch(lx: f32, py: f32, half_w: f32, spring_y: f32, bottom_y: f32) -> f32 {
    let top_circle = (lx * lx + (py - spring_y) * (py - spring_y)).sqrt() - half_w;
    let box_cy = (spring_y + bottom_y) * 0.5;
    let box_hy = (bottom_y - spring_y) * 0.5;
    let lower_rect = sd_rounded_box(lx, py - box_cy, half_w, box_hy, 0.0);
    if py < spring_y {
        top_circle.max(py - bottom_y)
    } else {
        lower_rect.min(top_circle.max(py - bottom_y))
    }
}
