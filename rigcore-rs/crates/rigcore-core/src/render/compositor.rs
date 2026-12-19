use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use image::GenericImageView;

use crate::telemetry::TelemetrySnapshot;
use crate::theme::{CropRect, DisplayImageInfo, DisplayTextInfo, SchemeConfig};

struct CachedOverlay {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

#[derive(Debug, Clone)]
struct CachedTextMask {
    offset_x: i32,
    offset_y: i32,
    width: usize,
    height: usize,
    alpha: Vec<u8>,
}

type TextCacheKey = (String, String, bool, u32);

pub struct FrameCompositor {
    canvas_bgra: Vec<u8>,
    panel_bgra: Vec<u8>,
    fonts: HashMap<String, FontArc>,
    default_font: Option<FontArc>,
    overlays: HashMap<String, CachedOverlay>,
    text_cache: HashMap<TextCacheKey, CachedTextMask>,
}

impl FrameCompositor {
    pub fn new() -> Self {
        let mut fonts = HashMap::new();
        let default_font = load_default_windows_font(&mut fonts);
        Self {
            canvas_bgra: Vec::new(),
            panel_bgra: Vec::new(),
            fonts,
            default_font,
            overlays: HashMap::new(),
            text_cache: HashMap::new(),
        }
    }

    pub fn canvas_buf_mut(&mut self) -> &mut Vec<u8> {
        &mut self.canvas_bgra
    }

    /// Composite background frame + `DisplayImages` + `DisplayTexts` at `canvas_w × canvas_h`.
    /// Returns slice of length `canvas_w * canvas_h * 4` in BGRA8888.
    pub fn render_canvas(
        &mut self,
        bg_frame: Option<(&[u8], u32, u32)>,
        theme: &SchemeConfig,
        canvas_w: u32,
        canvas_h: u32,
        telemetry: &TelemetrySnapshot,
        brightness_pct: u8,
    ) -> &[u8] {
        let total = (canvas_w * canvas_h * 4) as usize;
        self.canvas_bgra.resize(total, 0);

        if let Some((src, sw, sh)) = bg_frame {
            blit_scaled_bgra(
                src,
                sw,
                sh,
                &mut self.canvas_bgra,
                canvas_w,
                canvas_h,
                theme.fill_mode,
                theme.crop_area,
            );
        } else {
            // Clean dark slate background if no media loaded yet
            for px in self.canvas_bgra.chunks_exact_mut(4) {
                px[0] = 24;
                px[1] = 20;
                px[2] = 18;
                px[3] = 255;
            }
        }

        self.render_overlays_on_canvas(theme, canvas_w, canvas_h, telemetry, brightness_pct)
    }

