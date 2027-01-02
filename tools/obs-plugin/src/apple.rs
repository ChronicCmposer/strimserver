use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::net::{IpAddr, SocketAddr};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::client::{MtlsTransport, ProbeCredentialProvider, create_system_provider};
use crate::config::{AudioConfig, ColorRange, PixelFormat, SrtConfig, StreamerConfig, VideoConfig};
use crate::credentials::SrtDescriptor;
use crate::engine::RuntimePlatform;
use crate::interface::{EgressSelection, SystemEgressSource, resolve_target_address};
use crate::runtime::{
    AudioEncoder, AudioFrame, EncodedAudio, EncodedVideo, Publisher, RuntimePipeline,
    VideoEncoder, VideoFrame,
};

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFNumberRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type VTCompressionSessionRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;
type CMFormatDescriptionRef = *const c_void;
type AudioConverterRef = *mut c_void;
type SRTSOCKET = i32;

const K_CF_NUMBER_SINT32_TYPE: c_int = 3;
const K_CF_NUMBER_SINT64_TYPE: c_int = 4;
const K_CF_NUMBER_INT_TYPE: c_int = 9;
const PIXEL_FORMAT_P010_VIDEO_RANGE: u32 = 0x7834_3230;
const PIXEL_FORMAT_P010_FULL_RANGE: u32 = 0x7866_3230;
const PIXEL_FORMAT_NV12_VIDEO_RANGE: u32 = 0x3432_3076;
const PIXEL_FORMAT_NV12_FULL_RANGE: u32 = 0x3432_3066;
const HEVC_CODEC_TYPE: u32 = 0x6876_6331;
const VT_ENCODE_INFO_FRAME_DROPPED: u32 = 1 << 1;
const AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6c70_636d;
const AUDIO_FORMAT_MPEG4_AAC: u32 = 0x6161_6320;
const AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const AUDIO_FORMAT_FLAG_NATIVE_FLOAT_PACKED: u32 =
    AUDIO_FORMAT_FLAG_IS_FLOAT | AUDIO_FORMAT_FLAG_IS_PACKED;
const AUDIO_FORMAT_PROPERTY_FORMAT_INFO: u32 = 0x666d_7469;
const AUDIO_CODEC_PROPERTY_BIT_RATE_CONTROL_MODE: u32 = 0x6163_6266;
const AUDIO_CONVERTER_ENCODE_BIT_RATE: u32 = 0x6272_6174;
const AUDIO_CONVERTER_CURRENT_OUTPUT_STREAM_DESCRIPTION: u32 = 0x6163_6f64;
const AUDIO_CONVERTER_CODEC_QUALITY: u32 = 0x6364_7175;
const AUDIO_CONVERTER_CODEC_QUALITY_DEFAULT: u32 = 96;
const AUDIO_CONVERTER_APPLICABLE_ENCODE_BIT_RATES: u32 = 0x6162_7274;
const AUDIO_CONVERTER_INPUT_CHANNEL_LAYOUT: u32 = 0x6963_6c20;
const AUDIO_CONVERTER_OUTPUT_CHANNEL_LAYOUT: u32 = 0x6f63_6c20;
const AUDIO_CHANNEL_LAYOUT_TAG_USE_CHANNEL_DESCRIPTIONS: u32 = 0;
const AUDIO_CHANNEL_LAYOUT_TAG_MONO: u32 = (100 << 16) | 1;
const AUDIO_CHANNEL_LAYOUT_TAG_STEREO: u32 = (101 << 16) | 2;
const AUDIO_CONVERTER_NO_ERROR: OSStatus = 0;
const AUDIO_CONVERTER_NOT_ENOUGH_DATA: OSStatus = 1;
const SRT_OPT_SNDSYN: c_int = 1;
const SRT_OPT_RCVSYN: c_int = 2;
const SRT_OPT_FC: c_int = 4;
const SRT_OPT_SNDBUF: c_int = 5;
const SRT_OPT_RCVBUF: c_int = 6;
const SRT_OPT_SENDER: c_int = 21;
const SRT_OPT_TRANSTYPE: c_int = 50;
const SRT_TRANSTYPE_LIVE: c_int = 0;
const SRT_OPT_LATENCY: c_int = 23;
const SRT_OPT_PEER_LATENCY: c_int = 44;
const SRT_OPT_PAYLOAD_SIZE: c_int = 49;
const SRT_OPT_STREAM_ID: c_int = 46;
const SRT_OPT_CONGESTION: c_int = 47;
const SRT_OPT_PASSPHRASE: c_int = 26;
const SRT_OPT_PBKEYLEN: c_int = 27;
const SRT_OPT_MAXBW: c_int = 16;
const SRT_OPT_INPUTBW: c_int = 24;
const SRT_OPT_OHEADBW: c_int = 25;
const SRT_OPT_TLPKTDROP: c_int = 31;
const SRT_OPT_CONNECT_TIMEOUT: c_int = 36;
const SRT_EPOLL_OUT: c_int = 4;
const SRT_EPOLL_ERR: c_int = 8;
const SRT_EPOLL_WRITE_EVENTS: c_int = SRT_EPOLL_OUT | SRT_EPOLL_ERR;
const SRT_EASYNCSND: c_int = 6001;
const SRT_ETIMEOUT: c_int = 6003;
const SRT_EPOLL_WAIT_SLICE_MS: u64 = 25;
const SRT_TS_PACKET_SIZE: usize = 188;

