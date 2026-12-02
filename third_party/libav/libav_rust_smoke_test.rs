// libav Rust smoke test: link all six vendored static libraries through the
// Rust toolchain and exercise symbols from each one. The scale_cuda filter and
// the libfdk_aac encoder force the C++ filter/codec objects (and the fdk-aac
// C++ runtime) into the link, matching the C smoke test's coverage.
//
// The FFI declarations are hand-written (no bindgen): only the handful of
// C ABI symbols this test needs, using opaque pointers for FFmpeg structs.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_uint, c_void};

// AV_CODEC_ID_HEVC (173) stands in for AV_CODEC_ID_H264 (27): the vendored
// FFmpeg configure disables the H.264 decoder (see third_party/libav/gen/*/config.h),
// so an H.264 decoder lookup would always return null here.
const AV_CODEC_ID_HEVC: c_int = 173;

unsafe extern "C" {
    fn avutil_version() -> c_uint;
    fn avcodec_version() -> c_uint;
    fn avformat_version() -> c_uint;
    fn avfilter_version() -> c_uint;
    fn swresample_version() -> c_uint;
    fn swscale_version() -> c_uint;

    fn avcodec_find_decoder(id: c_int) -> *const c_void;
    fn avcodec_find_encoder_by_name(name: *const c_char) -> *const c_void;
    fn avfilter_get_by_name(name: *const c_char) -> *const c_void;
}

fn named_symbol(name: &str) -> *const c_void {
    let c_name = CString::new(name).expect("test symbol name has no interior NUL");
    // SAFETY: c_name is a valid NUL-terminated C string for the duration of the
    // call, and the returned pointer is only checked for null (never
    // dereferenced).
    unsafe { avfilter_get_by_name(c_name.as_ptr()) }
}

#[test]
fn links_all_six_libav_archives() {
    // SAFETY: every symbol is a plain C function with no preconditions.
    unsafe {
        assert_ne!(avutil_version(), 0, "avutil_version returned zero");
        assert_ne!(avcodec_version(), 0, "avcodec_version returned zero");
        assert_ne!(avformat_version(), 0, "avformat_version returned zero");
        assert_ne!(avfilter_version(), 0, "avfilter_version returned zero");
        assert_ne!(swresample_version(), 0, "swresample_version returned zero");
        assert_ne!(swscale_version(), 0, "swscale_version returned zero");

        assert!(
            !avcodec_find_decoder(AV_CODEC_ID_HEVC).is_null(),
            "HEVC decoder is not registered"
        );

        let fdk_aac = CString::new("libfdk_aac").expect("literal has no interior NUL");
        assert!(
            !avcodec_find_encoder_by_name(fdk_aac.as_ptr()).is_null(),
            "libfdk_aac encoder is not registered (C++ fdk link missing)"
        );
    }

    assert!(
        !named_symbol("scale_cuda").is_null(),
        "scale_cuda filter is not registered (CUDA filter link missing)"
    );
}
