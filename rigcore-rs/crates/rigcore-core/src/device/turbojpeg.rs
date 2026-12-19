use std::ffi::{c_char, c_int, c_uchar, c_ulong, c_void, CStr};
use std::path::{Path, PathBuf};
use std::ptr;

use libloading::Library;
use thiserror::Error;

pub const TJPF_BGRX: c_int = 3;
pub const TJSAMP_420: c_int = 2;
pub const TJFLAG_NOREALLOC: c_int = 1024;
pub const TJFLAG_FASTDCT: c_int = 2048;

type TjInitCompressFn = unsafe extern "C" fn() -> *mut c_void;
type TjDestroyFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type TjBufSizeFn = unsafe extern "C" fn(c_int, c_int, c_int) -> c_ulong;
type TjCompress2Fn = unsafe extern "C" fn(
    handle: *mut c_void,
    src_buf: *const c_uchar,
    width: c_int,
    pitch: c_int,
    height: c_int,
    pixel_format: c_int,
    jpeg_buf: *mut *mut c_uchar,
    jpeg_size: *mut c_ulong,
    jpeg_subsamp: c_int,
    jpeg_qual: c_int,
    flags: c_int,
) -> c_int;
type TjAllocFn = unsafe extern "C" fn(c_int) -> *mut c_uchar;
type TjFreeFn = unsafe extern "C" fn(*mut c_uchar);
type TjGetErrorStrFn = unsafe extern "C" fn() -> *const c_char;

#[derive(Debug, Error)]
pub enum JpegEncodeError {
    #[error("Không khởi tạo được tjInitCompress")]
    InitFailed,
    #[error("Lỗi nén TurboJPEG: {0}")]
    TurboJpegFailed(String),
    #[error("Lỗi nén JPEG thuần Rust: {0}")]
    FallbackFailed(String),
}

struct TurboJpegApi {
    _lib: Library,
    dll_path: PathBuf,
    handle: *mut c_void,
    tj_buf: *mut c_uchar,
    tj_buf_cap: usize,
    fn_destroy: TjDestroyFn,
    fn_buf_size: TjBufSizeFn,
    fn_compress2: TjCompress2Fn,
    fn_alloc: Option<TjAllocFn>,
    fn_free: TjFreeFn,
    fn_err_str: Option<TjGetErrorStrFn>,
}

unsafe impl Send for TurboJpegApi {}

impl Drop for TurboJpegApi {
    fn drop(&mut self) {
        unsafe {
            if !self.tj_buf.is_null() {
                (self.fn_free)(self.tj_buf);
                self.tj_buf = ptr::null_mut();
                self.tj_buf_cap = 0;
            }
            if !self.handle.is_null() {
                (self.fn_destroy)(self.handle);
                self.handle = ptr::null_mut();
            }
        }
    }
}

pub struct JpegFrameEncoder {
    api: Option<TurboJpegApi>,
}