#[repr(C)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const CMTIME_INDEFINITE: CMTime = CMTime {
    value: 1,
    timescale: 0,
    flags: 0,
    epoch: 0,
};

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct AudioChannelDescription {
    channel_label: u32,
    channel_flags: u32,
    coordinates: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioValueRange {
    minimum: f64,
    maximum: f64,
}

#[repr(C)]
struct AudioStreamPacketDescription {
    start_offset: i64,
    variable_frames_in_packet: u32,
    data_byte_size: u32,
}

#[repr(C)]
struct SockaddrIn {
    sin_len: u8,
    sin_family: u8,
    sin_port: [u8; 2],
    sin_addr: [u8; 4],
    sin_zero: [u8; 8],
}

#[repr(C)]
struct SockaddrIn6 {
    sin6_len: u8,
    sin6_family: u8,
    sin6_port: [u8; 2],
    sin6_flowinfo: u32,
    sin6_addr: [u8; 16],
    sin6_scope_id: u32,
}

unsafe extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_ConstantBitRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: CFStringRef;
    static kVTProfileLevel_HEVC_Main10_AutoLevel: CFStringRef;
    static kVTProfileLevel_HEVC_Main_AutoLevel: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    static kCMSampleAttachmentKey_NotSync: CFStringRef;

    fn CFRelease(value: CFTypeRef);
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        number_type: c_int,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFArrayGetCount(array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dictionary: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFBooleanGetValue(value: CFTypeRef) -> u8;
    fn CFNumberGetValue(
        number: CFNumberRef,
        number_type: c_int,
        value_ptr: *mut c_void,
    ) -> u8;

    fn VTCompressionSessionCreate(
        allocator: CFAllocatorRef,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: CFAllocatorRef,
        output_callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef)>,
        output_callback_ref_con: *mut c_void,
        session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVPixelBufferRef,
        presentation_timestamp: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(
        session: VTCompressionSessionRef,
        complete_until_presentation_timestamp: CMTime,
    ) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
    fn VTSessionSetProperty(
        session: VTCompressionSessionRef,
        key: CFStringRef,
        value: CFTypeRef,
    ) -> OSStatus;
    fn VTSessionCopyProperty(
        session: VTCompressionSessionRef,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        value_out: *mut c_void,
    ) -> OSStatus;
    fn CVPixelBufferCreate(
        allocator: CFAllocatorRef,
        width: usize,
        height: usize,
        pixel_format_type: u32,
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> OSStatus;
    fn CVPixelBufferLockBaseAddress(buffer: CVPixelBufferRef, lock_flags: u64) -> OSStatus;
    fn CVPixelBufferUnlockBaseAddress(buffer: CVPixelBufferRef, unlock_flags: u64) -> OSStatus;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: CVPixelBufferRef, plane_index: usize) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: CVPixelBufferRef, plane_index: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(buffer: CVPixelBufferRef, plane_index: usize) -> usize;
    fn CVPixelBufferRelease(buffer: CVPixelBufferRef);
    fn CMSampleBufferGetFormatDescription(sample_buffer: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetDataBuffer(sample_buffer: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMSampleBufferGetSampleAttachmentsArray(
        sample_buffer: CMSampleBufferRef,
        create_if_necessary: u8,
    ) -> CFArrayRef;
    fn CMSampleBufferGetPresentationTimeStamp(sample_buffer: CMSampleBufferRef) -> CMTime;
    fn CMSampleBufferGetDecodeTimeStamp(sample_buffer: CMSampleBufferRef) -> CMTime;
    fn CMBlockBufferGetDataLength(block_buffer: CMBlockBufferRef) -> usize;
    fn CMBlockBufferCopyDataBytes(
        source_buffer: CMBlockBufferRef,
        offset_to_data: usize,
        data_length: usize,
        destination: *mut c_void,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        video_description: CMFormatDescriptionRef,
        parameter_set_index: usize,
        parameter_set_pointer_out: *mut *const u8,
        parameter_set_size_out: *mut usize,
        parameter_set_count_out: *mut usize,
        nal_unit_header_length_out: *mut i32,
    ) -> OSStatus;

    fn AudioConverterNew(
        in_format: *const AudioStreamBasicDescription,
        out_format: *const AudioStreamBasicDescription,
        out_converter: *mut AudioConverterRef,
    ) -> OSStatus;
    fn AudioConverterDispose(converter: AudioConverterRef) -> OSStatus;
    fn AudioConverterSetProperty(
        converter: AudioConverterRef,
        property_id: u32,
        property_size: u32,
        property_data: *const c_void,
    ) -> OSStatus;
    fn AudioConverterGetProperty(
        converter: AudioConverterRef,
        property_id: u32,
        property_size: *mut u32,
        property_data: *mut c_void,
    ) -> OSStatus;
    fn AudioConverterGetPropertyInfo(
        converter: AudioConverterRef,
        property_id: u32,
        property_size: *mut u32,
        property_writable: *mut u8,
    ) -> OSStatus;
    fn AudioConverterReset(converter: AudioConverterRef) -> OSStatus;
    fn AudioFormatGetProperty(
        property_id: u32,
        specifier_size: u32,
        specifier: *const c_void,
        property_data_size: *mut u32,
        property_data: *mut c_void,
    ) -> OSStatus;
    fn AudioConverterFillComplexBuffer(
        converter: AudioConverterRef,
        input_proc: unsafe extern "C" fn(
            AudioConverterRef,
            *mut u32,
            *mut AudioBufferList,
            *mut *mut AudioStreamPacketDescription,
            *mut c_void,
        ) -> OSStatus,
        input_proc_user_data: *mut c_void,
        io_output_data_packet_size: *mut u32,
        out_output_data: *mut AudioBufferList,
        out_packet_description: *mut *mut AudioStreamPacketDescription,
    ) -> OSStatus;

    fn srt_startup() -> c_int;
    fn srt_create_socket() -> SRTSOCKET;
    fn srt_close(socket: SRTSOCKET) -> c_int;
    fn srt_setsockflag(
        socket: SRTSOCKET,
        option: c_int,
        option_value: *const c_void,
        option_len: c_int,
    ) -> c_int;
    fn srt_getsockflag(
        socket: SRTSOCKET,
        option: c_int,
        option_value: *mut c_void,
        option_len: *mut c_int,
    ) -> c_int;
    fn srt_bstats(
        socket: SRTSOCKET,
        stats: *mut SrtTraceBStats,
        clear: c_int,
    ) -> c_int;
    fn srt_getsndbuffer(
        socket: SRTSOCKET,
        blocks: *mut usize,
        bytes: *mut usize,
    ) -> c_int;
    fn srt_bind(socket: SRTSOCKET, address: *const c_void, name_length: c_int) -> c_int;
    fn srt_connect(socket: SRTSOCKET, address: *const c_void, name_length: c_int) -> c_int;
    fn srt_epoll_create() -> c_int;
    fn srt_epoll_add_usock(eid: c_int, socket: SRTSOCKET, events: *const c_int) -> c_int;
    fn srt_epoll_wait(
        eid: c_int,
        readfds: *mut SRTSOCKET,
        rnum: *mut c_int,
        writefds: *mut SRTSOCKET,
        wnum: *mut c_int,
        timeout_ms: i64,
        lrfds: *mut c_int,
        lrnum: *mut c_int,
        lwfds: *mut c_int,
        lwnum: *mut c_int,
    ) -> c_int;
    fn srt_epoll_release(eid: c_int) -> c_int;
    fn srt_sendmsg(
        socket: SRTSOCKET,
        buffer: *const c_char,
        length: c_int,
        ttl: c_int,
        in_order: c_int,
    ) -> c_int;
    fn srt_getlasterror(error: *mut c_int) -> c_int;
    fn srt_getlasterror_str() -> *const c_char;
    fn strimserver_obs_log(message: *const c_char);
}

#[repr(C)]
struct SrtTraceBStats {
    ms_time_stamp: i64,
    pkt_sent_total: i64,
    pkt_recv_total: i64,
    pkt_snd_loss_total: i32,
    pkt_rcv_loss_total: i32,
    pkt_retrans_total: i32,
    pkt_sent_ack_total: i32,
    pkt_recv_ack_total: i32,
    pkt_sent_nak_total: i32,
    pkt_recv_nak_total: i32,
    us_snd_duration_total: i64,
    pkt_snd_drop_total: i32,
    pkt_rcv_drop_total: i32,
    pkt_rcv_undecrypt_total: i32,
    byte_sent_total: u64,
    byte_recv_total: u64,
    byte_rcv_loss_total: u64,
    byte_retrans_total: u64,
    byte_snd_drop_total: u64,
    byte_rcv_drop_total: u64,
    byte_rcv_undecrypt_total: u64,
    pkt_sent: i64,
    pkt_recv: i64,
    pkt_snd_loss: i32,
    pkt_rcv_loss: i32,
    pkt_retrans: i32,
    pkt_rcv_retrans: i32,
    pkt_sent_ack: i32,
    pkt_recv_ack: i32,
    pkt_sent_nak: i32,
    pkt_recv_nak: i32,
    mbps_send_rate: f64,
    mbps_recv_rate: f64,
    us_snd_duration: i64,
    pkt_reorder_distance: i32,
    pkt_rcv_avg_belated_time: f64,
    pkt_rcv_belated: i64,
    pkt_snd_drop: i32,
    pkt_rcv_drop: i32,
    pkt_rcv_undecrypt: i32,
    byte_sent: u64,
    byte_recv: u64,
    byte_rcv_loss: u64,
    byte_retrans: u64,
    byte_snd_drop: u64,
    byte_rcv_drop: u64,
    byte_rcv_undecrypt: u64,
    us_pkt_snd_period: f64,
    pkt_flow_window: i32,
    pkt_congestion_window: i32,
    pkt_flight_size: i32,
    ms_rtt: f64,
    mbps_bandwidth: f64,
    byte_avail_snd_buf: i32,
    byte_avail_rcv_buf: i32,
    mbps_max_bw: f64,
    byte_mss: i32,
    pkt_snd_buf: i32,
    byte_snd_buf: i32,
    ms_snd_buf: i32,
    ms_snd_tsb_pd_delay: i32,
    pkt_rcv_buf: i32,
    byte_rcv_buf: i32,
    ms_rcv_buf: i32,
    ms_rcv_tsb_pd_delay: i32,
    pkt_snd_filter_extra_total: i32,
    pkt_rcv_filter_extra_total: i32,
    pkt_rcv_filter_supply_total: i32,
    pkt_rcv_filter_loss_total: i32,
    pkt_snd_filter_extra: i32,
    pkt_rcv_filter_extra: i32,
    pkt_rcv_filter_supply: i32,
    pkt_rcv_filter_loss: i32,
    pkt_reorder_tolerance: i32,
    pkt_sent_unique_total: i64,
    pkt_recv_unique_total: i64,
    byte_sent_unique_total: u64,
    byte_recv_unique_total: u64,
    pkt_sent_unique: i64,
    pkt_recv_unique: i64,
    byte_sent_unique: u64,
    byte_recv_unique: u64,
}

#[derive(Default)]
struct VtOutputInner {
    frames: VecDeque<EncodedVideo>,
    error: Option<String>,
    pending: usize,
}

struct VtOutputQueue {
    inner: Mutex<VtOutputInner>,
    ready: Condvar,
}

impl VtOutputQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(VtOutputInner::default()),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, VtOutputInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn wait_pending_zero(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.lock();
        while inner.pending != 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline - now;
            let (guard, result) = self
                .ready
                .wait_timeout(inner, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner = guard;
            if result.timed_out() {
                return inner.pending == 0;
            }
        }
        true
    }
}

pub struct VtVideoEncoder {
    session: Option<VTCompressionSessionRef>,
    output: Arc<VtOutputQueue>,
    pixel_format: PixelFormat,
    color_range: ColorRange,
    fps: u32,
    target_bitrate_kbps: u32,
    constant_bit_rate: bool,
    log_started: Instant,
    log_bytes: u64,
    log_frames: u64,
    log_keyframes: u64,
    logged_first_frame: bool,
}

unsafe impl Send for VtVideoEncoder {}

fn obs_log(message: String) {
    let sanitized = message.replace('\0', " ");
    let Ok(text) = CString::new(sanitized) else {
        return;
    };
    unsafe { strimserver_obs_log(text.as_ptr()) };
}

fn copy_number_property(
    session: VTCompressionSessionRef,
    key: CFStringRef,
) -> Result<Option<i64>, String> {
    let mut value: CFTypeRef = ptr::null();
    let status = unsafe {
        VTSessionCopyProperty(
            session,
            key,
            kCFAllocatorDefault,
            &mut value as *mut CFTypeRef as *mut c_void,
        )
    };
    if status != 0 {
        return Err(format!("status {status}"));
    }
    if value.is_null() {
        return Ok(None);
    }
    let mut number: i64 = 0;
    let converted = unsafe {
        CFNumberGetValue(
            value as CFNumberRef,
            K_CF_NUMBER_SINT64_TYPE,
            &mut number as *mut i64 as *mut c_void,
        )
    };
    unsafe { CFRelease(value) };
    if converted == 0 {
        return Err("value is not numeric".to_owned());
    }
    Ok(Some(number))
}

fn log_number_property(
    session: VTCompressionSessionRef,
    name: &str,
    key: CFStringRef,
    requested: i64,
) {
    match copy_number_property(session, key) {
        Ok(Some(value)) => obs_log(format!(
            "VT property {name}: requested={requested} readback={value}"
        )),
        Ok(None) => obs_log(format!(
            "VT property {name}: requested={requested} readback=<null>"
        )),
        Err(error) => obs_log(format!(
            "VT property {name}: requested={requested} readback failed: {error}"
        )),
    }
}

fn property_status(name: &str, status: OSStatus) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "VTSessionSetProperty({name}) failed with status {status}"
        ))
    }
}

