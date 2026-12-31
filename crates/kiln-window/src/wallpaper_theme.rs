use crate::bridge::WindowError;
use image::{ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Maximum wallpaper file size accepted for decoding (32 MiB).
pub const MAX_WALLPAPER_BYTES: u64 = 32 * 1024 * 1024;

const MAX_WALLPAPER_DIMENSION: u32 = 16_384;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const HUE_BUCKET_COUNT: usize = 24;
const MAX_SAMPLE_PIXELS: usize = 16_384;

const LIGHT_SURFACE: [u8; 3] = [0xfb, 0xf7, 0xf2];
const DARK_SURFACE: [u8; 3] = [0x18, 0x14, 0x11];
const INK_LIGHT: [u8; 3] = [0xff, 0xff, 0xff];
const INK_DARK: [u8; 3] = [0x1b, 0x12, 0x0d];
const WARM_CLAY_BASE: [u8; 3] = [0xc2, 0x6d, 0x4a];

const MIN_TEXT_CONTRAST: f64 = 4.55;
const MIN_BORDER_CONTRAST: f64 = 3.05;

/// Origin of a computed [`WallpaperThemeTokens`] palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeTokenSource {
    Wallpaper,
    DwmAccent,
    WarmClayFallback,
}

/// WCAG-clamped dynamic glass color tokens derived from the desktop wallpaper or fallback palette.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WallpaperThemeTokens {
    pub source: ThemeTokenSource,
    pub accent_light: String,
    pub accent_dark: String,
    pub accent_hover_light: String,
    pub accent_hover_dark: String,
    pub accent_soft_light: String,
    pub accent_soft_dark: String,
    pub accent_ink_light: String,
    pub accent_ink_dark: String,
    pub glass_tint_light: String,
    pub glass_tint_dark: String,
    pub border_tint_light: String,
    pub border_tint_dark: String,
    pub sampled_rgb: Option<[u8; 3]>,
}

fn srgb_to_linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(rgb: [u8; 3]) -> f64 {
    0.2126 * srgb_to_linear(rgb[0])
        + 0.7152 * srgb_to_linear(rgb[1])
        + 0.0722 * srgb_to_linear(rgb[2])
}

/// Computes the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two sRGB colors.
pub fn contrast_ratio(fg: [u8; 3], bg: [u8; 3]) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (lighter + 0.05) / (darker + 0.05)
}