impl JpegFrameEncoder {
    pub fn find_dll() -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("dll").join("turbojpeg.dll"));
                candidates.push(dir.join("dll").join("x64").join("turbojpeg.dll"));
                candidates.push(dir.join("turbojpeg.dll"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("dll").join("turbojpeg.dll"));
            candidates.push(cwd.join("dist").join("dll").join("turbojpeg.dll"));
            candidates.push(cwd.join("..").join("dist").join("dll").join("turbojpeg.dll"));
            candidates.push(
                cwd.join("..")
                    .join("..")
                    .join("dist")
                    .join("dll")
                    .join("turbojpeg.dll"),
            );
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(&local_app_data)
                    .join("RigCore")
                    .join("dll")
                    .join("turbojpeg.dll"),
            );
            let base = PathBuf::from(local_app_data)
                .join("JONSBO-AIO")
                .join("bin")
                .join("Release");
            candidates.push(base.join("x64").join("turbojpeg.dll"));
            candidates.push(base.join("turbojpeg.dll"));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    pub fn new() -> Self {
        let api = Self::find_dll().and_then(|p| Self::load_api(&p).ok());
        Self { api }
    }

    pub fn from_dll_path(path: &Path) -> Result<Self, JpegEncodeError> {
        let api = Self::load_api(path)?;
        Ok(Self { api: Some(api) })
    }

    pub fn using_turbojpeg(&self) -> Option<&Path> {
        self.api.as_ref().map(|a| a.dll_path.as_path())
    }

    fn load_api(path: &Path) -> Result<TurboJpegApi, JpegEncodeError> {
        unsafe {
            let lib = Library::new(path).map_err(|e| JpegEncodeError::TurboJpegFailed(e.to_string()))?;
            let fn_init: TjInitCompressFn = *lib
                .get::<TjInitCompressFn>(b"tjInitCompress\0")
                .map_err(|e| JpegEncodeError::TurboJpegFailed(e.to_string()))?;
            let fn_destroy: TjDestroyFn = *lib
                .get::<TjDestroyFn>(b"tjDestroy\0")
                .map_err(|e| JpegEncodeError::TurboJpegFailed(e.to_string()))?;
            let fn_buf_size: TjBufSizeFn = *lib
                .get::<TjBufSizeFn>(b"tjBufSize\0")
                .map_err(|e| JpegEncodeError::TurboJpegFailed(e.to_string()))?;
            let fn_compress2: TjCompress2Fn = *lib
                .get::<TjCompress2Fn>(b"tjCompress2\0")
                .map_err(|e| JpegEncodeError::TurboJpegFailed(e.to_string()))?;
            let fn_alloc = lib.get::<TjAllocFn>(b"tjAlloc\0").ok().map(|s| *s);
            let fn_free: TjFreeFn = *lib
                .get::<TjFreeFn>(b"tjFree\0")
                .map_err(|e| JpegEncodeError::TurboJpegFailed(e.to_string()))?;
            let fn_err_str = lib
                .get::<TjGetErrorStrFn>(b"tjGetErrorStr\0")
                .ok()
                .map(|s| *s);

            let handle = fn_init();
            if handle.is_null() {
                return Err(JpegEncodeError::InitFailed);
            }

            Ok(TurboJpegApi {
                _lib: lib,
                dll_path: path.to_path_buf(),
                handle,
                tj_buf: ptr::null_mut(),
                tj_buf_cap: 0,
                fn_destroy,
                fn_buf_size,
                fn_compress2,
                fn_alloc,
                fn_free,
                fn_err_str,
            })
        }
    }

    /// Encode BGRA8888 pixels (`width * height * 4`) directly into a baseline YUV 4:2:0 JFIF JPEG.
    /// Zero-copy: `TJPF_BGRX` ignores the 4th padding/alpha channel natively.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        quality: u8,
        out_jpeg: &mut Vec<u8>,
    ) -> Result<(), JpegEncodeError> {
        let qual = quality.clamp(10, 100) as c_int;
        let expected_len = width as usize * height as usize * 4;
        if bgra.len() < expected_len {
            return Err(JpegEncodeError::FallbackFailed(format!(
                "Buffer quá nhỏ: {} < {}",
                bgra.len(),
                expected_len
            )));
        }

        if let Some(ref mut api) = self.api {
            unsafe {
                let mut use_norealloc = false;
                if let Some(alloc_fn) = api.fn_alloc {
                    let needed = (api.fn_buf_size)(width as c_int, height as c_int, TJSAMP_420) as usize;
                    if needed > api.tj_buf_cap || api.tj_buf.is_null() {
                        if !api.tj_buf.is_null() {
                            (api.fn_free)(api.tj_buf);
                            api.tj_buf = ptr::null_mut();
                            api.tj_buf_cap = 0;
                        }
                        if needed > 0 && needed <= c_int::MAX as usize {
                            let new_buf = alloc_fn(needed as c_int);
                            if !new_buf.is_null() {
                                api.tj_buf = new_buf;
                                api.tj_buf_cap = needed;
                            }
                        }
                    }
                    use_norealloc = !api.tj_buf.is_null();
                }

                let mut jpeg_ptr: *mut c_uchar = if use_norealloc { api.tj_buf } else { ptr::null_mut() };
                let mut jpeg_size: c_ulong = if use_norealloc { api.tj_buf_cap as c_ulong } else { 0 };
                let flags = if use_norealloc {
                    TJFLAG_FASTDCT | TJFLAG_NOREALLOC
                } else {
                    TJFLAG_FASTDCT
                };

                let rc = (api.fn_compress2)(
                    api.handle,
                    bgra.as_ptr(),
                    width as c_int,
                    (width * 4) as c_int,
                    height as c_int,
                    TJPF_BGRX,
                    &mut jpeg_ptr,
                    &mut jpeg_size,
                    TJSAMP_420,
                    qual,
                    flags,
                );
                if rc != 0 || jpeg_ptr.is_null() {
                    let msg = api
                        .fn_err_str
                        .map(|f| {
                            let p = f();
                            if p.is_null() {
                                "unknown error".to_string()
                            } else {
                                CStr::from_ptr(p).to_string_lossy().into_owned()
                            }
                        })
                        .unwrap_or_else(|| format!("rc={rc}"));
                    if !use_norealloc && !jpeg_ptr.is_null() {
                        (api.fn_free)(jpeg_ptr);
                    }
                    return Err(JpegEncodeError::TurboJpegFailed(msg));
                }

                let slice = std::slice::from_raw_parts(jpeg_ptr, jpeg_size as usize);
                out_jpeg.clear();
                out_jpeg.extend_from_slice(slice);
                if !use_norealloc {
                    (api.fn_free)(jpeg_ptr);
                } else {
                    api.tj_buf = jpeg_ptr;
                }
            }
            return Ok(());
        }

        // Pure-Rust fallback (`jpeg-encoder`) using YCbCr 4:2:0 (`SamplingFactor::R_4_2_0` default in `jpeg_encoder`).
        out_jpeg.clear();
        let encoder = jpeg_encoder::Encoder::new(out_jpeg, qual as u8);
        encoder
            .encode(&bgra[..expected_len], width as u16, height as u16, jpeg_encoder::ColorType::Bgra)
            .map_err(|e| JpegEncodeError::FallbackFailed(e.to_string()))
    }
}