impl VtVideoEncoder {
    pub fn new(config: &VideoConfig) -> Result<Self, String> {
        let pixel_format = config.pixel_format;
        let profile = match config.profile.as_str() {
            "main10" => unsafe { kVTProfileLevel_HEVC_Main10_AutoLevel },
            "main" => unsafe { kVTProfileLevel_HEVC_Main_AutoLevel },
            other => return Err(format!("unsupported VideoToolbox HEVC profile: {other}")),
        };
        let mut session = ptr::null_mut();
        let output = Arc::new(VtOutputQueue::new());
        let output_refcon = Arc::as_ptr(&output) as *mut c_void;
        let status = unsafe {
            let keys: [*const c_void; 1] =
                [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder];
            let values: [*const c_void; 1] = [kCFBooleanTrue];
            let encoder_specification = CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
            );
            if encoder_specification.is_null() {
                return Err("CFDictionaryCreate encoder specification failed".to_owned());
            }
            let result = VTCompressionSessionCreate(
                kCFAllocatorDefault,
                config.width as i32,
                config.height as i32,
                HEVC_CODEC_TYPE,
                encoder_specification,
                ptr::null(),
                ptr::null(),
                Some(vt_output_callback),
                output_refcon,
                &mut session,
            );
            CFRelease(encoder_specification);
            result
        };
        if status != 0 || session.is_null() {
            return Err(format!("VTCompressionSessionCreate failed with status {status}"));
        }
        let mut encoder = Self {
            session: Some(session),
            output,
            pixel_format,
            color_range: config.color_range,
            fps: config.fps,
            target_bitrate_kbps: config.bitrate_kbps,
            constant_bit_rate: config.constant_bit_rate,
            log_started: Instant::now(),
            log_bytes: 0,
            log_frames: 0,
            log_keyframes: 0,
            logged_first_frame: false,
        };
        encoder.set_bool_property(
            "RealTime",
            unsafe { kVTCompressionPropertyKey_RealTime },
            config.realtime,
        )?;
        let gop_size = i32::try_from(config.gop_size)
            .map_err(|_| format!("unsupported GOP size {}", config.gop_size))?;
        encoder.set_number_property(
            "MaxKeyFrameInterval",
            unsafe { kVTCompressionPropertyKey_MaxKeyFrameInterval },
            gop_size,
            K_CF_NUMBER_INT_TYPE,
        )?;
        encoder.set_bool_property(
            "AllowFrameReordering",
            unsafe { kVTCompressionPropertyKey_AllowFrameReordering },
            config.bframes > 0,
        )?;
        encoder.set_string_property(
            "ProfileLevel",
            unsafe { kVTCompressionPropertyKey_ProfileLevel },
            profile,
        )?;
        let requested_bitrate = i64::from(config.bitrate_kbps) * 1000;
        let bitrate = i32::try_from(requested_bitrate)
            .map_err(|_| format!("unsupported bitrate {}", requested_bitrate))?;
        if config.constant_bit_rate {
            encoder.set_number_property(
                "ConstantBitRate",
                unsafe { kVTCompressionPropertyKey_ConstantBitRate },
                bitrate,
                K_CF_NUMBER_SINT32_TYPE,
            )?;
        } else {
            encoder.set_number_property(
                "AverageBitRate",
                unsafe { kVTCompressionPropertyKey_AverageBitRate },
                bitrate,
                K_CF_NUMBER_SINT32_TYPE,
            )?;
        }
        obs_log(format!(
            "VT setup: {}x{}@{} profile={} pixel_format={:?} range={:?} bitrate_kbps={} mode={} gop={} bframes={} realtime={}",
            config.width,
            config.height,
            config.fps,
            config.profile,
            config.pixel_format,
            config.color_range,
            config.bitrate_kbps,
            if config.constant_bit_rate { "cbr" } else { "average" },
            config.gop_size,
            config.bframes,
            config.realtime
        ));
        if config.constant_bit_rate {
            log_number_property(
                session,
                "ConstantBitRate",
                unsafe { kVTCompressionPropertyKey_ConstantBitRate },
                requested_bitrate,
            );
        } else {
            log_number_property(
                session,
                "AverageBitRate",
                unsafe { kVTCompressionPropertyKey_AverageBitRate },
                requested_bitrate,
            );
        }
        let prepare_status = unsafe { VTCompressionSessionPrepareToEncodeFrames(session) };
        if prepare_status != 0 {
            encoder.close_session();
            return Err(format!(
                "VTCompressionSessionPrepareToEncodeFrames failed with status {prepare_status}"
            ));
        }
        Ok(encoder)
    }

    fn record_encode_stats(&mut self, frame: &EncodedVideo) {
        self.log_bytes = self.log_bytes.saturating_add(frame.data.len() as u64);
        self.log_frames = self.log_frames.saturating_add(1);
        if frame.keyframe {
            self.log_keyframes = self.log_keyframes.saturating_add(1);
        }
        if !self.logged_first_frame {
            self.logged_first_frame = true;
            obs_log(format!(
                "VT first encoded frame: bytes={} keyframe={}",
                frame.data.len(),
                frame.keyframe
            ));
        }
        let elapsed = self.log_started.elapsed();
        if elapsed < Duration::from_secs(5) {
            return;
        }
        let seconds = elapsed.as_secs_f64();
        let mbps = self.log_bytes as f64 * 8.0 / seconds / 1_000_000.0;
        let fps = self.log_frames as f64 / seconds;
        let average_frame_bytes = self.log_bytes / self.log_frames;
        obs_log(format!(
            "VT encode stats: frames={} fps={:.1} bytes={} Mbps={:.2} avg_frame_bytes={} keyframes={} target_kbps={} cbr={}",
            self.log_frames,
            fps,
            self.log_bytes,
            mbps,
            average_frame_bytes,
            self.log_keyframes,
            self.target_bitrate_kbps,
            self.constant_bit_rate
        ));
        self.log_started = Instant::now();
        self.log_bytes = 0;
        self.log_frames = 0;
        self.log_keyframes = 0;
    }

    fn set_number_property(
        &mut self,
        name: &str,
        key: CFStringRef,
        value: i32,
        number_type: c_int,
    ) -> Result<(), String> {
        let session = self.session.ok_or_else(|| "video encoder session is closed".to_owned())?;
        let status = unsafe {
            let number = cf_number_i32(value, number_type);
            if number.is_null() {
                return Err("CFNumberCreate failed".to_owned());
            }
            let result = VTSessionSetProperty(session, key, number);
            CFRelease(number);
            result
        };
        property_status(name, status)
    }

    fn set_bool_property(
        &mut self,
        name: &str,
        key: CFStringRef,
        value: bool,
    ) -> Result<(), String> {
        let session = self.session.ok_or_else(|| "video encoder session is closed".to_owned())?;
        let status = unsafe {
            let cf_value = if value { kCFBooleanTrue } else { kCFBooleanFalse };
            VTSessionSetProperty(session, key, cf_value)
        };
        property_status(name, status)
    }

    fn set_string_property(
        &mut self,
        name: &str,
        key: CFStringRef,
        value: CFStringRef,
    ) -> Result<(), String> {
        let session = self.session.ok_or_else(|| "video encoder session is closed".to_owned())?;
        let status = unsafe { VTSessionSetProperty(session, key, value) };
        property_status(name, status)
    }

    fn create_pixel_buffer(&self, frame: &VideoFrame) -> Result<CVPixelBufferRef, String> {
        let pixel_format_type = pixel_format_type(self.pixel_format, self.color_range);
        let mut pixel_buffer = ptr::null_mut();
        let status = unsafe {
            let empty = CFDictionaryCreate(
                kCFAllocatorDefault,
                ptr::null(),
                ptr::null(),
                0,
                &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
            );
            if empty.is_null() {
                return Err("CFDictionaryCreate failed".to_owned());
            }
            let keys: [*const c_void; 1] = [kCVPixelBufferIOSurfacePropertiesKey];
            let values: [*const c_void; 1] = [empty];
            let attributes = CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
            );
            CFRelease(empty);
            if attributes.is_null() {
                return Err("CFDictionaryCreate failed".to_owned());
            }
            let result = CVPixelBufferCreate(
                kCFAllocatorDefault,
                frame.width as usize,
                frame.height as usize,
                pixel_format_type,
                attributes,
                &mut pixel_buffer,
            );
            CFRelease(attributes);
            result
        };
        if status != 0 || pixel_buffer.is_null() {
            return Err(format!("CVPixelBufferCreate failed with status {status}"));
        }
        let lock_status = unsafe { CVPixelBufferLockBaseAddress(pixel_buffer, 0) };
        if lock_status != 0 {
            unsafe { CVPixelBufferRelease(pixel_buffer) };
            return Err(format!("CVPixelBufferLockBaseAddress failed with status {lock_status}"));
        }
        for plane_index in 0..2usize {
            let result = copy_plane(
                &frame.planes,
                &frame.linesize,
                frame.format,
                frame.height,
                pixel_buffer,
                plane_index,
            );
            if let Err(message) = result {
                unsafe {
                    CVPixelBufferUnlockBaseAddress(pixel_buffer, 0);
                    CVPixelBufferRelease(pixel_buffer);
                }
                return Err(message);
            }
        }
        let unlock_status = unsafe { CVPixelBufferUnlockBaseAddress(pixel_buffer, 0) };
        if unlock_status != 0 {
            unsafe { CVPixelBufferRelease(pixel_buffer) };
            return Err(format!("CVPixelBufferUnlockBaseAddress failed with status {unlock_status}"));
        }
        Ok(pixel_buffer)
    }

    fn close_session(&mut self) {
        if let Some(session) = self.session.take() {
            let status = unsafe { VTCompressionSessionCompleteFrames(session, CMTIME_INDEFINITE) };
            if status != 0 {
                obs_log(format!(
                    "VTCompressionSessionCompleteFrames during close failed with status {status}"
                ));
            }
            if !self.output.wait_pending_zero(Duration::from_secs(5)) {
                obs_log("VideoToolbox callbacks still pending after close".to_owned());
                std::mem::forget(Arc::clone(&self.output));
            }
            let mut inner = self.output.lock();
            inner.frames.clear();
            inner.error = None;
            drop(inner);
            unsafe {
                VTCompressionSessionInvalidate(session);
                CFRelease(session);
            }
        }
    }
}

