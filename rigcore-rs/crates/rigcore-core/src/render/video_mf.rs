use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, GenericImageView};
use thiserror::Error;
use windows::core::{Interface, GUID, HSTRING, PROPVARIANT};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFSourceReader, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_NV12,
    MFVideoFormat_RGB32, MFSTARTUP_NOSOCKET, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::system::log_info;

#[derive(Debug, Error)]
pub enum MediaDecodeError {
    #[error("File media không tồn tại: {0}")]
    NotFound(PathBuf),
    #[error("Lỗi Windows Media Foundation: {0}")]
    MediaFoundation(#[from] windows::core::Error),
    #[error("Lỗi giải mã ảnh/GIF: {0}")]
    Image(#[from] image::ImageError),
    #[error("Không thể đọc frame nào từ video")]
    NoFrames,
}

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub delay: Duration,
}

pub enum MediaSource {
    Static(DecodedFrame),
    Gif {
        frames: Vec<DecodedFrame>,
        cursor: usize,
    },
    VideoMf(MfVideoDecoder),
}

impl MediaSource {
    pub fn open(path: &Path) -> Result<Self, MediaDecodeError> {
        if !path.is_file() {
            return Err(MediaDecodeError::NotFound(path.to_path_buf()));
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        match ext.as_str() {
            "gif" => Self::open_gif(path),
            "png" | "jpg" | "jpeg" | "bmp" | "webp" => Self::open_static(path),
            _ => Ok(Self::VideoMf(MfVideoDecoder::open(path)?)),
        }
    }

    pub fn native_dimensions(&self) -> Option<(u32, u32)> {
        match self {
            MediaSource::Static(f) => Some((f.width, f.height)),
            MediaSource::Gif { frames, .. } => {
                let first = frames.first()?;
                frames
                    .iter()
                    .all(|f| f.width == first.width && f.height == first.height)
                    .then_some((first.width, first.height))
            }
            MediaSource::VideoMf(dec) => Some(dec.dimensions()),
        }
    }

    fn open_static(path: &Path) -> Result<Self, MediaDecodeError> {
        let img = image::open(path)?;
        let (w, h) = img.dimensions();
        let mut bgra = img.to_rgba8().into_raw();
        rgba_to_bgra_in_place(&mut bgra);
        Ok(Self::Static(DecodedFrame {
            width: w,
            height: h,
            bgra,
            delay: Duration::from_millis(42),
        }))
    }

    fn open_gif(path: &Path) -> Result<Self, MediaDecodeError> {
        let file = BufReader::new(File::open(path).map_err(image::ImageError::IoError)?);
        let decoder = GifDecoder::new(file)?;
        let raw_frames = decoder.into_frames();
        let mut frames = Vec::new();
        for frame_res in raw_frames {
            let f = frame_res?;
            let delay: Duration = f.delay().into();
            let delay = if delay.as_millis() < 16 {
                Duration::from_millis(42)
            } else {
                delay
            };
            let rgba = f.into_buffer();
            let (w, h) = rgba.dimensions();
            let mut bgra = rgba.into_raw();
            rgba_to_bgra_in_place(&mut bgra);
            frames.push(DecodedFrame {
                width: w,
                height: h,
                bgra,
                delay,
            });
            // Guard memory for pathological GIFs
            if frames.len() >= 600 {
                break;
            }
        }
        if frames.is_empty() {
            return Err(MediaDecodeError::NoFrames);
        }
        Ok(Self::Gif { frames, cursor: 0 })
    }

    pub fn next_frame(&mut self, scratch: &mut Vec<u8>) -> Result<(u32, u32), MediaDecodeError> {
        match self {
            MediaSource::Static(f) => {
                if scratch.len() != f.bgra.len() {
                    scratch.resize(f.bgra.len(), 0);
                }
                scratch.copy_from_slice(&f.bgra);
                Ok((f.width, f.height))
            }
            MediaSource::Gif { frames, cursor } => {
                let idx = *cursor % frames.len();
                *cursor = (idx + 1) % frames.len();
                let f = &frames[idx];
                if scratch.len() != f.bgra.len() {
                    scratch.resize(f.bgra.len(), 0);
                }
                scratch.copy_from_slice(&f.bgra);
                Ok((f.width, f.height))
            }
            MediaSource::VideoMf(decoder) => decoder.read_next_bgra(scratch),
        }
    }
}

fn rgba_to_bgra_in_place(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelPath {
    Nv12,
    Rgb32,
}

pub struct MfVideoDecoder {
    reader: Option<IMFSourceReader>,
    pixel_path: PixelPath,
    width: u32,
    height: u32,
    default_stride: i32,
    com_initialized: bool,
    mf_started: bool,
}

unsafe impl Send for MfVideoDecoder {}

impl MfVideoDecoder {
    pub fn open(path: &Path) -> Result<Self, MediaDecodeError> {
        unsafe {
            let com_initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

            let url_h = HSTRING::from(path.as_os_str());
            let result = Self::try_open_reader(&url_h, &MFVideoFormat_NV12, false)
                .map(|r| (r, PixelPath::Nv12))
                .or_else(|_| {
                    Self::try_open_reader(&url_h, &MFVideoFormat_RGB32, true)
                        .map(|r| (r, PixelPath::Rgb32))
                });

            match result {
                Ok(((reader, width, height, default_stride), pixel_path)) => {
                    log_info(format!(
                        "Mở video '{}' ({width}×{height}, đường giải mã {pixel_path:?})",
                        path.display()
                    ));
                    Ok(Self {
                        reader: Some(reader),
                        pixel_path,
                        width,
                        height,
                        default_stride,
                        com_initialized,
                        mf_started: true,
                    })
                }
                Err(e) => {
                    let _ = MFShutdown();
                    if com_initialized {
                        CoUninitialize();
                    }
                    Err(e)
                }
            }
        }
    }

    unsafe fn try_open_reader(
        url_h: &HSTRING,
        subtype: &GUID,
        enable_video_processing: bool,
    ) -> Result<(IMFSourceReader, u32, u32, i32), MediaDecodeError> {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, if enable_video_processing { 2 } else { 1 })?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        if enable_video_processing {
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        }

        let reader = MFCreateSourceReaderFromURL(url_h, &attrs)?;
        let out_type = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        reader.SetCurrentMediaType(
            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
            None,
            &out_type,
        )?;

        let actual_type =
            reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)?;
        if actual_type.GetGUID(&MF_MT_SUBTYPE)? != *subtype {
            return Err(MediaDecodeError::NoFrames);
        }

        let frame_size = actual_type.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let width = (frame_size >> 32) as u32;
        let height = (frame_size & 0xFFFF_FFFF) as u32;
        if width == 0 || height == 0 {
            return Err(MediaDecodeError::NoFrames);
        }

        let default_stride = match actual_type.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
            Ok(s) => s as i32,
            Err(_) if *subtype == MFVideoFormat_NV12 => width as i32,
            Err(_) => (width * 4) as i32,
        };