    /// Composite `DisplayImages` + cached `DisplayTexts` directly over the current `canvas_bgra` buffer.
    /// Used on the zero-copy 1:1 path where media decodes directly into `canvas_buf_mut()`.
    pub fn render_overlays_on_canvas(
        &mut self,
        theme: &SchemeConfig,
        canvas_w: u32,
        canvas_h: u32,
        telemetry: &TelemetrySnapshot,
        brightness_pct: u8,
    ) -> &[u8] {
        let total = (canvas_w * canvas_h * 4) as usize;
        if self.canvas_bgra.len() != total {
            self.canvas_bgra.resize(total, 0);
        }

        // Draw DisplayImages sorted by ZIndex
        let mut imgs: Vec<&DisplayImageInfo> = theme.display_images.iter().collect();
        imgs.sort_by_key(|i| i.z_index);
        for img_info in imgs {
            let Some(ref path_str) = img_info.image_file_name else {
                continue;
            };
            if !self.overlays.contains_key(path_str) {
                if let Some(ov) = load_overlay_image(Path::new(path_str)) {
                    self.overlays.insert(path_str.clone(), ov);
                }
            }
            if let Some(ov) = self.overlays.get(path_str) {
                blend_overlay(
                    &mut self.canvas_bgra,
                    canvas_w,
                    canvas_h,
                    &ov.bgra,
                    ov.width,
                    ov.height,
                    img_info.left.round() as i32,
                    img_info.top.round() as i32,
                    img_info.width.round().max(1.0) as u32,
                    img_info.height.round().max(1.0) as u32,
                );
            }
        }

        // Draw DisplayTexts sorted by ZIndex (backed by bitmap alpha cache)
        let mut texts: Vec<&DisplayTextInfo> = theme.display_texts.iter().collect();
        texts.sort_by_key(|t| t.z_index);
        for t in texts {
            let rendered = format_display_text(t, telemetry, brightness_pct);
            if rendered.is_empty() {
                continue;
            }
            let color = parse_color(&t.color);
            let size_px = t.font_size.max(8.0) as f32;
            let size_key = (size_px * 10.0).round() as u32;
            let font_key = t.font_name.to_ascii_lowercase();
            let cache_key: TextCacheKey = (rendered.clone(), font_key, t.bold, size_key);

            if !self.text_cache.contains_key(&cache_key) {
                if let Some(font) = self.resolve_font(&t.font_name, t.bold).cloned() {
                    let mask = rasterize_text_mask(&font, &rendered, size_px, t.bold);
                    if self.text_cache.len() > 64 {
                        self.text_cache.clear();
                    }
                    self.text_cache.insert(cache_key.clone(), mask);
                }
            }

            if let Some(mask) = self.text_cache.get(&cache_key) {
                blit_text_mask_bgra(
                    &mut self.canvas_bgra,
                    canvas_w,
                    canvas_h,
                    mask,
                    t.left.round() as i32,
                    t.top.round() as i32,
                    color,
                );
            }
        }

        &self.canvas_bgra
    }

    /// Rotate `canvas_bgra` (`canvas_w × canvas_h`) by `rotation_deg` (`0, 90, 180, 270`) into `panel_bgra`.
    pub fn rotate_canvas_to_panel(
        &mut self,
        canvas_w: u32,
        canvas_h: u32,
        rotation_deg: u16,
    ) -> (&[u8], u32, u32) {
        let deg = rotation_deg % 360;
        let (pw, ph) = if deg == 90 || deg == 270 {
            (canvas_h, canvas_w)
        } else {
            (canvas_w, canvas_h)
        };
        rotate_bgra_into(&self.canvas_bgra, canvas_w, canvas_h, deg, &mut self.panel_bgra);
        (&self.panel_bgra, pw, ph)
    }

    pub fn canvas_slice(&self) -> &[u8] {
        &self.canvas_bgra
    }

    fn resolve_font(&mut self, font_name: &str, bold: bool) -> Option<&FontArc> {
        let key = format!("{}|{}", font_name.to_ascii_lowercase(), bold);
        if !self.fonts.contains_key(&key) {
            if let Some(loaded) = try_load_windows_font(font_name, bold) {
                self.fonts.insert(key.clone(), loaded);
            }
        }
        self.fonts
            .get(&key)
            .or_else(|| {
                let fallback_key = if bold { "__default_bold" } else { "__default" };
                self.fonts.get(fallback_key)
            })
            .or(self.default_font.as_ref())
    }
}

impl Default for FrameCompositor {
    fn default() -> Self {
        Self::new()
    }
}

pub fn format_display_text(
    info: &DisplayTextInfo,
    telemetry: &TelemetrySnapshot,
    brightness_pct: u8,
) -> String {
    match telemetry.format_key(&info.text_type, brightness_pct) {
        Some(val) => {
            let unit = if val == "--" { "" } else { unit_suffix(&info.text_type) };
            let value_with_unit = format!("{val}{unit}");
            if info.text.contains("{value}") {
                return info.text.replace("{value}", &value_with_unit);
            }
            let trimmed = info.text.trim();
            let is_legacy_number_placeholder =
                !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit() || c == '.');
            if info.is_show_title && !trimmed.is_empty() && !is_legacy_number_placeholder {
                if info.text.ends_with(char::is_whitespace) {
                    format!("{}{}", info.text, value_with_unit)
                } else {
                    format!("{} {}", info.text, value_with_unit)
                }
            } else {
                value_with_unit
            }
        }
        None => info.text.clone(),
    }
}