impl Default for JpegFrameEncoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_bgra(w: u32, h: u32) -> Vec<u8> {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                bgra[idx] = (x * 3) as u8;
                bgra[idx + 1] = (y * 5) as u8;
                bgra[idx + 2] = 180;
                bgra[idx + 3] = 0; // intentionally 0: TJPF_BGRX must ignore byte 3 natively
            }
        }
        bgra
    }

    #[test]
    fn encode_bgra_produces_valid_jfif() {
        let mut enc = JpegFrameEncoder::new();
        let mut out = Vec::new();

        // Multi-frame reuse at 64x32, then resize upward to 128x64 to exercise TJFLAG_NOREALLOC
        let frame1 = mk_bgra(64, 32);
        for _ in 0..3 {
            enc.encode_bgra(&frame1, 64, 32, 80, &mut out).unwrap();
            assert!(out.len() > 100);
            assert_eq!(&out[..2], &[0xFF, 0xD8]);
            assert_eq!(&out[out.len() - 2..], &[0xFF, 0xD9]);
        }

        let frame2 = mk_bgra(128, 64);
        enc.encode_bgra(&frame2, 128, 64, 85, &mut out).unwrap();
        assert!(out.len() > 200);
        assert_eq!(&out[..2], &[0xFF, 0xD8]);
        assert_eq!(&out[out.len() - 2..], &[0xFF, 0xD9]);
    }
}