        Ok((reader, width, height, default_stride))
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn read_next_bgra(&mut self, out_bgra: &mut Vec<u8>) -> Result<(u32, u32), MediaDecodeError> {
        let Some(ref reader) = self.reader else {
            return Err(MediaDecodeError::NoFrames);
        };
        let mut looped_once = false;

        loop {
            let mut stream_idx = 0u32;
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample = None;

            unsafe {
                reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    Some(&mut stream_idx),
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )?;
            }

            if (flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)) != 0 {
                if looped_once {
                    return Err(MediaDecodeError::NoFrames);
                }
                looped_once = true;
                unsafe {
                    let zero = PROPVARIANT::from(0i64);
                    reader.SetCurrentPosition(&GUID::zeroed(), &zero)?;
                }
                continue;
            }

            let Some(sample) = sample else {
                continue;
            };

            unsafe {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let known_len = buffer.GetCurrentLength().unwrap_or(0) as usize;
                let mut used_2d = false;
                if known_len > 0 {
                    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut pitch: i32 = 0;
                        if buf2d.Lock2D(&mut ptr, &mut pitch).is_ok() {
                            used_2d = true;
                            let res = self.decode_locked_plane(ptr, known_len, pitch, out_bgra);
                            let _ = buf2d.Unlock2D();
                            res?;
                        }
                    }
                }
                if !used_2d {
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut max_len = 0u32;
                    let mut cur_len = 0u32;
                    buffer.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))?;
                    let res =
                        self.decode_locked_plane(ptr, cur_len as usize, self.default_stride, out_bgra);
                    let _ = buffer.Unlock();
                    res?;
                }
            }

            return Ok((self.width, self.height));
        }
    }

    unsafe fn decode_locked_plane(
        &self,
        src_ptr: *const u8,
        src_len: usize,
        stride: i32,
        out_bgra: &mut Vec<u8>,
    ) -> Result<(), MediaDecodeError> {
        if src_ptr.is_null() {
            return Err(MediaDecodeError::NoFrames);
        }
        let src_slice = std::slice::from_raw_parts(src_ptr, src_len);
        match self.pixel_path {
            PixelPath::Nv12 => {
                nv12_to_bgra(src_slice, self.width as usize, self.height as usize, stride, out_bgra)
            }
            PixelPath::Rgb32 => copy_rgb32_to_bgra(
                src_slice,
                self.width as usize,
                self.height as usize,
                stride,
                out_bgra,
            ),
        }
    }
}