fn rgb_to_hsl(rgb: [u8; 3]) -> (f64, f64, f64) {
    let r = f64::from(rgb[0]) / 255.0;
    let g = f64::from(rgb[1]) / 255.0;
    let b = f64::from(rgb[2]) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let l = (max + min) * 0.5;

    if delta <= f64::EPSILON {
        return (0.0, 0.0, l);
    }

    let s = if l < 0.5 {
        delta / (max + min)
    } else {
        delta / (2.0 - max - min)
    };
    let h = if (max - r).abs() <= f64::EPSILON {
        ((g - b) / delta).rem_euclid(6.0) * 60.0
    } else if (max - g).abs() <= f64::EPSILON {
        (((b - r) / delta) + 2.0) * 60.0
    } else {
        (((r - g) / delta) + 4.0) * 60.0
    };
    (h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hue_to_rgb(p: f64, q: f64, t: f64) -> f64 {
    let t = t.rem_euclid(1.0);
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [u8; 3] {
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    if s <= f64::EPSILON {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return [v, v, v];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let h_norm = h.rem_euclid(360.0) / 360.0;
    let r = hue_to_rgb(p, q, h_norm + 1.0 / 3.0);
    let g = hue_to_rgb(p, q, h_norm);
    let b = hue_to_rgb(p, q, h_norm - 1.0 / 3.0);
    [
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t_b: f64) -> [u8; 3] {
    let t = t_b.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        (f64::from(x) * (1.0 - t) + f64::from(y) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [mix(a[0], b[0]), mix(a[1], b[1]), mix(a[2], b[2])]
}

fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn format_rgba(rgb: [u8; 3], alpha: f64) -> String {
    format!("rgba({}, {}, {}, {:.2})", rgb[0], rgb[1], rgb[2], alpha)
}

fn pick_best_ink(accent: [u8; 3]) -> ([u8; 3], &'static str) {
    if contrast_ratio(INK_LIGHT, accent) >= contrast_ratio(INK_DARK, accent) {
        (INK_LIGHT, "#ffffff")
    } else {
        (INK_DARK, "#1b120d")
    }
}

fn clamp_lightness_darker<F>(h: f64, s: f64, start_l: f64, satisfies: F) -> ([u8; 3], f64)
where
    F: Fn([u8; 3]) -> bool,
{
    let initial = hsl_to_rgb(h, s, start_l);
    if satisfies(initial) {
        return (initial, start_l);
    }
    let mut lo = 0.0;
    let mut hi = start_l.clamp(0.0, 1.0);
    let mut best = hsl_to_rgb(h, s, 0.0);
    let mut best_l = 0.0;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        let candidate = hsl_to_rgb(h, s, mid);
        if satisfies(candidate) {
            best = candidate;
            best_l = mid;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (best, best_l)
}

fn clamp_lightness_lighter<F>(h: f64, s: f64, start_l: f64, satisfies: F) -> ([u8; 3], f64)
where
    F: Fn([u8; 3]) -> bool,
{
    let initial = hsl_to_rgb(h, s, start_l);
    if satisfies(initial) {
        return (initial, start_l);
    }
    let mut lo = start_l.clamp(0.0, 1.0);
    let mut hi = 1.0;
    let mut best = hsl_to_rgb(h, s, 1.0);
    let mut best_l = 1.0;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        let candidate = hsl_to_rgb(h, s, mid);
        if satisfies(candidate) {
            best = candidate;
            best_l = mid;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    (best, best_l)
}

fn hsv_saturation_and_value(rgb: [u8; 3]) -> (f64, f64, f64) {
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    let min_c = rgb[0].min(rgb[1]).min(rgb[2]);
    let chroma = f64::from(max_c - min_c) / 255.0;
    let value = f64::from(max_c) / 255.0;
    let s_hsv = if value > 0.0 { chroma / value } else { 0.0 };
    (s_hsv, value, chroma)
}

/// Computes light and dark dynamic glass tokens from an RGB seed color with WCAG 2.1 clamping.
pub fn compute_theme_tokens_from_rgb(
    rgb: [u8; 3],
    source: ThemeTokenSource,
) -> WallpaperThemeTokens {
    let (h, _raw_hsl_s, raw_l) = rgb_to_hsl(rgb);
    let (s_hsv, _value, chroma) = hsv_saturation_and_value(rgb);
    let accent_s = if s_hsv < 0.08 || chroma < 0.04 {
        0.0
    } else {
        s_hsv.clamp(0.28, 0.68)
    };
    let border_s = accent_s * 0.65;

    let (accent_light_rgb, accent_light_l) =
        clamp_lightness_darker(h, accent_s, raw_l.clamp(0.22, 0.44), |c| {
            let (ink, _) = pick_best_ink(c);
            contrast_ratio(c, LIGHT_SURFACE) >= MIN_TEXT_CONTRAST
                && contrast_ratio(ink, c) >= MIN_TEXT_CONTRAST
        });
    let (_, accent_ink_light) = pick_best_ink(accent_light_rgb);
    let accent_hover_light_rgb = hsl_to_rgb(h, accent_s, (accent_light_l - 0.05).max(0.0));

    let (accent_dark_rgb, accent_dark_l) =
        clamp_lightness_lighter(h, accent_s, raw_l.clamp(0.56, 0.74), |c| {
            let (ink, _) = pick_best_ink(c);
            contrast_ratio(c, DARK_SURFACE) >= MIN_TEXT_CONTRAST
                && contrast_ratio(ink, c) >= MIN_TEXT_CONTRAST
        });
    let (_, accent_ink_dark) = pick_best_ink(accent_dark_rgb);
    let accent_hover_dark_rgb = hsl_to_rgb(h, accent_s, (accent_dark_l + 0.07).min(1.0));

    let (border_light_rgb, _) = clamp_lightness_darker(h, border_s, raw_l.clamp(0.30, 0.50), |c| {
        contrast_ratio(c, LIGHT_SURFACE) >= MIN_BORDER_CONTRAST
    });
    let (border_dark_rgb, _) = clamp_lightness_lighter(h, border_s, raw_l.clamp(0.50, 0.70), |c| {
        contrast_ratio(c, DARK_SURFACE) >= MIN_BORDER_CONTRAST
    });

    let accent_soft_light_rgb = mix_rgb(LIGHT_SURFACE, accent_light_rgb, 0.12);
    let accent_soft_dark_rgb = mix_rgb(DARK_SURFACE, accent_dark_rgb, 0.18);
    let glass_light_rgb = mix_rgb(LIGHT_SURFACE, accent_light_rgb, 0.10);
    let glass_dark_rgb = mix_rgb(DARK_SURFACE, accent_dark_rgb, 0.12);

    WallpaperThemeTokens {
        source,
        accent_light: format_hex(accent_light_rgb),
        accent_dark: format_hex(accent_dark_rgb),
        accent_hover_light: format_hex(accent_hover_light_rgb),
        accent_hover_dark: format_hex(accent_hover_dark_rgb),
        accent_soft_light: format_hex(accent_soft_light_rgb),
        accent_soft_dark: format_hex(accent_soft_dark_rgb),
        accent_ink_light: accent_ink_light.into(),
        accent_ink_dark: accent_ink_dark.into(),
        glass_tint_light: format_rgba(glass_light_rgb, 0.72),
        glass_tint_dark: format_rgba(glass_dark_rgb, 0.74),
        border_tint_light: format_hex(border_light_rgb),
        border_tint_dark: format_hex(border_dark_rgb),
        sampled_rgb: Some(rgb),
    }
}

/// Returns AppKiln's built-in warm clay fallback palette.
pub fn warm_clay_fallback_tokens() -> WallpaperThemeTokens {
    let mut tokens =
        compute_theme_tokens_from_rgb(WARM_CLAY_BASE, ThemeTokenSource::WarmClayFallback);
    tokens.sampled_rgb = None;
    tokens
}

/// Extracts a representative dominant chromatic RGB color from an RGBA8 pixel buffer.
///
/// Returns `None` when dimensions are invalid, the buffer is truncated, or no chromatic pixels
/// remain after filtering transparent, near-gray, near-black, and near-white samples.
pub fn extract_dominant_rgb_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<[u8; 3]> {
    if width == 0 || height == 0 {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let required_bytes = pixel_count.checked_mul(4)?;
    if rgba.len() < required_bytes {
        return None;
    }

    let stride = (pixel_count / MAX_SAMPLE_PIXELS).max(1);
    let mut weights = [0.0f64; HUE_BUCKET_COUNT];
    let mut sum_r = [0.0f64; HUE_BUCKET_COUNT];
    let mut sum_g = [0.0f64; HUE_BUCKET_COUNT];
    let mut sum_b = [0.0f64; HUE_BUCKET_COUNT];

    for idx in (0..pixel_count).step_by(stride) {
        let base = idx * 4;
        let r = rgba[base];
        let g = rgba[base + 1];
        let b = rgba[base + 2];
        let a = rgba[base + 3];
        if a < 128 {
            continue;
        }

        let (h, _s_hsl, l) = rgb_to_hsl([r, g, b]);
        let (s_hsv, value, _chroma) = hsv_saturation_and_value([r, g, b]);
        if s_hsv < 0.14 || value < 0.12 || (value > 0.96 && s_hsv < 0.25) {
            continue;
        }

        let bucket = ((h / 360.0) * HUE_BUCKET_COUNT as f64)
            .floor()
            .clamp(0.0, (HUE_BUCKET_COUNT - 1) as f64) as usize;
        let weight = s_hsv * (1.0 - (2.0 * l - 1.0).abs()).max(0.15);
        weights[bucket] += weight;
        sum_r[bucket] += f64::from(r) * weight;
        sum_g[bucket] += f64::from(g) * weight;
        sum_b[bucket] += f64::from(b) * weight;
    }

    let (best_bucket, best_weight) = weights
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if best_weight <= 0.0 {
        return None;
    }

    Some([
        (sum_r[best_bucket] / best_weight)
            .round()
            .clamp(0.0, 255.0) as u8,
        (sum_g[best_bucket] / best_weight)
            .round()
            .clamp(0.0, 255.0) as u8,
        (sum_b[best_bucket] / best_weight)
            .round()
            .clamp(0.0, 255.0) as u8,
    ])
}

fn validate_regular_non_reparse_file(meta: &fs::Metadata, path: &Path) -> Result<(), WindowError> {
    if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
    {
        return Err(WindowError::Bridge(format!(
            "wallpaper path must not be a symlink or reparse point: {}",
            path.display()
        )));
    }
    if !meta.file_type().is_file() {
        return Err(WindowError::Bridge(format!(
            "wallpaper path is not a regular file: {}",
            path.display()
        )));
    }
    let len = meta.len();
    if len == 0 {
        return Err(WindowError::Bridge(format!(
            "wallpaper file is empty: {}",
            path.display()
        )));
    }
    if len > MAX_WALLPAPER_BYTES {
        return Err(WindowError::Bridge(format!(
            "wallpaper file size {len} exceeds limit {MAX_WALLPAPER_BYTES}"
        )));
    }
    Ok(())
}

/// Safely reads and decodes a local PNG/JPEG/BMP wallpaper file into theme tokens.
///
/// Rejects symlinks/reparse points, directories, corrupt headers, unsupported formats, and files
/// exceeding [`MAX_WALLPAPER_BYTES`]. Valid monochrome/grayscale images return
/// `Ok(warm_clay_fallback_tokens())`.
pub fn sample_wallpaper_file(path: &Path) -> Result<WallpaperThemeTokens, WindowError> {
    let link_meta = fs::symlink_metadata(path).map_err(|err| {
        WindowError::Bridge(format!(
            "failed to inspect wallpaper '{}': {err}",
            path.display()
        ))
    })?;
    validate_regular_non_reparse_file(&link_meta, path)?;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|err| {
            WindowError::Bridge(format!(
                "failed to open wallpaper '{}': {err}",
                path.display()
            ))
        })?;
    let file_meta = file.metadata().map_err(|err| {
        WindowError::Bridge(format!(
            "failed to inspect opened wallpaper '{}': {err}",
            path.display()
        ))
    })?;
    validate_regular_non_reparse_file(&file_meta, path)?;

    let capacity = file_meta.len().min(MAX_WALLPAPER_BYTES) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    file.take(MAX_WALLPAPER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            WindowError::Bridge(format!(
                "failed to read wallpaper '{}': {err}",
                path.display()
            ))
        })?;
    if bytes.len() as u64 > MAX_WALLPAPER_BYTES {
        return Err(WindowError::Bridge(format!(
            "wallpaper file exceeds limit {MAX_WALLPAPER_BYTES}"
        )));
    }

    let mut reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|err| WindowError::Bridge(format!("failed to detect wallpaper format: {err}")))?;
    match reader.format() {
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Bmp) => {}
        other => {
            return Err(WindowError::Bridge(format!(
                "unsupported wallpaper format: {other:?}"
            )));
        }
    }

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_WALLPAPER_DIMENSION);
    limits.max_image_height = Some(MAX_WALLPAPER_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let decoded = reader
        .decode()
        .map_err(|err| WindowError::Bridge(format!("failed to decode wallpaper image: {err}")))?;
    let sampled = if decoded.width() > 128 || decoded.height() > 128 {
        decoded.thumbnail(128, 128).to_rgba8()
    } else {
        decoded.to_rgba8()
    };

    match extract_dominant_rgb_from_rgba(sampled.as_raw(), sampled.width(), sampled.height()) {
        Some(rgb) => Ok(compute_theme_tokens_from_rgb(
            rgb,
            ThemeTokenSource::Wallpaper,
        )),
        None => Ok(warm_clay_fallback_tokens()),
    }
}

fn query_system_wallpaper_path() -> Option<String> {
    let mut buf = [0u16; 1024];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if len == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len]);
    if path.trim().is_empty() {
        None
    } else {
        Some(path)
    }
}

fn query_dwm_colorization_rgb() -> Option<[u8; 3]> {
    let mut color = 0u32;
    let mut opaque_blend = windows::Win32::Foundation::BOOL(0);
    unsafe { DwmGetColorizationColor(&mut color, &mut opaque_blend) }.ok()?;
    Some([(color >> 16) as u8, (color >> 8) as u8, color as u8])
}

/// Samples the current Windows desktop wallpaper theme, falling back to the DWM accent color and
/// finally AppKiln's warm clay palette.
///
/// This function performs blocking Win32 and image decoding I/O; call it off Tokio async workers.
pub fn sample_system_wallpaper_theme() -> WallpaperThemeTokens {
    if let Some(wallpaper_path) = query_system_wallpaper_path() {
        if let Ok(tokens) = sample_wallpaper_file(Path::new(&wallpaper_path)) {
            if tokens.source == ThemeTokenSource::Wallpaper {
                return tokens;
            }
        }
    }

    if let Some(rgb) = query_dwm_colorization_rgb() {
        return compute_theme_tokens_from_rgb(rgb, ThemeTokenSource::DwmAccent);
    }

    warm_clay_fallback_tokens()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::fs::{self, File};
    use tempfile::tempdir;

    const LIGHT_BG: [u8; 3] = [0xfb, 0xf7, 0xf2];
    const DARK_BG: [u8; 3] = [0x18, 0x14, 0x11];

    fn parse_hex(hex: &str) -> [u8; 3] {
        let stripped = hex.strip_prefix('#').expect("hex color must start with #");
        assert_eq!(stripped.len(), 6, "expected #RRGGBB, got {hex}");
        let r = u8::from_str_radix(&stripped[0..2], 16).unwrap();
        let g = u8::from_str_radix(&stripped[2..4], 16).unwrap();
        let b = u8::from_str_radix(&stripped[4..6], 16).unwrap();
        [r, g, b]
    }

    fn assert_tokens_meet_wcag(tokens: &WallpaperThemeTokens) {
        let accent_light = parse_hex(&tokens.accent_light);
        let accent_dark = parse_hex(&tokens.accent_dark);
        let ink_light = parse_hex(&tokens.accent_ink_light);
        let ink_dark = parse_hex(&tokens.accent_ink_dark);
        let border_light = parse_hex(&tokens.border_tint_light);
        let border_dark = parse_hex(&tokens.border_tint_dark);

        assert!(
            tokens.accent_ink_light == "#ffffff" || tokens.accent_ink_light == "#1b120d",
            "unexpected light ink: {}",
            tokens.accent_ink_light
        );
        assert!(
            tokens.accent_ink_dark == "#ffffff" || tokens.accent_ink_dark == "#1b120d",
            "unexpected dark ink: {}",
            tokens.accent_ink_dark
        );
        assert!(
            tokens.glass_tint_light.starts_with("rgba(") && tokens.glass_tint_light.ends_with(')'),
            "unexpected glass_tint_light: {}",
            tokens.glass_tint_light
        );
        assert!(
            tokens.glass_tint_dark.starts_with("rgba(") && tokens.glass_tint_dark.ends_with(')'),
            "unexpected glass_tint_dark: {}",
            tokens.glass_tint_dark
        );

        assert!(
            contrast_ratio(accent_light, LIGHT_BG) >= 4.5,
            "accent_light {} vs #fbf7f2 = {:.2}",
            tokens.accent_light,
            contrast_ratio(accent_light, LIGHT_BG)
        );
        assert!(
            contrast_ratio(accent_dark, DARK_BG) >= 4.5,
            "accent_dark {} vs #181411 = {:.2}",
            tokens.accent_dark,
            contrast_ratio(accent_dark, DARK_BG)
        );
        assert!(
            contrast_ratio(ink_light, accent_light) >= 4.5,
            "accent_ink_light {} vs accent_light {} = {:.2}",
            tokens.accent_ink_light,
            tokens.accent_light,
            contrast_ratio(ink_light, accent_light)
        );
        assert!(
            contrast_ratio(ink_dark, accent_dark) >= 4.5,
            "accent_ink_dark {} vs accent_dark {} = {:.2}",
            tokens.accent_ink_dark,
            tokens.accent_dark,
            contrast_ratio(ink_dark, accent_dark)
        );
        assert!(
            contrast_ratio(border_light, LIGHT_BG) >= 3.0,
            "border_tint_light {} vs #fbf7f2 = {:.2}",
            tokens.border_tint_light,
            contrast_ratio(border_light, LIGHT_BG)
        );
        assert!(
            contrast_ratio(border_dark, DARK_BG) >= 3.0,
            "border_tint_dark {} vs #181411 = {:.2}",
            tokens.border_tint_dark,
            contrast_ratio(border_dark, DARK_BG)
        );
    }

    #[test]
    fn wcag_contrast_clamps_extreme_colors_in_light_and_dark_modes() {
        let samples = [
            [255, 255, 255],
            [0, 0, 0],
            [128, 128, 128],
            [255, 0, 0],
            [255, 255, 0],
            [0, 255, 255],
            [255, 182, 193],
        ];
        for rgb in samples {
            let tokens = compute_theme_tokens_from_rgb(rgb, ThemeTokenSource::Wallpaper);
            assert_eq!(tokens.source, ThemeTokenSource::Wallpaper);
            assert_eq!(tokens.sampled_rgb, Some(rgb));
            assert_tokens_meet_wcag(&tokens);
        }

        let fallback = warm_clay_fallback_tokens();
        assert_eq!(fallback.source, ThemeTokenSource::WarmClayFallback);
        assert_eq!(fallback.sampled_rgb, None);
        assert_tokens_meet_wcag(&fallback);
        assert!((contrast_ratio([255, 255, 255], [0, 0, 0]) - 21.0).abs() < 0.01);
    }

    #[test]
    fn sample_wallpaper_file_decodes_png_jpeg_bmp_and_rejects_oversized_or_corrupt() {
        let dir = tempdir().unwrap();

        let img = RgbaImage::from_pixel(16, 16, Rgba([34, 139, 178, 255]));
        for (ext, format) in [
            ("png", ImageFormat::Png),
            ("jpg", ImageFormat::Jpeg),
            ("bmp", ImageFormat::Bmp),
        ] {
            let path = dir.path().join(format!("sample.{ext}"));
            let mut file = File::create(&path).unwrap();
            let dyn_img = image::DynamicImage::ImageRgba8(img.clone());
            if format == ImageFormat::Jpeg {
                dyn_img.to_rgb8().write_to(&mut file, format).unwrap();
            } else {
                dyn_img.write_to(&mut file, format).unwrap();
            }
            drop(file);

            let tokens = sample_wallpaper_file(&path).unwrap();
            assert_eq!(tokens.source, ThemeTokenSource::Wallpaper);
            assert!(tokens.sampled_rgb.is_some());
            assert_tokens_meet_wcag(&tokens);
        }

        // Pure gray monochrome image succeeds and falls back to WarmClayFallback.
        let gray = RgbaImage::from_pixel(16, 16, Rgba([120, 120, 120, 255]));
        let gray_path = dir.path().join("gray.png");
        gray.save(&gray_path).unwrap();
        let gray_tokens = sample_wallpaper_file(&gray_path).unwrap();
        assert_eq!(gray_tokens.source, ThemeTokenSource::WarmClayFallback);
        assert_eq!(gray_tokens, warm_clay_fallback_tokens());

        // Corrupt bytes fail cleanly.
        let corrupt_path = dir.path().join("corrupt.png");
        fs::write(&corrupt_path, b"\x89PNG\r\n\x1a\nnot-a-valid-png").unwrap();
        assert!(sample_wallpaper_file(&corrupt_path).is_err());

        // Oversized (> 32 MiB) sparse file fails cleanly without reading it all.
        let oversized_path = dir.path().join("huge.png");
        let huge = File::create(&oversized_path).unwrap();
        huge.set_len(MAX_WALLPAPER_BYTES + 1).unwrap();
        drop(huge);
        assert!(sample_wallpaper_file(&oversized_path).is_err());
    }

    #[test]
    fn sample_wallpaper_file_rejects_reparse_or_directory() {
        let dir = tempdir().unwrap();
        assert!(sample_wallpaper_file(dir.path()).is_err());

        let target_dir = dir.path().join("target_dir");
        fs::create_dir(&target_dir).unwrap();
        let junction_path = dir.path().join("junction_link");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_path.to_string_lossy(),
                &target_dir.to_string_lossy(),
            ])
            .output()
            .expect("cmd mklink /J should run");
        assert!(status.status.success(), "mklink /J failed: {:?}", status);
        assert!(sample_wallpaper_file(&junction_path).is_err());

        // File symlink may require Developer Mode/elevation on some Windows hosts; test when allowed.
        let real_file = dir.path().join("real.png");
        RgbaImage::from_pixel(4, 4, Rgba([20, 120, 200, 255]))
            .save(&real_file)
            .unwrap();
        let sym_file = dir.path().join("sym.png");
        if std::os::windows::fs::symlink_file(&real_file, &sym_file).is_ok() {
            assert!(sample_wallpaper_file(&sym_file).is_err());
        }
    }

    #[test]
    fn off_white_noise_returns_none_and_stays_neutral_while_soft_pink_is_preserved() {
        let off_white = RgbaImage::from_pixel(16, 16, Rgba([255, 254, 253, 255]));
        assert_eq!(
            extract_dominant_rgb_from_rgba(
                off_white.as_raw(),
                off_white.width(),
                off_white.height()
            ),
            None
        );

        let soft_pink = RgbaImage::from_pixel(16, 16, Rgba([255, 182, 193, 255]));
        assert_eq!(
            extract_dominant_rgb_from_rgba(
                soft_pink.as_raw(),
                soft_pink.width(),
                soft_pink.height()
            ),
            Some([255, 182, 193])
        );

        for near_neutral in [[255, 254, 253], [2, 1, 0]] {
            let tokens = compute_theme_tokens_from_rgb(near_neutral, ThemeTokenSource::Wallpaper);
            assert_tokens_meet_wcag(&tokens);
            for hex in [
                &tokens.accent_light,
                &tokens.accent_dark,
                &tokens.border_tint_light,
                &tokens.border_tint_dark,
            ] {
                let [r, g, b] = parse_hex(hex);
                let (s_hsv, _, _) = hsv_saturation_and_value([r, g, b]);
                assert!(
                    s_hsv < 0.05,
                    "expected low saturation for {near_neutral:?}, got {hex} (s_hsv={s_hsv:.3})"
                );
            }
        }
    }
}
