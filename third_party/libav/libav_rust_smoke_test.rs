use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_uint, c_void};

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
    unsafe { avfilter_get_by_name(c_name.as_ptr()) }
}

#[test]
fn links_all_six_libav_archives() {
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