fn unit_suffix(text_type: &str) -> &'static str {
    match text_type {
        "CPUTemp" | "CPUT" | "GPUTemp" | "GPUT" | "GPUHotspot" | "MemoryTemp" | "RAMTemp"
        | "VRMTemp" | "DiskTemp" | "DiskTemp2" => "°C",
        "CPULoad" | "CpuUsage" | "CpuUse" | "GPULoad" | "GpuUsage" | "GPUMemoryLoad"
        | "MemoryUsage" | "MemoryUseInt" | "DiskCUsed" | "HardDiskUsed" | "Volume"
        | "Brightness" => "%",
        "CPUPower" | "GPUPower" => "W",
        "CpuFrequency" | "GpuFrequency" | "MemoryFrequency" | "RealMemoryFrequency" => "MHz",
        "CpuVoltage" | "GpuVoltage" => "V",
        "CPUFan" | "SYSFAN" | "CaseFan" => " RPM",
        _ => "",
    }
}

fn blit_scaled_bgra(
    src: &[u8],
    sw: u32,
    sh: u32,
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    fill_mode: i32,
    crop: CropRect,
) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }

    let (cx, cy, cw, ch) = if crop.width > 0 && crop.height > 0 {
        (
            crop.x.max(0) as u32,
            crop.y.max(0) as u32,
            (crop.width as u32).min(sw),
            (crop.height as u32).min(sh),
        )
    } else {
        (0, 0, sw, sh)
    };
    if cw == 0 || ch == 0 {
        return;
    }

    // Fast 1:1 copy when dimensions and crop match exactly
    if cx == 0 && cy == 0 && cw == sw && ch == sh && sw == dw && sh == dh {
        let len = (dw * dh * 4) as usize;
        dst[..len].copy_from_slice(&src[..len]);
        return;
    }

    // Calculate source viewport mapping based on FillMode: 0=Stretch, 1=Cover, 2=Contain
    let (src_x0, src_y0, src_span_w, src_span_h) = match fill_mode {
        1 => {
            // Cover (aspect fill)
            let target_ratio = dw as f32 / dh as f32;
            let src_ratio = cw as f32 / ch as f32;
            if src_ratio > target_ratio {
                let used_w = ch as f32 * target_ratio;
                let off_x = (cw as f32 - used_w) * 0.5;
                (cx as f32 + off_x, cy as f32, used_w, ch as f32)
            } else {
                let used_h = cw as f32 / target_ratio;
                let off_y = (ch as f32 - used_h) * 0.5;
                (cx as f32, cy as f32 + off_y, cw as f32, used_h)
            }
        }
        _ => (cx as f32, cy as f32, cw as f32, ch as f32),
    };

    // Fast nearest-neighbor with precomputed X map (sub-millisecond at 1920x462)
    let mut x_map = Vec::with_capacity(dw as usize);
    for x in 0..dw {
        let sx = (src_x0 + (x as f32 + 0.5) * src_span_w / dw as f32) as u32;
        x_map.push((sx.min(sw - 1) * 4) as usize);
    }

    let dst_row_bytes = (dw * 4) as usize;
    let src_row_bytes = (sw * 4) as usize;

    for y in 0..dh {
        let sy = (src_y0 + (y as f32 + 0.5) * src_span_h / dh as f32) as u32;
        let src_row = (sy.min(sh - 1) as usize) * src_row_bytes;
        let dst_row = (y as usize) * dst_row_bytes;

        for (x, &sx_off) in x_map.iter().enumerate() {
            let s = src_row + sx_off;
            let d = dst_row + x * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

pub fn rotate_bgra_into(src: &[u8], w: u32, h: u32, deg: u16, dst: &mut Vec<u8>) {
    let w = w as usize;
    let h = h as usize;
    let total = w * h * 4;
    dst.resize(total, 0);
    if src.len() < total || w == 0 || h == 0 {
        return;
    }

    match deg % 360 {
        0 => {
            dst[..total].copy_from_slice(&src[..total]);
        }
        90 => {
            // 90° clockwise with 32×32 cache-blocked tiling: (x, y) -> (dx = h - 1 - y, dy = x)
            const TILE: usize = 32;
            let dst_w = h;
            for by in (0..h).step_by(TILE) {
                let y_end = (by + TILE).min(h);
                for bx in (0..w).step_by(TILE) {
                    let x_end = (bx + TILE).min(w);
                    for y in by..y_end {
                        let s_row = y * w * 4;
                        let dx = h - 1 - y;
                        for x in bx..x_end {
                            let s = s_row + x * 4;
                            let d = (x * dst_w + dx) * 4;
                            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
                        }
                    }
                }
            }
        }
        180 => {
            for y in 0..h {
                let dy = h - 1 - y;
                let s_row = y * w * 4;
                let d_row = dy * w * 4;
                for x in 0..w {
                    let s = s_row + x * 4;
                    let d = d_row + (w - 1 - x) * 4;
                    dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
        }
        270 => {
            // 270° clockwise with 32×32 cache-blocked tiling: (x, y) -> (dx = y, dy = w - 1 - x)
            const TILE: usize = 32;
            let dst_w = h;
            for by in (0..h).step_by(TILE) {
                let y_end = (by + TILE).min(h);
                for bx in (0..w).step_by(TILE) {
                    let x_end = (bx + TILE).min(w);
                    for y in by..y_end {
                        let s_row = y * w * 4;
                        let dx = y;
                        for x in bx..x_end {
                            let s = s_row + x * 4;
                            let d = ((w - 1 - x) * dst_w + dx) * 4;
                            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
                        }
                    }
                }
            }
        }
        _ => dst[..total].copy_from_slice(&src[..total]),
    }
}

fn load_overlay_image(path: &Path) -> Option<CachedOverlay> {
    let img = image::open(path).ok()?;
    let (w, h) = img.dimensions();
    let mut bgra = img.to_rgba8().into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(CachedOverlay {
        width: w,
        height: h,
        bgra,
    })
}

#[allow(clippy::too_many_arguments)]
fn blend_overlay(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    ov: &[u8],
    ow: u32,
    oh: u32,
    left: i32,
    top: i32,
    target_w: u32,
    target_h: u32,
) {
    if ow == 0 || oh == 0 || target_w == 0 || target_h == 0 {
        return;
    }
    for dy in 0..target_h as i32 {
        let cy = top + dy;
        if cy < 0 || cy >= ch as i32 {
            continue;
        }
        let sy = ((dy as u32) * oh / target_h).min(oh - 1);
        for dx in 0..target_w as i32 {
            let cx = left + dx;
            if cx < 0 || cx >= cw as i32 {
                continue;
            }
            let sx = ((dx as u32) * ow / target_w).min(ow - 1);
            let s = ((sy * ow + sx) * 4) as usize;
            let d = (((cy as u32) * cw + (cx as u32)) * 4) as usize;
            let a = ov[s + 3] as u32;
            if a == 0 {
                continue;
            }
            if a == 255 {
                canvas[d..d + 4].copy_from_slice(&ov[s..s + 4]);
            } else {
                let inv = 255 - a;
                canvas[d] = ((ov[s] as u32 * a + canvas[d] as u32 * inv) / 255) as u8;
                canvas[d + 1] = ((ov[s + 1] as u32 * a + canvas[d + 1] as u32 * inv) / 255) as u8;
                canvas[d + 2] = ((ov[s + 2] as u32 * a + canvas[d + 2] as u32 * inv) / 255) as u8;
            }
        }
    }
}

fn rasterize_text_mask(font: &FontArc, text: &str, size_px: f32, faux_bold: bool) -> CachedTextMask {
    let scale = PxScale::from(size_px);
    let scaled = font.as_scaled(scale);
    let mut cursor_x = 0.0f32;
    let baseline_y = scaled.ascent();
    let mut prev_glyph = None;

    let mut glyphs = Vec::with_capacity(text.chars().count());
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for ch_val in text.chars() {
        let glyph_id = scaled.glyph_id(ch_val);
        if let Some(prev) = prev_glyph {
            cursor_x += scaled.kern(prev, glyph_id);
        }
        prev_glyph = Some(glyph_id);

        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            let gx0 = b.min.x.floor() as i32;
            let gy0 = b.min.y.floor() as i32;
            let gx1 = b.max.x.ceil() as i32 + if faux_bold { 1 } else { 0 };
            let gy1 = b.max.y.ceil() as i32;
            min_x = min_x.min(gx0);
            min_y = min_y.min(gy0);
            max_x = max_x.max(gx1);
            max_y = max_y.max(gy1);
            glyphs.push((outlined, gx0, gy0));
        }
        cursor_x += scaled.h_advance(glyph_id);
    }

    if glyphs.is_empty() || max_x <= min_x || max_y <= min_y {
        return CachedTextMask {
            offset_x: 0,
            offset_y: 0,
            width: 0,
            height: 0,
            alpha: Vec::new(),
        };
    }

    let width = (max_x - min_x) as usize;
    let height = (max_y - min_y) as usize;
    let mut alpha = vec![0u8; width * height];

    for (outlined, _, _) in glyphs {
        let b = outlined.px_bounds();
        outlined.draw(|gx, gy, cov| {
            let a = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            if a == 0 {
                return;
            }
            let px = b.min.x as i32 + gx as i32 - min_x;
            let py = b.min.y as i32 + gy as i32 - min_y;
            if px >= 0 && (px as usize) < width && py >= 0 && (py as usize) < height {
                let idx = (py as usize) * width + (px as usize);
                alpha[idx] = alpha[idx].max(a);
                if faux_bold && (px as usize + 1) < width {
                    alpha[idx + 1] = alpha[idx + 1].max(a / 2);
                }
            }
        });
    }

    CachedTextMask {
        offset_x: min_x,
        offset_y: min_y,
        width,
        height,
        alpha,
    }
}

fn blit_text_mask_bgra(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    mask: &CachedTextMask,
    left: i32,
    top: i32,
    rgba: [u8; 4],
) {
    if mask.width == 0 || mask.height == 0 || rgba[3] == 0 {
        return;
    }
    let start_x = left + mask.offset_x;
    let start_y = top + mask.offset_y;
    let rgba_a = rgba[3] as u32;

    for my in 0..mask.height {
        let cy = start_y + my as i32;
        if cy < 0 || cy >= ch as i32 {
            continue;
        }
        let m_row = my * mask.width;
        let c_row = (cy as u32 * cw) as usize;
        for mx in 0..mask.width {
            let cx = start_x + mx as i32;
            if cx < 0 || cx >= cw as i32 {
                continue;
            }
            let cov = mask.alpha[m_row + mx] as u32;
            if cov == 0 {
                continue;
            }
            let alpha = if rgba_a == 255 {
                cov
            } else {
                (cov * rgba_a) / 255
            };
            let idx = (c_row + cx as usize) * 4;
            let inv = 255 - alpha;
            canvas[idx] = ((rgba[2] as u32 * alpha + canvas[idx] as u32 * inv) / 255) as u8;
            canvas[idx + 1] = ((rgba[1] as u32 * alpha + canvas[idx + 1] as u32 * inv) / 255) as u8;
            canvas[idx + 2] = ((rgba[0] as u32 * alpha + canvas[idx + 2] as u32 * inv) / 255) as u8;
            canvas[idx + 3] = 255;
        }
    }
}

pub fn parse_color(spec: &str) -> [u8; 4] {
    let s = spec.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return [r, g, b, 255];
            }
        } else if hex.len() == 8 {
            if let (Ok(a), Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
                u8::from_str_radix(&hex[6..8], 16),
            ) {
                return [r, g, b, a];
            }
        }
    }

    if s.contains(',') {
        let nums: Vec<u8> = s
            .split(',')
            .filter_map(|p| p.trim().parse::<u8>().ok())
            .collect();
        if nums.len() == 3 {
            return [nums[0], nums[1], nums[2], 255];
        } else if nums.len() == 4 {
            return [nums[1], nums[2], nums[3], nums[0]];
        }
    }

    match s.to_ascii_lowercase().as_str() {
        "black" => [0, 0, 0, 255],
        "red" => [255, 0, 0, 255],
        "green" => [0, 200, 0, 255],
        "lime" => [0, 255, 0, 255],
        "blue" => [0, 120, 255, 255],
        "yellow" => [255, 255, 0, 255],
        "cyan" | "aqua" => [0, 255, 255, 255],
        "magenta" => [255, 0, 255, 255],
        "orange" => [255, 165, 0, 255],
        "gray" | "grey" => [140, 140, 140, 255],
        _ => [255, 255, 255, 255],
    }
}