fn copy_plane(
    planes: &[Vec<u8>],
    linesizes: &[u32],
    format: PixelFormat,
    height: u32,
    pixel_buffer: CVPixelBufferRef,
    plane_index: usize,
) -> Result<(), String> {
    let Some(plane) = planes.get(plane_index) else {
        return Err("video frame missing plane".to_owned());
    };
    let Some(&source_stride) = linesizes.get(plane_index) else {
        return Err("video frame missing linesize".to_owned());
    };
    let destination = unsafe { CVPixelBufferGetBaseAddressOfPlane(pixel_buffer, plane_index) };
    let destination_stride = unsafe { CVPixelBufferGetBytesPerRowOfPlane(pixel_buffer, plane_index) };
    let destination_height = unsafe { CVPixelBufferGetHeightOfPlane(pixel_buffer, plane_index) };
    if destination.is_null() {
        return Err("pixel buffer plane is unavailable".to_owned());
    }
    let source_height = plane_height(format, height, plane_index)
        .ok_or_else(|| "video frame missing plane height".to_owned())?;
    let copy_stride = (source_stride as usize).min(destination_stride);
    let rows = (source_height as usize).min(destination_height);
    if source_stride as usize * source_height as usize > plane.len() {
        return Err("video frame plane is shorter than its declared geometry".to_owned());
    }
    for row in 0..rows {
        let source_offset = row * source_stride as usize;
        let destination_offset = row * destination_stride;
        unsafe {
            ptr::copy_nonoverlapping(
                plane.as_ptr().add(source_offset),
                (destination as *mut u8).add(destination_offset),
                copy_stride,
            );
        }
    }
    Ok(())
}

fn plane_height(format: PixelFormat, height: u32, plane_index: usize) -> Option<u32> {
    match (format, plane_index) {
        (_, 0) => Some(height),
        (PixelFormat::P010Le | PixelFormat::Nv12, 1) => Some(height.div_ceil(2)),
        _ => None,
    }
}

impl Drop for VtVideoEncoder {
    fn drop(&mut self) {
        self.close_session();
    }
}