impl Drop for MfVideoDecoder {
    fn drop(&mut self) {
        // Release COM IMFSourceReader BEFORE MFShutdown / CoUninitialize!
        drop(self.reader.take());
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
            }
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

/// Fast integer BT.601 studio-range NV12 (`Y` + interleaved `UV` 4:2:0) -> BGRA8888 conversion.
/// Evaluates `UV` deltas once per 2×2 pixel block with zero floating-point math.
pub fn nv12_to_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    stride: i32,
    out_bgra: &mut Vec<u8>,
) -> Result<(), MediaDecodeError> {
    if width == 0 || height == 0 {
        return Err(MediaDecodeError::NoFrames);
    }

    let abs_stride = stride.unsigned_abs() as usize;
    let effective_stride = abs_stride.max(width);
    let uv_offset = effective_stride.saturating_mul(height);
    let uv_rows = height.div_ceil(2);
    let required_min = uv_offset.saturating_add(
        effective_stride
            .saturating_mul(uv_rows.saturating_sub(1))
            .saturating_add((width + 1) & !1),
    );
    if src.len() < required_min {
        return Err(MediaDecodeError::NoFrames);
    }

    let dst_row_bytes = width * 4;
    out_bgra.resize(dst_row_bytes * height, 0xFF);
    let (y_plane, uv_plane) = src.split_at(uv_offset);

    let pairs_y = height / 2;
    let pairs_x = width / 2;

    for by in 0..pairs_y {
        let y0 = by * 2;
        let y1 = y0 + 1;
        let y_row0 = y0 * effective_stride;
        let y_row1 = y1 * effective_stride;
        let uv_row = by * effective_stride;
        let d_row0 = y0 * dst_row_bytes;
        let d_row1 = y1 * dst_row_bytes;

        for bx in 0..pairs_x {
            let x0 = bx * 2;
            let u = uv_plane[uv_row + x0] as i32 - 128;
            let v = uv_plane[uv_row + x0 + 1] as i32 - 128;

            let r_uv = 409 * v + 128;
            let g_uv = -100 * u - 208 * v + 128;
            let b_uv = 516 * u + 128;

            write_yuv_pixel(
                y_plane[y_row0 + x0],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row0 + x0 * 4..],
            );
            write_yuv_pixel(
                y_plane[y_row0 + x0 + 1],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row0 + (x0 + 1) * 4..],
            );
            write_yuv_pixel(
                y_plane[y_row1 + x0],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row1 + x0 * 4..],
            );
            write_yuv_pixel(
                y_plane[y_row1 + x0 + 1],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row1 + (x0 + 1) * 4..],
            );
        }

        if width & 1 != 0 {
            let x = width - 1;
            let uv_idx = uv_row + (x & !1);
            let u = uv_plane[uv_idx] as i32 - 128;
            let v = uv_plane[uv_idx + 1] as i32 - 128;
            let r_uv = 409 * v + 128;
            let g_uv = -100 * u - 208 * v + 128;
            let b_uv = 516 * u + 128;
            write_yuv_pixel(
                y_plane[y_row0 + x],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row0 + x * 4..],
            );
            write_yuv_pixel(
                y_plane[y_row1 + x],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row1 + x * 4..],
            );
        }
    }

    if height & 1 != 0 {
        let y = height - 1;
        let y_row = y * effective_stride;
        let uv_row = (y / 2) * effective_stride;
        let d_row = y * dst_row_bytes;
        for x in 0..width {
            let uv_idx = uv_row + (x & !1);
            let u = uv_plane[uv_idx] as i32 - 128;
            let v = uv_plane[uv_idx + 1] as i32 - 128;
            let r_uv = 409 * v + 128;
            let g_uv = -100 * u - 208 * v + 128;
            let b_uv = 516 * u + 128;
            write_yuv_pixel(
                y_plane[y_row + x],
                r_uv,
                g_uv,
                b_uv,
                &mut out_bgra[d_row + x * 4..],
            );
        }
    }

    Ok(())
}