fn load_default_windows_font(cache: &mut HashMap<String, FontArc>) -> Option<FontArc> {
    let reg = try_load_windows_font("Segoe UI", false)
        .or_else(|| try_load_windows_font("Arial", false));
    let bold = try_load_windows_font("Segoe UI", true)
        .or_else(|| try_load_windows_font("Arial", true));
    if let Some(ref f) = reg {
        cache.insert("__default".to_string(), f.clone());
    }
    if let Some(ref f) = bold {
        cache.insert("__default_bold".to_string(), f.clone());
    }
    reg.or(bold)
}

fn try_load_windows_font(font_name: &str, bold: bool) -> Option<FontArc> {
    let win_fonts = PathBuf::from(r"C:\Windows\Fonts");
    let lower = font_name.trim().to_ascii_lowercase();

    let candidates: Vec<&str> = if lower.contains("arial") {
        if bold { vec!["arialbd.ttf", "arial.ttf"] } else { vec!["arial.ttf"] }
    } else if lower.contains("consolas") {
        if bold { vec!["consolab.ttf", "consola.ttf"] } else { vec!["consola.ttf"] }
    } else if lower.contains("calibri") {
        if bold { vec!["calibrib.ttf", "calibri.ttf"] } else { vec!["calibri.ttf"] }
    } else if lower.contains("tahoma") {
        if bold { vec!["tahomabd.ttf", "tahoma.ttf"] } else { vec!["tahoma.ttf"] }
    } else if lower.contains("verdana") {
        if bold { vec!["verdanab.ttf", "verdana.ttf"] } else { vec!["verdana.ttf"] }
    } else if bold {
        vec!["segoeuib.ttf", "segoeui.ttf", "arialbd.ttf", "arial.ttf"]
    } else {
        vec!["segoeui.ttf", "arial.ttf", "tahoma.ttf"]
    };

    for file in candidates {
        let p = win_fonts.join(file);
        if let Ok(bytes) = std::fs::read(&p) {
            if let Ok(font) = FontArc::try_from_vec(bytes) {
                return Some(font);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_bgra_corners_90_and_270() {
        // 3x2 image: top-left=(1,0,0,255), top-right=(2,0,0,255), bottom-left=(3,0,0,255)
        let w = 3u32;
        let h = 2u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        src[0] = 1; // (0,0)
        src[8] = 2; // (2,0)
        src[(w * 4) as usize] = 3; // (0,1)

        let mut dst = Vec::new();
        rotate_bgra_into(&src, w, h, 270, &mut dst);
        // 270 CW: dst is 2x3; (x=0,y=0) -> (dx=0, dy=w-1=2)
        let dst_w = 2usize;
        assert_eq!(dst[(2 * dst_w + 0) * 4], 1);
        // (x=2,y=0) -> (dx=0, dy=0)
        assert_eq!(dst[0], 2);

        rotate_bgra_into(&src, w, h, 90, &mut dst);
        // 90 CW: (x=0,y=0) -> (dx=h-1=1, dy=0)
        assert_eq!(dst[1 * 4], 1);
        // (x=0,y=1) -> (dx=0, dy=0)
        assert_eq!(dst[0], 3);
    }

    #[test]
    fn parse_colors_and_format_text() {
        assert_eq!(parse_color("White"), [255, 255, 255, 255]);
        assert_eq!(parse_color("#FF8800"), [255, 136, 0, 255]);
        assert_eq!(parse_color("#80112233"), [0x11, 0x22, 0x33, 0x80]);

        let mut snap = TelemetrySnapshot::default();
        snap.cpu_temp = 64.2;
        let mut info = DisplayTextInfo::default();
        info.text_type = "CPUTemp".to_string();
        info.text = "CPU: ".to_string();
        assert_eq!(format_display_text(&info, &snap, 100), "CPU: 64°C");
    }

    #[test]
    fn format_text_handles_arbitrary_prefixes_and_placeholders() {
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_temp = 55.0;
        snap.gpu_temp = 48.0;

        let mut t = DisplayTextInfo::default();
        t.text_type = "CPUTemp".to_string();

        t.text = "CPU".to_string();
        assert_eq!(format_display_text(&t, &snap, 100), "CPU 55°C");

        t.text = "Nhiệt độ GPU".to_string();
        t.text_type = "GPUTemp".to_string();
        assert_eq!(format_display_text(&t, &snap, 100), "Nhiệt độ GPU 48°C");

        t.text = "CPU [{value}]".to_string();
        t.text_type = "CPUTemp".to_string();
        assert_eq!(format_display_text(&t, &snap, 100), "CPU [55°C]");

        // Legacy Jonsbo placeholder numeric strings are replaced by live value
        t.text = "62".to_string();
        assert_eq!(format_display_text(&t, &snap, 100), "55°C");
    }

    #[test]
    fn tiled_rotate_matches_reference_all_angles() {
        // Non-multiple-of-32 dimensions (67×35) to verify block boundaries & edges
        let w = 67usize;
        let h = 35usize;
        let mut src = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                src[i] = (x & 0xFF) as u8;
                src[i + 1] = (y & 0xFF) as u8;
                src[i + 2] = ((x * 3 + y) & 0xFF) as u8;
                src[i + 3] = 0xFF;
            }
        }

        let mut dst = Vec::new();
        // 90° CW: (x, y) -> (dx = h - 1 - y, dy = x), dst_w = h
        rotate_bgra_into(&src, w as u32, h as u32, 90, &mut dst);
        for y in 0..h {
            for x in 0..w {
                let s = (y * w + x) * 4;
                let d = (x * h + (h - 1 - y)) * 4;
                assert_eq!(&dst[d..d + 4], &src[s..s + 4], "90 deg mismatch at ({x},{y})");
            }
        }

        // 180° CW: (x, y) -> (dx = w - 1 - x, dy = h - 1 - y), dst_w = w
        rotate_bgra_into(&src, w as u32, h as u32, 180, &mut dst);
        for y in 0..h {
            for x in 0..w {
                let s = (y * w + x) * 4;
                let d = ((h - 1 - y) * w + (w - 1 - x)) * 4;
                assert_eq!(&dst[d..d + 4], &src[s..s + 4], "180 deg mismatch at ({x},{y})");
            }
        }

        // 270° CW: (x, y) -> (dx = y, dy = w - 1 - x), dst_w = h
        rotate_bgra_into(&src, w as u32, h as u32, 270, &mut dst);
        for y in 0..h {
            for x in 0..w {
                let s = (y * w + x) * 4;
                let d = ((w - 1 - x) * h + y) * 4;
                assert_eq!(&dst[d..d + 4], &src[s..s + 4], "270 deg mismatch at ({x},{y})");
            }
        }
    }

    #[test]
    fn cached_text_renders_nonempty_pixels_and_hits_cache() {
        let mut comp = FrameCompositor::new();
        let mut theme = SchemeConfig::default();
        theme.display_texts.push(DisplayTextInfo {
            left: 20.0,
            top: 20.0,
            text_type: "CPUTemp".to_string(),
            text: "CPU: ".to_string(),
            font_size: 36.0,
            bold: true,
            color: "White".to_string(),
            ..Default::default()
        });
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_temp = 55.0;

        let out = comp.render_canvas(None, &theme, 320, 120, &snap, 100);
        let non_bg = out.chunks_exact(4).filter(|p| p[0] > 40 || p[1] > 40 || p[2] > 40).count();
        assert!(non_bg > 50, "expected rendered glyph pixels, found {non_bg}");
        assert_eq!(comp.text_cache.len(), 1);

        // Moving text position or changing color reuses the same cached bitmap mask
        theme.display_texts[0].left = 40.0;
        theme.display_texts[0].color = "Cyan".to_string();
        let _ = comp.render_canvas(None, &theme, 320, 120, &snap, 100);
        assert_eq!(comp.text_cache.len(), 1);
    }

    #[test]
    fn benchmark_1920x462_frame_pipeline_budget() {
        use crate::device::turbojpeg::JpegFrameEncoder;
        use crate::render::MediaSource;

        let mp4_path = std::env::var_os("RIGCORE_SAMPLE_MP4").map(std::path::PathBuf::from);
        let mut comp = FrameCompositor::new();
        let mut enc = JpegFrameEncoder::new();
        let mut jpeg_buf = Vec::with_capacity(128 * 1024);
        let mut theme = SchemeConfig::default();
        theme.display_texts.push(DisplayTextInfo {
            left: 35.0,
            top: 385.0,
            text_type: "CPUTemp".to_string(),
            text: "CPU Temp:".to_string(),
            font_size: 40.0,
            bold: true,
            color: "White".to_string(),
            ..Default::default()
        });
        theme.display_texts.push(DisplayTextInfo {
            left: 294.0,
            top: 385.0,
            text_type: "GPUTemp".to_string(),
            text: "GPU Temp:".to_string(),
            font_size: 40.0,
            bold: true,
            color: "Cyan".to_string(),
            ..Default::default()
        });
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_temp = 52.0;
        snap.gpu_temp = 44.0;

        let mut src_opt = mp4_path
            .as_deref()
            .filter(|p| p.is_file())
            .and_then(|p| MediaSource::open(p).ok());
        let mut scratch = Vec::new();
        let w = 1920u32;
        let h = 462u32;

        let start = std::time::Instant::now();
        for _ in 0..30 {
            if let Some(ref mut src) = src_opt {
                if src.native_dimensions() == Some((w, h)) {
                    let _ = src.next_frame(comp.canvas_buf_mut()).unwrap();
                    comp.render_overlays_on_canvas(&theme, w, h, &snap, 100);
                } else {
                    let (mw, mh) = src.next_frame(&mut scratch).unwrap();
                    comp.render_canvas(Some((&scratch, mw, mh)), &theme, w, h, &snap, 100);
                }
            } else {
                comp.render_canvas(None, &theme, w, h, &snap, 100);
            }
            let (panel, pw, ph) = comp.rotate_canvas_to_panel(w, h, 90);
            enc.encode_bgra(panel, pw, ph, 80, &mut jpeg_buf).unwrap();
            assert!(!jpeg_buf.is_empty());
        }
        let avg_ms = start.elapsed().as_secs_f64() * 1000.0 / 30.0;
        println!("PIPELINE_BENCH 1920x462 (30 frames avg): {avg_ms:.2} ms/frame ({} bytes jpeg)", jpeg_buf.len());
    }
}