impl VideoEncoder for VtVideoEncoder {
    fn send_frame(&mut self, frame: &VideoFrame, force_idr: bool) -> Result<(), String> {
        let session = self.session.ok_or_else(|| "video encoder session is closed".to_owned())?;
        let pixel_buffer = self.create_pixel_buffer(frame)?;
        let duration = CMTime {
            value: 1,
            timescale: self.fps as i32,
            flags: 1,
            epoch: 0,
        };
        let pts = CMTime {
            value: (frame.timestamp_ns as i128 * 1_000_000 / 1_000_000_000) as i64,
            timescale: 1_000_000,
            flags: 1,
            epoch: 0,
        };
        let frame_properties = if force_idr {
            unsafe {
                let keys: [*const c_void; 1] = [kVTEncodeFrameOptionKey_ForceKeyFrame];
                let values: [*const c_void; 1] = [kCFBooleanTrue];
                CFDictionaryCreate(
                    kCFAllocatorDefault,
                    keys.as_ptr(),
                    values.as_ptr(),
                    1,
                    &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
                    &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
                )
            }
        } else {
            ptr::null()
        };
        let accepted = {
            let mut inner = self.output.lock();
            if let Some(error) = inner.error.clone() {
                Err(error)
            } else {
                inner.pending = inner.pending.saturating_add(1);
                Ok(())
            }
        };
        if let Err(error) = accepted {
            if !frame_properties.is_null() {
                unsafe { CFRelease(frame_properties) };
            }
            unsafe { CVPixelBufferRelease(pixel_buffer) };
            return Err(error);
        }
        let encode_status = unsafe {
            VTCompressionSessionEncodeFrame(
                session,
                pixel_buffer,
                pts,
                duration,
                frame_properties,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if !frame_properties.is_null() {
            unsafe { CFRelease(frame_properties) };
        }
        unsafe { CVPixelBufferRelease(pixel_buffer) };
        if encode_status != 0 {
            let mut inner = self.output.lock();
            inner.pending = inner.pending.saturating_sub(1);
            return Err(format!(
                "VTCompressionSessionEncodeFrame failed with status {encode_status}"
            ));
        }
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<Option<EncodedVideo>, String> {
        let frame = {
            let mut inner = self.output.lock();
            if let Some(error) = inner.error.clone() {
                return Err(error);
            }
            inner.frames.pop_front()
        };
        if let Some(frame) = frame {
            self.record_encode_stats(&frame);
            return Ok(Some(frame));
        }
        Ok(None)
    }

    fn flush(&mut self) -> Result<(), String> {
        let session = self.session.ok_or_else(|| "video encoder session is closed".to_owned())?;
        let status =
            unsafe { VTCompressionSessionCompleteFrames(session, CMTIME_INDEFINITE) };
        if status != 0 {
            return Err(format!(
                "VTCompressionSessionCompleteFrames failed with status {status}"
            ));
        }
        if !self.output.wait_pending_zero(Duration::from_secs(5)) {
            return Err("VideoToolbox callbacks still pending after flush".to_owned());
        }
        Ok(())
    }

    fn reset(&mut self) -> Result<(), String> {
        self.flush()?;
        let mut inner = self.output.lock();
        inner.frames.clear();
        inner.error = None;
        Ok(())
    }

    fn close(&mut self) {
        self.close_session();
    }
}

unsafe extern "C" fn vt_output_callback(
    ref_con: *mut c_void,
    _source_frame: *mut c_void,
    status: OSStatus,
    info_flags: u32,
    sample_buffer: CMSampleBufferRef,
) {
    let queue = unsafe { &*(ref_con as *const VtOutputQueue) };
    let result = if status != 0 {
        Err(format!("VideoToolbox encode callback failed with status {status}"))
    } else if info_flags & VT_ENCODE_INFO_FRAME_DROPPED != 0 {
        Err("VideoToolbox dropped an encoded frame".to_owned())
    } else {
        parse_sample_buffer(sample_buffer)
    };
    let mut inner = queue.lock();
    inner.pending = inner.pending.saturating_sub(1);
    match result {
        Ok(frame) => {
            if inner.error.is_none() {
                inner.frames.push_back(frame);
            }
        }
        Err(message) => {
            if inner.error.is_none() {
                inner.error = Some(message);
                inner.frames.clear();
            }
        }
    }
    queue.ready.notify_all();
}

fn parse_sample_buffer(sample_buffer: CMSampleBufferRef) -> Result<EncodedVideo, String> {
    let format = unsafe { CMSampleBufferGetFormatDescription(sample_buffer) };
    if format.is_null() {
        return Err("VideoToolbox sample buffer has no format description".to_owned());
    }
    let keyframe = is_keyframe(sample_buffer);
    let mut data = Vec::new();
    let mut nal_unit_header_length = 4i32;
    if keyframe {
        let mut count = 0usize;
        let mut ignored_pointer: *const u8 = ptr::null();
        let mut ignored_size = 0usize;
        let parameter_count_status = unsafe {
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                format,
                0,
                &mut ignored_pointer,
                &mut ignored_size,
                &mut count,
                &mut nal_unit_header_length,
            )
        };
        if parameter_count_status != 0 {
            return Err(format!(
                "CMVideoFormatDescriptionGetHEVCParameterSetAtIndex failed with status {parameter_count_status}"
            ));
        }
        for index in 0..count {
            let mut pointer = ptr::null();
            let mut size = 0usize;
            let status = unsafe {
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    format,
                    index,
                    &mut pointer,
                    &mut size,
                    &mut count,
                    &mut nal_unit_header_length,
                )
            };
            if status != 0 || pointer.is_null() {
                return Err(format!(
                    "CMVideoFormatDescriptionGetHEVCParameterSetAtIndex failed with status {status}"
                ));
            }
            let parameter_set = unsafe { std::slice::from_raw_parts(pointer, size) };
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(parameter_set);
        }
    }
    let block = unsafe { CMSampleBufferGetDataBuffer(sample_buffer) };
    if block.is_null() {
        return Err("VideoToolbox sample buffer has no data buffer".to_owned());
    }
    let length = unsafe { CMBlockBufferGetDataLength(block) };
    let mut raw = vec![0u8; length];
    let status = unsafe {
        CMBlockBufferCopyDataBytes(block, 0, length, raw.as_mut_ptr() as *mut c_void)
    };
    if status != 0 {
        return Err(format!("CMBlockBufferCopyDataBytes failed with status {status}"));
    }
    let prefix_length = match nal_unit_header_length {
        1 | 2 | 4 => nal_unit_header_length as usize,
        _ => 4usize,
    };
    let mut offset = 0usize;
    while offset < raw.len() {
        if offset + prefix_length > raw.len() {
            return Err("VideoToolbox sample has a truncated NAL length prefix".to_owned());
        }
        let mut nal_length = 0usize;
        for index in 0..prefix_length {
            nal_length = (nal_length << 8) | raw[offset + index] as usize;
        }
        offset += prefix_length;
        if nal_length == 0 || offset + nal_length > raw.len() {
            return Err("VideoToolbox sample has an invalid NAL length".to_owned());
        }
        data.extend_from_slice(&[0, 0, 0, 1]);
        data.extend_from_slice(&raw[offset..offset + nal_length]);
        offset += nal_length;
    }
    if data.is_empty() {
        return Err("VideoToolbox sample contains no NAL units".to_owned());
    }
    let presentation_time = unsafe { CMSampleBufferGetPresentationTimeStamp(sample_buffer) };
    let decode_time = unsafe { CMSampleBufferGetDecodeTimeStamp(sample_buffer) };
    let pts_ns = cmtime_to_ns(presentation_time).unwrap_or(0);
    let dts_ns = cmtime_to_ns(decode_time).unwrap_or(pts_ns).min(pts_ns);
    Ok(EncodedVideo {
        data,
        keyframe,
        pts_ns,
        dts_ns,
    })
}

fn is_keyframe(sample_buffer: CMSampleBufferRef) -> bool {
    let attachments = unsafe { CMSampleBufferGetSampleAttachmentsArray(sample_buffer, 0) };
    if attachments.is_null() || unsafe { CFArrayGetCount(attachments) } <= 0 {
        return true;
    }
    let dictionary = unsafe { CFArrayGetValueAtIndex(attachments, 0) };
    if dictionary.is_null() {
        return true;
    }
    let value = unsafe { CFDictionaryGetValue(dictionary, kCMSampleAttachmentKey_NotSync) };
    if value.is_null() {
        return true;
    }
    let not_sync = unsafe { CFBooleanGetValue(value) } != 0;
    !not_sync
}

fn cmtime_to_ns(time: CMTime) -> Option<u64> {
    if time.timescale <= 0 || time.value < 0 {
        return None;
    }
    let nanos = u128::from(time.value as u64) * 1_000_000_000u128
        / u128::from(time.timescale as u32);
    Some(nanos as u64)
}

fn pixel_format_type(pixel_format: PixelFormat, color_range: ColorRange) -> u32 {
    match (pixel_format, color_range) {
        (PixelFormat::P010Le, ColorRange::Tv) => PIXEL_FORMAT_P010_VIDEO_RANGE,
        (PixelFormat::P010Le, ColorRange::Full) => PIXEL_FORMAT_P010_FULL_RANGE,
        (PixelFormat::Nv12, ColorRange::Tv) => PIXEL_FORMAT_NV12_VIDEO_RANGE,
        (PixelFormat::Nv12, ColorRange::Full) => PIXEL_FORMAT_NV12_FULL_RANGE,
    }
}

unsafe fn cf_number_i32(value: i32, number_type: c_int) -> CFNumberRef {
    unsafe {
        CFNumberCreate(
            kCFAllocatorDefault,
            number_type,
            &value as *const i32 as *const c_void,
        )
    }
}

fn audio_channel_label(index: usize) -> u32 {
    match index {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        4 => 33,
        5 => 34,
        6 => 5,
        7 => 6,
        other => (other + 1) as u32,
    }
}

fn write_u32_ne(layout: &mut [u8], offset: usize, value: u32) {
    layout[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}

fn audio_channel_layout(layout_tag: u32, channels: u16, use_descriptions: bool) -> Vec<u8> {
    let description_size = std::mem::size_of::<AudioChannelDescription>();
    let header_size = 3 * std::mem::size_of::<u32>();
    let channel_count = usize::from(channels);
    let mut layout = vec![0u8; header_size + channel_count * description_size];
    write_u32_ne(&mut layout, 0, layout_tag);
    write_u32_ne(&mut layout, 4, 0);
    write_u32_ne(
        &mut layout,
        8,
        if use_descriptions {
            channel_count as u32
        } else {
            0
        },
    );
    if use_descriptions {
        for index in 0..channel_count {
            write_u32_ne(
                &mut layout,
                header_size + index * description_size,
                audio_channel_label(index),
            );
        }
    }
    layout
}

fn set_audio_channel_layout(
    converter: AudioConverterRef,
    property_id: u32,
    layout: &[u8],
) -> Result<(), String> {
    let status = unsafe {
        AudioConverterSetProperty(
            converter,
            property_id,
            layout.len() as u32,
            layout.as_ptr() as *const c_void,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "AudioConverterSetProperty channel layout {property_id:#x} failed with status {status}"
        ))
    }
}

fn clamp_audio_bitrate(converter: AudioConverterRef, requested: u32) -> u32 {
    let property = AUDIO_CONVERTER_APPLICABLE_ENCODE_BIT_RATES;
    let mut size = 0u32;
    let status = unsafe {
        AudioConverterGetPropertyInfo(converter, property, &mut size, ptr::null_mut())
    };
    if status != 0 || size == 0 {
        return requested;
    }
    let count = (size as usize) / std::mem::size_of::<AudioValueRange>();
    if count == 0 {
        return requested;
    }
    let mut ranges = vec![
        AudioValueRange {
            minimum: 0.0,
            maximum: 0.0,
        };
        count
    ];
    let mut size = size_of_ranges(&ranges);
    let status = unsafe {
        AudioConverterGetProperty(
            converter,
            property,
            &mut size,
            ranges.as_mut_ptr() as *mut c_void,
        )
    };
    if status != 0 {
        return requested;
    }
    let count = (size as usize) / std::mem::size_of::<AudioValueRange>();
    let requested_f64 = f64::from(requested);
    let mut new_rate = requested;
    for range in ranges.iter().take(count) {
        if requested_f64 >= range.minimum && requested_f64 <= range.maximum {
            new_rate = requested;
            break;
        } else if requested_f64 > range.maximum {
            new_rate = range.maximum as u32;
        } else {
            new_rate = range.minimum as u32;
            break;
        }
    }
    if new_rate != requested {
        obs_log(format!(
            "audio bitrate {requested} not allowed; changing to {new_rate}"
        ));
    }
    new_rate
}

fn size_of_ranges(ranges: &[AudioValueRange]) -> u32 {
    (ranges.len() * std::mem::size_of::<AudioValueRange>()) as u32
}

struct AudioInputContext {
    samples: *const f32,
    channels: usize,
    frames_available: usize,
}

pub struct AudioToolboxEncoder {
    converter: Option<AudioConverterRef>,
    sample_rate: u32,
    channels: u16,
    frames_per_packet: usize,
    pending: VecDeque<f32>,
    pending_frames: usize,
    pending_pts_ns: Option<u64>,
    output_buffer: Vec<u8>,
}

unsafe impl Send for AudioToolboxEncoder {}

impl AudioToolboxEncoder {
    pub fn new(config: &AudioConfig) -> Result<Self, String> {
        if config.aac_at_mode > 3 {
            return Err(format!("unsupported aac_at_mode {}", config.aac_at_mode));
        }
        let channels = usize::from(config.channels);
        let bytes_per_frame = (channels * 4) as u32;
        let input = AudioStreamBasicDescription {
            sample_rate: f64::from(config.sample_rate),
            format_id: AUDIO_FORMAT_LINEAR_PCM,
            format_flags: AUDIO_FORMAT_FLAG_NATIVE_FLOAT_PACKED,
            bytes_per_packet: bytes_per_frame,
            frames_per_packet: 1,
            bytes_per_frame,
            channels_per_frame: channels as u32,
            bits_per_channel: 32,
            reserved: 0,
        };
        let mut output = AudioStreamBasicDescription {
            sample_rate: f64::from(config.sample_rate),
            format_id: AUDIO_FORMAT_MPEG4_AAC,
            format_flags: 0,
            bytes_per_packet: 0,
            frames_per_packet: 0,
            bytes_per_frame: 0,
            channels_per_frame: channels as u32,
            bits_per_channel: 0,
            reserved: 0,
        };
        let status = unsafe {
            let mut size = std::mem::size_of::<AudioStreamBasicDescription>() as u32;
            AudioFormatGetProperty(
                AUDIO_FORMAT_PROPERTY_FORMAT_INFO,
                0,
                ptr::null(),
                &mut size,
                &mut output as *mut AudioStreamBasicDescription as *mut c_void,
            )
        };
        if status != 0 {
            return Err(format!("AudioFormatGetProperty FormatInfo failed with status {status}"));
        }
        let mut converter = ptr::null_mut();
        let status = unsafe { AudioConverterNew(&input, &output, &mut converter) };
        if status != 0 || converter.is_null() {
            return Err(format!("AudioConverterNew failed with status {status}"));
        }
        let input_layout = audio_channel_layout(
            AUDIO_CHANNEL_LAYOUT_TAG_USE_CHANNEL_DESCRIPTIONS,
            config.channels,
            true,
        );
        if let Err(error) = set_audio_channel_layout(
            converter,
            AUDIO_CONVERTER_INPUT_CHANNEL_LAYOUT,
            &input_layout,
        ) {
            unsafe { AudioConverterDispose(converter) };
            return Err(error);
        }
        let (output_layout_tag, output_layout_descriptions) = match config.channels {
            1 => (AUDIO_CHANNEL_LAYOUT_TAG_MONO, false),
            2 => (AUDIO_CHANNEL_LAYOUT_TAG_STEREO, false),
            _ => (AUDIO_CHANNEL_LAYOUT_TAG_USE_CHANNEL_DESCRIPTIONS, true),
        };
        let output_layout = audio_channel_layout(
            output_layout_tag,
            config.channels,
            output_layout_descriptions,
        );
        if let Err(error) = set_audio_channel_layout(
            converter,
            AUDIO_CONVERTER_OUTPUT_CHANNEL_LAYOUT,
            &output_layout,
        ) {
            unsafe { AudioConverterDispose(converter) };
            return Err(error);
        }
        let rate_control = config.aac_at_mode;
        let status = unsafe {
            AudioConverterSetProperty(
                converter,
                AUDIO_CODEC_PROPERTY_BIT_RATE_CONTROL_MODE,
                std::mem::size_of::<u32>() as u32,
                &rate_control as *const u32 as *const c_void,
            )
        };
        if status != 0 {
            unsafe { AudioConverterDispose(converter) };
            return Err(format!(
                "AudioConverterSetProperty bit rate control mode failed with status {status}"
            ));
        }
        let quality = AUDIO_CONVERTER_CODEC_QUALITY_DEFAULT;
        let status = unsafe {
            AudioConverterSetProperty(
                converter,
                AUDIO_CONVERTER_CODEC_QUALITY,
                std::mem::size_of::<u32>() as u32,
                &quality as *const u32 as *const c_void,
            )
        };
        if status != 0 {
            unsafe { AudioConverterDispose(converter) };
            return Err(format!("AudioConverterSetProperty quality failed with status {status}"));
        }
        let bitrate = clamp_audio_bitrate(converter, config.bitrate_kbps * 1000);
        let status = unsafe {
            AudioConverterSetProperty(
                converter,
                AUDIO_CONVERTER_ENCODE_BIT_RATE,
                std::mem::size_of::<u32>() as u32,
                &bitrate as *const u32 as *const c_void,
            )
        };
        if status != 0 {
            unsafe { AudioConverterDispose(converter) };
            return Err(format!("AudioConverterSetProperty bitrate failed with status {status}"));
        }
        let mut output = output;
        let mut size = std::mem::size_of::<AudioStreamBasicDescription>() as u32;
        let status = unsafe {
            AudioConverterGetProperty(
                converter,
                AUDIO_CONVERTER_CURRENT_OUTPUT_STREAM_DESCRIPTION,
                &mut size,
                &mut output as *mut AudioStreamBasicDescription as *mut c_void,
            )
        };
        if status != 0 {
            unsafe { AudioConverterDispose(converter) };
            return Err(format!("AudioConverterGetProperty output format failed with status {status}"));
        }
        let frames_per_packet = if output.frames_per_packet > 0 {
            output.frames_per_packet as usize
        } else {
            1024
        };
        Ok(Self {
            converter: Some(converter),
            sample_rate: config.sample_rate,
            channels: config.channels,
            frames_per_packet,
            pending: VecDeque::new(),
            pending_frames: 0,
            pending_pts_ns: None,
            output_buffer: vec![0u8; 16_384],
        })
    }