#[inline(always)]
fn write_yuv_pixel(y_byte: u8, r_uv: i32, g_uv: i32, b_uv: i32, dst: &mut [u8]) {
    let c = 298 * (y_byte as i32 - 16);
    dst[0] = ((c + b_uv) >> 8).clamp(0, 255) as u8;
    dst[1] = ((c + g_uv) >> 8).clamp(0, 255) as u8;
    dst[2] = ((c + r_uv) >> 8).clamp(0, 255) as u8;
    dst[3] = 0xFF;
}

fn copy_rgb32_to_bgra(
    src_slice: &[u8],
    width: usize,
    height: usize,
    stride: i32,
    out_bgra: &mut Vec<u8>,
) -> Result<(), MediaDecodeError> {
    if width == 0 || height == 0 {
        return Err(MediaDecodeError::NoFrames);
    }

    let row_bytes = width * 4;
    let abs_stride = stride.unsigned_abs() as usize;
    let effective_stride = abs_stride.max(row_bytes);

    let required = effective_stride.saturating_mul(height);
    if src_slice.len() < required.saturating_sub(effective_stride - row_bytes) {
        return Err(MediaDecodeError::NoFrames);
    }

    out_bgra.resize(row_bytes * height, 0xFF);
    if stride > 0 && effective_stride == row_bytes {
        let len = row_bytes * height;
        out_bgra[..len].copy_from_slice(&src_slice[..len]);
        return Ok(());
    }

    for y in 0..height {
        let src_y = if stride < 0 { height - 1 - y } else { y };
        let src_off = src_y * effective_stride;
        let dst_off = y * row_bytes;
        if src_off + row_bytes <= src_slice.len() {
            out_bgra[dst_off..dst_off + row_bytes]
                .copy_from_slice(&src_slice[src_off..src_off + row_bytes]);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_to_bgra_converts_colors_accurately() {
        // 4×2 synthetic NV12 frame:
        // Left 2×2 block = White (Y=235, U=128, V=128) -> BGRA [255, 255, 255, 255]
        // Right 2×2 block = Red  (Y=81,  U=90,  V=240) -> BGRA [0,   0,   255, 255]
        let w = 4usize;
        let h = 2usize;
        let stride = 4i32;
        let mut nv12 = vec![0u8; 4 * 2 + 4];
        // Y row 0 & row 1
        nv12[0..4].copy_from_slice(&[235, 235, 81, 81]);
        nv12[4..8].copy_from_slice(&[235, 235, 81, 81]);
        // UV plane
        nv12[8..12].copy_from_slice(&[128, 128, 90, 240]);

        let mut bgra = Vec::new();
        nv12_to_bgra(&nv12, w, h, stride, &mut bgra).unwrap();
        assert_eq!(bgra.len(), w * h * 4);
        // Top-left white
        assert_eq!(&bgra[0..4], &[255, 255, 255, 255]);
        // Top-right red ([B=0, G=0, R=255, A=255])
        assert_eq!(&bgra[8..12], &[0, 0, 255, 255]);
        // Bottom-right red
        assert_eq!(&bgra[(4 + 2) * 4..(4 + 3) * 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn mf_decodes_real_sample_back_mp4() {
        let Some(mp4_path) = std::env::var_os("RIGCORE_SAMPLE_MP4").map(PathBuf::from) else {
            return;
        };
        if !mp4_path.is_file() {
            return;
        }
        let mut src = MediaSource::open(&mp4_path).expect("MediaFoundation should open sample MP4");
        let (nw, nh) = src.native_dimensions().expect("native dimensions");
        let mut buf = Vec::new();
        let (w, h) = src.next_frame(&mut buf).expect("should decode first frame");
        assert_eq!((w, h), (nw, nh));
        assert!(w > 0 && h > 0);
        assert_eq!(buf.len(), (w * h * 4) as usize);
        // Verify looping / second frame decode works
        let (w2, h2) = src.next_frame(&mut buf).expect("should decode second frame");
        assert_eq!((w, h), (w2, h2));
    }
}