    fn dispose_converter(&mut self) {
        if let Some(converter) = self.converter.take() {
            unsafe { AudioConverterDispose(converter) };
        }
    }

    fn encode_pending(&mut self, timestamp_ns: u64) -> Result<Option<EncodedAudio>, String> {
        let converter = self
            .converter
            .ok_or_else(|| "audio encoder converter is closed".to_owned())?;
        let channels = usize::from(self.channels);
        let frames_needed = self.frames_per_packet;
        if self.pending_frames < frames_needed {
            return Ok(None);
        }
        if self.pending_pts_ns.is_none() {
            self.pending_pts_ns = Some(timestamp_ns);
        }
        let available_frames = self.pending_frames.min(frames_needed);
        let samples: Vec<f32> = self.pending.iter().take(available_frames * channels).copied().collect();
        let mut input = AudioInputContext {
            samples: samples.as_ptr(),
            channels,
            frames_available: available_frames,
        };
        let mut output_list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: self.channels as u32,
                data_byte_size: self.output_buffer.len() as u32,
                data: self.output_buffer.as_mut_ptr() as *mut c_void,
            }],
        };
        let mut packet_description_pointer: *mut AudioStreamPacketDescription = ptr::null_mut();
        let mut packets = 1u32;
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                converter,
                audio_input_callback,
                &mut input as *mut AudioInputContext as *mut c_void,
                &mut packets,
                &mut output_list,
                &mut packet_description_pointer,
            )
        };
        if status != AUDIO_CONVERTER_NO_ERROR && status != AUDIO_CONVERTER_NOT_ENOUGH_DATA {
            return Err(format!("AudioConverterFillComplexBuffer failed with status {status}"));
        }
        for _ in 0..(frames_needed * channels).min(self.pending.len()) {
            self.pending.pop_front();
        }
        self.pending_frames = self.pending_frames.saturating_sub(frames_needed);
        let pts_ns = self.pending_pts_ns.take().unwrap_or(timestamp_ns);
        let next_pts = pts_ns.saturating_add(
            (u128::from(frames_needed as u64) * 1_000_000_000u128 / u128::from(self.sample_rate)) as u64,
        );
        self.pending_pts_ns = Some(next_pts);
        if packets == 0 || packet_description_pointer.is_null() {
            return Ok(None);
        }
        let packet_description = unsafe { &*packet_description_pointer };
        if packet_description.data_byte_size == 0 {
            return Ok(None);
        }
        let start = packet_description.start_offset as usize;
        let size = packet_description.data_byte_size as usize;
        if start + size > self.output_buffer.len() {
            return Err("AudioToolbox returned an invalid packet range".to_owned());
        }
        let payload = &self.output_buffer[start..start + size];
        let mut data = adts_header(payload.len(), self.sample_rate, self.channels)?;
        data.extend_from_slice(payload);
        Ok(Some(EncodedAudio { data, pts_ns }))
    }
}

impl Drop for AudioToolboxEncoder {
    fn drop(&mut self) {
        self.dispose_converter();
    }
}

impl AudioEncoder for AudioToolboxEncoder {
    fn encode(&mut self, frame: &AudioFrame) -> Result<Vec<EncodedAudio>, String> {
        if frame.sample_rate != self.sample_rate || frame.channels != self.channels {
            return Err("audio frame format does not match the configured AudioToolbox format".to_owned());
        }
        let expected = usize::try_from(frame.frames)
            .ok()
            .and_then(|frames| frames.checked_mul(usize::from(self.channels)))
            .ok_or_else(|| "audio frame sample count overflow".to_owned())?;
        if expected != frame.interleaved.len() {
            return Err("audio frame sample count does not match its declared frames".to_owned());
        }
        if self.pending_pts_ns.is_none() {
            self.pending_pts_ns = Some(frame.timestamp_ns);
        }
        self.pending.extend(frame.interleaved.iter().copied());
        self.pending_frames += frame.frames as usize;
        let mut packets = Vec::new();
        while self.pending_frames >= self.frames_per_packet {
            let packet = self.encode_pending(frame.timestamp_ns)?;
            match packet {
                Some(packet) => packets.push(packet),
                None => break,
            }
        }
        Ok(packets)
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.pending_frames = 0;
        self.pending_pts_ns = None;
        if let Some(converter) = self.converter {
            unsafe { AudioConverterReset(converter) };
        }
    }

    fn close(&mut self) {
        self.dispose_converter();
    }
}

unsafe extern "C" fn audio_input_callback(
    _converter: AudioConverterRef,
    io_number_data_packets: *mut u32,
    io_data: *mut AudioBufferList,
    out_data_packet_description: *mut *mut AudioStreamPacketDescription,
    user_data: *mut c_void,
) -> OSStatus {
    unsafe {
        let context = &mut *(user_data as *mut AudioInputContext);
        if context.frames_available == 0 {
            *io_number_data_packets = 0;
            (*io_data).number_buffers = 1;
            (*io_data).buffers[0].data = ptr::null_mut();
            (*io_data).buffers[0].data_byte_size = 0;
            return AUDIO_CONVERTER_NOT_ENOUGH_DATA;
        }
        let requested = (*io_number_data_packets as usize).min(context.frames_available);
        *io_number_data_packets = requested as u32;
        (*io_data).number_buffers = 1;
        (*io_data).buffers[0].number_channels = context.channels as u32;
        (*io_data).buffers[0].data_byte_size = (requested * context.channels * 4) as u32;
        (*io_data).buffers[0].data = context.samples as *mut f32 as *mut c_void;
        if !out_data_packet_description.is_null() {
            *out_data_packet_description = ptr::null_mut();
        }
        AUDIO_CONVERTER_NO_ERROR
    }
}

fn adts_header(payload_length: usize, sample_rate: u32, channels: u16) -> Result<Vec<u8>, String> {
    let sample_rate_index = match sample_rate {
        96_000 => 0u8,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        7_350 => 12,
        other => return Err(format!("unsupported AAC sample rate {other}")),
    };
    let channel_configuration = match channels {
        1..=7 => channels as u8,
        8 => 7,
        other => return Err(format!("unsupported AAC channel count {other}")),
    };
    let frame_length = payload_length + 7;
    if frame_length > 0x1fff {
        return Err("AAC ADTS frame is too large".to_owned());
    }
    let profile = 1u8;
    let mut header = vec![0u8; 7];
    header[0] = 0xff;
    header[1] = 0xf1;
    header[2] = (profile << 6) | (sample_rate_index << 2) | ((channel_configuration >> 2) & 1);
    header[3] = ((channel_configuration & 3) << 6) | ((frame_length >> 11) as u8 & 3);
    header[4] = (frame_length >> 3) as u8;
    header[5] = ((frame_length as u8 & 7) << 5) | 0x1f;
    header[6] = 0xfc;
    Ok(header)
}

pub struct SrtPublisher {
    host: String,
    config: SrtConfig,
    selection: Arc<Mutex<Option<EgressSelection>>>,
    socket: Option<SRTSOCKET>,
    epoll: Option<c_int>,
    packet_size: usize,
    descriptor: Option<SrtDescriptor>,
    stats_started: Instant,
    cancel: Arc<AtomicBool>,
}

unsafe impl Send for SrtPublisher {}

impl SrtPublisher {
    pub fn new(
        host: String,
        config: SrtConfig,
        selection: Arc<Mutex<Option<EgressSelection>>>,
    ) -> Self {
        Self {
            host,
            config,
            selection,
            socket: None,
            epoll: None,
            packet_size: 1316,
            descriptor: None,
            stats_started: Instant::now(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    fn ensure_startup() -> Result<(), String> {
        static STARTUP: OnceLock<Result<(), String>> = OnceLock::new();
        STARTUP
            .get_or_init(|| {
                let status = unsafe { srt_startup() };
                if status == 0 {
                    Ok(())
                } else {
                    Err(srt_last_error("srt_startup"))
                }
            })
            .clone()
    }

    fn set_i32(socket: SRTSOCKET, option: c_int, value: i32) -> Result<(), String> {
        let status = unsafe {
            srt_setsockflag(
                socket,
                option,
                &value as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as c_int,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(srt_last_error("srt_setsockflag"))
        }
    }

    fn set_i64(socket: SRTSOCKET, option: c_int, value: i64) -> Result<(), String> {
        let status = unsafe {
            srt_setsockflag(
                socket,
                option,
                &value as *const i64 as *const c_void,
                std::mem::size_of::<i64>() as c_int,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(srt_last_error("srt_setsockflag"))
        }
    }

    fn set_bytes(socket: SRTSOCKET, option: c_int, value: &[u8]) -> Result<(), String> {
        let status = unsafe {
            srt_setsockflag(
                socket,
                option,
                value.as_ptr() as *const c_void,
                value.len() as c_int,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(srt_last_error("srt_setsockflag"))
        }
    }

    fn get_i64(socket: SRTSOCKET, option: c_int) -> Result<i64, String> {
        let mut value = 0i64;
        let mut length = std::mem::size_of::<i64>() as c_int;
        let status = unsafe {
            srt_getsockflag(
                socket,
                option,
                &mut value as *mut i64 as *mut c_void,
                &mut length,
            )
        };
        if status == 0 {
            Ok(value)
        } else {
            Err(srt_last_error("srt_getsockflag"))
        }
    }

    fn get_i32(socket: SRTSOCKET, option: c_int) -> Result<i32, String> {
        let mut value = 0i32;
        let mut length = std::mem::size_of::<i32>() as c_int;
        let status = unsafe {
            srt_getsockflag(
                socket,
                option,
                &mut value as *mut i32 as *mut c_void,
                &mut length,
            )
        };
        if status == 0 {
            Ok(value)
        } else {
            Err(srt_last_error("srt_getsockflag"))
        }
    }

    fn get_string(socket: SRTSOCKET, option: c_int) -> Result<String, String> {
        let mut buffer = [0u8; 64];
        let mut length = buffer.len() as c_int;
        let status = unsafe {
            srt_getsockflag(
                socket,
                option,
                buffer.as_mut_ptr() as *mut c_void,
                &mut length,
            )
        };
        if status == 0 {
            let length = length.clamp(0, buffer.len() as c_int) as usize;
            Ok(String::from_utf8_lossy(&buffer[..length])
                .trim_end_matches('\0')
                .to_owned())
        } else {
            Err(srt_last_error("srt_getsockflag"))
        }
    }

    fn log_effective_config(&self, socket: SRTSOCKET) {
        let input_bw = Self::get_i64(socket, SRT_OPT_INPUTBW);
        let max_bw = Self::get_i64(socket, SRT_OPT_MAXBW);
        let overhead = Self::get_i32(socket, SRT_OPT_OHEADBW);
        let effective_cap = match (&input_bw, &max_bw, &overhead) {
            (Ok(input), Ok(max), Ok(overhead)) => {
                let cap = if *max > 0 {
                    *max
                } else if *input > 0 {
                    input.saturating_mul(100 + i64::from(*overhead)) / 100
                } else {
                    0
                };
                format!("{cap}")
            }
            _ => "<unavailable>".to_owned(),
        };
        let trans_type = Self::get_i32(socket, SRT_OPT_TRANSTYPE);
        let congestion = Self::get_string(socket, SRT_OPT_CONGESTION);
        let fc = Self::get_i32(socket, SRT_OPT_FC);
        let rcvbuf = Self::get_i32(socket, SRT_OPT_RCVBUF);
        let sndbuf = Self::get_i32(socket, SRT_OPT_SNDBUF);
        let latency = Self::get_i32(socket, SRT_OPT_LATENCY);
        let peer_latency = Self::get_i32(socket, SRT_OPT_PEER_LATENCY);
        let payload_size = Self::get_i32(socket, SRT_OPT_PAYLOAD_SIZE);
        let sender = Self::get_i32(socket, SRT_OPT_SENDER);
        let sndsyn = Self::get_i32(socket, SRT_OPT_SNDSYN);
        let rcvsyn = Self::get_i32(socket, SRT_OPT_RCVSYN);
        let tlpktdrop = Self::get_i32(socket, SRT_OPT_TLPKTDROP);
        obs_log(format!(
            "SRT effective: SRTO_INPUTBW={} SRTO_MAXBW={} SRTO_OHEADBW={} computed_cap_bytes_per_sec={} configured_input_bw={} configured_max_bw={} configured_overhead={} SRTO_TRANSTYPE={} SRTO_CONGESTION={} SRTO_FC={} SRTO_RCVBUF={} SRTO_SNDBUF={} SRTO_LATENCY={} SRTO_PEERLATENCY={} SRTO_PAYLOADSIZE={} SRTO_SENDER={} SRTO_SNDSYN={} SRTO_RCVSYN={} SRTO_TLPKTDROP={}",
            format_result(input_bw),
            format_result(max_bw),
            format_result(overhead),
            effective_cap,
            self.config.input_bw_bytes_per_sec,
            self.config.max_bw_bytes_per_sec,
            self.config.overhead_bw_percent,
            format_result(trans_type),
            format_result(congestion),
            format_result(fc),
            format_result(rcvbuf),
            format_result(sndbuf),
            format_result(latency),
            format_result(peer_latency),
            format_result(payload_size),
            format_result(sender),
            format_result(sndsyn),
            format_result(rcvsyn),
            format_result(tlpktdrop),
        ));
    }

    fn log_stats_if_due(&mut self, socket: SRTSOCKET) {
        let elapsed = self.stats_started.elapsed();
        if elapsed < Duration::from_secs(5) {
            return;
        }
        self.stats_started = Instant::now();
        let mut stats: SrtTraceBStats = unsafe { std::mem::zeroed() };
        let status = unsafe { srt_bstats(socket, &mut stats, 1) };
        if status != 0 {
            obs_log(format!("SRT stats unavailable: {}", srt_last_error("srt_bstats")));
            return;
        }
        let mut buffer_blocks = 0usize;
        let mut buffer_bytes = 0usize;
        let buffer_status =
            unsafe { srt_getsndbuffer(socket, &mut buffer_blocks, &mut buffer_bytes) };
        let (buffer_blocks, buffer_bytes, buffer_ms) = if buffer_status >= 0 {
            (buffer_blocks as i64, buffer_bytes as i64, buffer_status as i64)
        } else {
            (-1, -1, -1)
        };
        obs_log(format!(
            "SRT stats: window_s={:.1} Mbps={:.2} sent_bytes={} sent_pkts={} sent_unique_pkts={} snd_drop_pkts={} snd_drop_total={} snd_loss_pkts={} retrans_pkts={} sndbuf_pkts={} sndbuf_bytes={} sndbuf_ms={} max_bw_mbps={:.2} send_period_us={:.1} flow_win={} cong_win={} flight={} rtt_ms={:.2} est_bw_mbps={:.2} avail_snd_buf={} pkt_snd_buf={} byte_snd_buf={} ms_snd_buf={}",
            elapsed.as_secs_f64(),
            stats.mbps_send_rate,
            stats.byte_sent,
            stats.pkt_sent,
            stats.pkt_sent_unique,
            stats.pkt_snd_drop,
            stats.pkt_snd_drop_total,
            stats.pkt_snd_loss,
            stats.pkt_retrans,
            buffer_blocks,
            buffer_bytes,
            buffer_ms,
            stats.mbps_max_bw,
            stats.us_pkt_snd_period,
            stats.pkt_flow_window,
            stats.pkt_congestion_window,
            stats.pkt_flight_size,
            stats.ms_rtt,
            stats.mbps_bandwidth,
            stats.byte_avail_snd_buf,
            stats.pkt_snd_buf,
            stats.byte_snd_buf,
            stats.ms_snd_buf,
        ));
    }

    fn configure_socket(&self, socket: SRTSOCKET, descriptor: &SrtDescriptor) -> Result<(), String> {
        Self::set_i32(socket, SRT_OPT_TRANSTYPE, SRT_TRANSTYPE_LIVE)?;
        Self::set_i32(socket, SRT_OPT_LATENCY, descriptor.latency_ms as i32)?;
        Self::set_i32(socket, SRT_OPT_PEER_LATENCY, descriptor.latency_ms as i32)?;
        Self::set_i32(socket, SRT_OPT_PAYLOAD_SIZE, descriptor.packet_size as i32)?;
        Self::set_i32(socket, SRT_OPT_CONNECT_TIMEOUT, self.config.timeout_ms as i32)?;
        Self::set_bytes(socket, SRT_OPT_STREAM_ID, descriptor.streamid.as_bytes())?;
        if !descriptor.passphrase.is_empty() {
            Self::set_bytes(socket, SRT_OPT_PASSPHRASE, descriptor.passphrase.as_bytes())?;
            Self::set_i32(socket, SRT_OPT_PBKEYLEN, descriptor.pbkeylen as i32)?;
        }
        Self::set_i64(
            socket,
            SRT_OPT_INPUTBW,
            self.config.input_bw_bytes_per_sec.min(i64::MAX as u64) as i64,
        )?;
        Self::set_i64(
            socket,
            SRT_OPT_MAXBW,
            self.config.max_bw_bytes_per_sec.min(i64::MAX as u64) as i64,
        )?;
        Self::set_i32(socket, SRT_OPT_OHEADBW, i32::from(self.config.overhead_bw_percent))?;
        Self::set_i32(socket, SRT_OPT_TLPKTDROP, i32::from(self.config.tlpktdrop))?;
        Self::set_i32(socket, SRT_OPT_SENDER, 1)?;
        Self::set_i32(socket, SRT_OPT_SNDSYN, 0)?;
        Self::set_i32(socket, SRT_OPT_RCVSYN, 0)?;
        Ok(())
    }

    fn create_epoll(socket: SRTSOCKET) -> Result<c_int, String> {
        let epoll = unsafe { srt_epoll_create() };
        if epoll < 0 {
            return Err(srt_last_error("srt_epoll_create"));
        }
        let status = unsafe { srt_epoll_add_usock(epoll, socket, &SRT_EPOLL_WRITE_EVENTS) };
        if status < 0 {
            let message = srt_last_error("srt_epoll_add_usock");
            unsafe { srt_epoll_release(epoll) };
            return Err(message);
        }
        Ok(epoll)
    }

    fn wait_writable(epoll: c_int, deadline: Instant, cancel: &AtomicBool) -> Result<(), String> {
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("SRT socket wait cancelled".to_owned());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("timed out waiting for SRT socket writability".to_owned());
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(SRT_EPOLL_WAIT_SLICE_MS));
            let timeout_ms = i64::try_from(slice.as_millis()).unwrap_or(i64::MAX).max(1);
            let mut ready = 0;
            let mut error = 0;
            let mut ready_len = 1;
            let mut error_len = 1;
            let status = unsafe {
                srt_epoll_wait(
                    epoll,
                    &mut error,
                    &mut error_len,
                    &mut ready,
                    &mut ready_len,
                    timeout_ms,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status < 0 {
                let code = unsafe { srt_getlasterror(ptr::null_mut()) };
                if code == SRT_ETIMEOUT {
                    continue;
                }
                return Err(srt_last_error("srt_epoll_wait"));
            }
            if error_len > 0 {
                return Err("SRT socket error while waiting for writability".to_owned());
            }
            if status > 0 && ready_len > 0 {
                return Ok(());
            }
        }
    }

    fn resolve_address(&self, port: u16, local: IpAddr) -> Result<SocketAddr, String> {
        resolve_target_address(&self.host, port, local)
            .map_err(|error| format!("failed to resolve SRT host {}: {error}", self.host))
    }

    fn bind_local(socket: SRTSOCKET, local: IpAddr) -> Result<(), String> {
        let status = match local {
            IpAddr::V4(ip) => {
                let sockaddr = SockaddrIn {
                    sin_len: 16,
                    sin_family: 2,
                    sin_port: 0u16.to_be_bytes(),
                    sin_addr: ip.octets(),
                    sin_zero: [0; 8],
                };
                unsafe {
                    srt_bind(
                        socket,
                        &sockaddr as *const SockaddrIn as *const c_void,
                        std::mem::size_of::<SockaddrIn>() as c_int,
                    )
                }
            }
            IpAddr::V6(ip) => {
                let sockaddr = SockaddrIn6 {
                    sin6_len: 28,
                    sin6_family: 30,
                    sin6_port: 0u16.to_be_bytes(),
                    sin6_flowinfo: 0,
                    sin6_addr: ip.octets(),
                    sin6_scope_id: 0,
                };
                unsafe {
                    srt_bind(
                        socket,
                        &sockaddr as *const SockaddrIn6 as *const c_void,
                        std::mem::size_of::<SockaddrIn6>() as c_int,
                    )
                }
            }
        };
        if status == 0 {
            Ok(())
        } else {
            Err(srt_last_error("srt_bind"))
        }
    }
}

impl Publisher for SrtPublisher {
    fn connect(&mut self, descriptor: &SrtDescriptor) -> Result<(), String> {
        self.close();
        Self::ensure_startup()?;
        let packet_size = usize::try_from(descriptor.packet_size)
            .ok()
            .filter(|size| *size > 0)
            .ok_or_else(|| "SRT packet_size must be nonzero".to_owned())?;
        let socket = unsafe { srt_create_socket() };
        if socket == -1 {
            return Err(srt_last_error("srt_create_socket"));
        }
        self.socket = Some(socket);
        if let Err(message) = self.configure_socket(socket, descriptor) {
            self.close();
            return Err(message);
        }
        let selection = match self.selection.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => None,
        };
        let Some(selection) = selection else {
            self.close();
            return Err("egress interface selection is unavailable".to_owned());
        };
        if let Err(message) = Self::bind_local(socket, selection.address) {
            self.close();
            return Err(message);
        }
        let address = match self.resolve_address(descriptor.port, selection.address) {
            Ok(address) => address,
            Err(message) => {
                self.close();
                return Err(message);
            }
        };
        let connect_epoll = match Self::create_epoll(socket) {
            Ok(epoll) => epoll,
            Err(message) => {
                self.close();
                return Err(message);
            }
        };
        let status = match address.ip() {
            IpAddr::V4(ip) => {
                let sockaddr = SockaddrIn {
                    sin_len: 16,
                    sin_family: 2,
                    sin_port: descriptor.port.to_be_bytes(),
                    sin_addr: ip.octets(),
                    sin_zero: [0; 8],
                };
                unsafe {
                    srt_connect(
                        socket,
                        &sockaddr as *const SockaddrIn as *const c_void,
                        std::mem::size_of::<SockaddrIn>() as c_int,
                    )
                }
            }
            IpAddr::V6(ip) => {
                let sockaddr = SockaddrIn6 {
                    sin6_len: 28,
                    sin6_family: 30,
                    sin6_port: descriptor.port.to_be_bytes(),
                    sin6_flowinfo: 0,
                    sin6_addr: ip.octets(),
                    sin6_scope_id: 0,
                };
                unsafe {
                    srt_connect(
                        socket,
                        &sockaddr as *const SockaddrIn6 as *const c_void,
                        std::mem::size_of::<SockaddrIn6>() as c_int,
                    )
                }
            }
        };
        if status == -1 {
            let message = srt_last_error("srt_connect");
            unsafe { srt_epoll_release(connect_epoll) };
            self.close();
            return Err(message);
        }
        let connect_deadline = Instant::now() + Duration::from_millis(self.config.timeout_ms);
        let wait_result = Self::wait_writable(connect_epoll, connect_deadline, &self.cancel);
        unsafe { srt_epoll_release(connect_epoll) };
        if let Err(message) = wait_result {
            self.close();
            return Err(message);
        }
        match Self::create_epoll(socket) {
            Ok(epoll) => self.epoll = Some(epoll),
            Err(message) => {
                self.close();
                return Err(message);
            }
        }
        self.packet_size = packet_size;
        self.descriptor = Some(descriptor.clone());
        self.stats_started = Instant::now();
        self.log_effective_config(socket);
        Ok(())
    }

    fn set_cancel_token(&mut self, cancel: Arc<AtomicBool>) {
        self.cancel = cancel;
    }

    fn send(&mut self, message: &[u8]) -> Result<(), String> {
        let socket = self.socket.ok_or_else(|| "SRT socket is not connected".to_owned())?;
        let epoll = self.epoll.ok_or_else(|| "SRT socket is not connected".to_owned())?;
        if message.is_empty() {
            return Ok(());
        }
        let chunk_size = if self.packet_size >= SRT_TS_PACKET_SIZE {
            (self.packet_size / SRT_TS_PACKET_SIZE) * SRT_TS_PACKET_SIZE
        } else {
            self.packet_size
        };
        if chunk_size == 0 {
            return Err("SRT packet size cannot carry data".to_owned());
        }
        self.log_stats_if_due(socket);
        for chunk in message.chunks(chunk_size) {
            let deadline = Instant::now() + Duration::from_millis(self.config.timeout_ms);
            loop {
                if self.cancel.load(Ordering::Acquire) {
                    return Err("SRT send cancelled".to_owned());
                }
                Self::wait_writable(epoll, deadline, &self.cancel)?;
                let sent = unsafe {
                    srt_sendmsg(
                        socket,
                        chunk.as_ptr() as *const c_char,
                        chunk.len() as c_int,
                        -1,
                        1,
                    )
                };
                if sent == chunk.len() as c_int {
                    break;
                }
                let code = unsafe { srt_getlasterror(ptr::null_mut()) };
                if code == SRT_EASYNCSND {
                    if Instant::now() >= deadline {
                        return Err("timed out sending SRT message".to_owned());
                    }
                    continue;
                }
                return Err(srt_last_error("srt_sendmsg"));
            }
        }
        Ok(())
    }

    fn close(&mut self) {
        if let Some(epoll) = self.epoll.take() {
            unsafe { srt_epoll_release(epoll) };
        }
        if let Some(socket) = self.socket.take() {
            unsafe { srt_close(socket) };
        }
        self.descriptor = None;
    }
}

impl Drop for SrtPublisher {
    fn drop(&mut self) {
        self.close();
    }
}

fn format_result<T: std::fmt::Display>(result: Result<T, String>) -> String {
    match result {
        Ok(value) => value.to_string(),
        Err(error) => format!("<error: {error}>"),
    }
}

fn srt_last_error(context: &str) -> String {
    let pointer = unsafe { srt_getlasterror_str() };
    let detail = if pointer.is_null() {
        "unknown error".to_owned()
    } else {
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned()
    };
    format!("{context}: {detail}")
}

pub struct ApplePlatform;

impl RuntimePlatform for ApplePlatform {
    type Video = VtVideoEncoder;
    type Audio = AudioToolboxEncoder;
    type Publisher = SrtPublisher;
    type Credentials = ProbeCredentialProvider<SystemEgressSource, MtlsTransport>;

    fn create_pipeline(
        config: StreamerConfig,
        session_id: u64,
    ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
    {
        let credentials = create_system_provider(&config)?;
        let selection = credentials.selection_handle();
        let video_encoder = VtVideoEncoder::new(&config.video)?;
        let audio_encoder = AudioToolboxEncoder::new(&config.audio)?;
        let publisher = SrtPublisher::new(
            config.server.host.clone(),
            config.srt.clone(),
            selection,
        );
        RuntimePipeline::new(
            config,
            session_id,
            video_encoder,
            audio_encoder,
            publisher,
            credentials,
        )
        .map_err(|error| error.to_string())
    }
}
