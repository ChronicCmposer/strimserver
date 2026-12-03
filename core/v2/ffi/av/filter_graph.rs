//! Safe filter-graph wrapper (`FilterGraph`, CONTRACT §2).
//!
//! Builds a single-input/single-output `buffer`/`buffersink` graph around a
//! validated chain from `media::filter`, links it, and configures it.  The
//! `AVFilterGraph`/`AVFilterContext` layout stays opaque; device binding and
//! `AVFilterInOut` traversal go through `av_shim.c`.

use core::ptr::NonNull;
use std::ffi::CString;

use crate::media::av::{AvError, Frame};

use super::{
    av_buffersink_get_frame, av_buffersink_get_time_base, av_buffersrc_add_frame_flags,
    avfilter_get_by_name, avfilter_graph_alloc, avfilter_graph_config,
    avfilter_graph_create_filter, avfilter_graph_free, avfilter_graph_parse_ptr, avfilter_inout_free,
    avfilter_link, strim_buffersink_get_h, strim_buffersink_get_w,
    strim_buffersrc_create_with_params, strim_buffersrc_set_hw_frames,
    strim_filtergraph_set_filter_hw_device, strim_filterinout_filter,
    strim_filterinout_next, strim_filterinout_pad_idx, AVFilterContext, AVFilterGraph,
    AVFilterInOut, AVERROR_EAGAIN, AVERROR_EOF, AVERROR_EINVAL, AVERROR_ENOMEM,
    AV_BUFFERSRC_FLAG_KEEP_REF, AVRational,
};

use super::hw::{HwDevice, HwFramesContext};

/// Parameters for a hardware `buffer` source.  They are applied before
/// `avfilter_init_dict` so libav never sees a HW pix_fmt with a NULL frames
/// context (D73).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoSourceParams {
    pub width: i32,
    pub height: i32,
    pub format: i32,
    pub time_base: AVRational,
    /// `AVCOL_SPC_*` advertised by the source (D113).
    pub color_space: i32,
    /// `AVCOL_RANGE_*` advertised by the source (D113).
    pub color_range: i32,
}

/// A configured filter graph with one source and one sink pad.
pub struct FilterGraph {
    graph: NonNull<AVFilterGraph>,
    source: NonNull<AVFilterContext>,
    sink: NonNull<AVFilterContext>,
    configured: bool,
}

impl FilterGraph {
    /// Build a video graph: a `buffer` source, the `chain`, and a `buffersink`.
    pub fn video(chain: &str, source_args: &str) -> Result<Self, AvError> {
        Self::build("buffer", "buffersink", chain, source_args, None, None, None)
    }

    /// Build a video graph and bind a hardware device before configuration.
    pub fn video_with_hw(
        chain: &str,
        source_args: &str,
        hw: &HwDevice,
    ) -> Result<Self, AvError> {
        Self::build("buffer", "buffersink", chain, source_args, Some(hw), None, None)
    }

    /// Build a GPU video graph whose `buffer` source describes hardware frames.
    ///
    /// A HW pix_fmt without a buffer-source `hw_frames_ctx` is rejected by
    /// libav's `buffersrc` init (D73).
    pub fn video_with_hw_frames(
        chain: &str,
        source_args: &str,
        params: VideoSourceParams,
        hw: &HwDevice,
        frames: &HwFramesContext,
    ) -> Result<Self, AvError> {
        Self::build(
            "buffer",
            "buffersink",
            chain,
            source_args,
            Some(hw),
            Some(frames),
            Some(params),
        )
    }

    /// Build a video graph with explicit buffer-source parameters and no
    /// hardware frames context.
    ///
    /// This is the software analogue of [`FilterGraph::video_with_hw_frames`]:
    /// it exercises the same `AVBufferSrcParameters` path that carries the
    /// decoded color space/range to the hardware source (D113).
    #[doc(hidden)]
    pub fn video_with_params(chain: &str, params: VideoSourceParams) -> Result<Self, AvError> {
        Self::build(
            "buffer",
            "buffersink",
            chain,
            "",
            None,
            None,
            Some(params),
        )
    }

    /// Build an audio graph: an `abuffer` source, the `chain`, and an `abuffersink`.
    pub fn audio(chain: &str, source_args: &str) -> Result<Self, AvError> {
        Self::build("abuffer", "abuffersink", chain, source_args, None, None, None)
    }

    fn build(
        source_name: &str,
        sink_name: &str,
        chain: &str,
        source_args: &str,
        hw: Option<&HwDevice>,
        frames: Option<&HwFramesContext>,
        source_params: Option<VideoSourceParams>,
    ) -> Result<Self, AvError> {
        if chain.trim().is_empty() {
            return Err(AvError::new(AVERROR_EINVAL, "filter chain"));
        }

        // SAFETY: returns an owned graph or NULL.
        let graph = unsafe { avfilter_graph_alloc() };
        let graph = NonNull::new(graph)
            .ok_or(AvError::new(AVERROR_ENOMEM, "avfilter_graph_alloc"))?;

        let source = match source_params {
            Some(params) => {
                let name = CString::new("in").expect("static filter name");
                let mut context: *mut AVFilterContext = core::ptr::null_mut();
                // SAFETY: graph is live; the name outlives the call; the
                // frames reference (if any) is live; `context` is writable.
                let rc = unsafe {
                    strim_buffersrc_create_with_params(
                        graph.as_ptr(),
                        name.as_ptr(),
                        params.format,
                        params.time_base,
                        params.width,
                        params.height,
                        params.color_space,
                        params.color_range,
                        frames.map_or(core::ptr::null_mut(), |frames| frames.as_ptr()),
                        &mut context,
                    )
                };
                if rc < 0 {
                    free_graph(graph);
                    return Err(AvError::new(rc, "strim_buffersrc_create_with_params"));
                }
                match NonNull::new(context) {
                    Some(context) => context,
                    None => {
                        free_graph(graph);
                        return Err(AvError::new(AVERROR_ENOMEM, "buffersrc create"));
                    }
                }
            }
            None => match create_filter(graph, source_name, "in", source_args) {
                Ok(source) => source,
                Err(error) => {
                    free_graph(graph);
                    return Err(error);
                }
            },
        };
        let sink = match create_filter(graph, sink_name, "out", "") {
            Ok(sink) => sink,
            Err(error) => {
                free_graph(graph);
                return Err(error);
            }
        };

        if source_params.is_none() {
            if let Some(frames) = frames {
                // SAFETY: source and frames are live; the shim adds its own
                // reference to the frames context.
                let rc =
                    unsafe { strim_buffersrc_set_hw_frames(source.as_ptr(), frames.as_ptr()) };
                if rc < 0 {
                    free_graph(graph);
                    return Err(AvError::new(rc, "strim_buffersrc_set_hw_frames"));
                }
            }
        }

        let description = format!("[in]{chain}[out]");
        let description = CString::new(description)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "avfilter_graph_parse_ptr"))?;
        let mut inputs: *mut AVFilterInOut = core::ptr::null_mut();
        let mut outputs: *mut AVFilterInOut = core::ptr::null_mut();

        // SAFETY: graph/source/sink are live; the parse outputs are owned by
        // us and freed below.
        let rc = unsafe {
            avfilter_graph_parse_ptr(
                graph.as_ptr(),
                description.as_ptr(),
                &mut inputs,
                &mut outputs,
                core::ptr::null_mut(),
            )
        };
        if rc < 0 {
            free_inout(&mut inputs);
            free_inout(&mut outputs);
            let mut graph_ptr = graph.as_ptr();
            // SAFETY: graph owns the filters created above.
            unsafe { avfilter_graph_free(&mut graph_ptr) };
            return Err(AvError::new(rc, "avfilter_graph_parse_ptr"));
        }

        // The device must be bound *after* parse: the shim walks the filters
        // that already exist, and `scale_cuda`/`hwupload_cuda` only appear once
        // `avfilter_graph_parse_ptr` has created the chain.  Binding before
        // parse would leave those filters without an `hw_device_ctx`.
        if let Some(hw) = hw {
            // SAFETY: graph is live and the shim adds its own device reference.
            let rc =
                unsafe { strim_filtergraph_set_filter_hw_device(graph.as_ptr(), hw.as_ptr()) };
            if rc < 0 {
                free_inout(&mut inputs);
                free_inout(&mut outputs);
                // SAFETY: the graph owns every filter created above.
                let mut graph_ptr = graph.as_ptr();
                unsafe { avfilter_graph_free(&mut graph_ptr) };
                return Err(AvError::new(rc, "strim_filtergraph_set_filter_hw_device"));
            }
        }

        let link_result = link_single(inputs, outputs, source, sink);
        free_inout(&mut inputs);
        free_inout(&mut outputs);
        if let Err(error) = link_result {
            let mut graph_ptr = graph.as_ptr();
            // SAFETY: graph owns the filters created above.
            unsafe { avfilter_graph_free(&mut graph_ptr) };
            return Err(error);
        }

        // SAFETY: all pads are linked; configure the live graph.
        let rc = unsafe { avfilter_graph_config(graph.as_ptr(), core::ptr::null_mut()) };
        if rc < 0 {
            let mut graph_ptr = graph.as_ptr();
            // SAFETY: graph owns all filters.
            unsafe { avfilter_graph_free(&mut graph_ptr) };
            return Err(AvError::new(rc, "avfilter_graph_config"));
        }

        Ok(Self {
            graph,
            source,
            sink,
            configured: true,
        })
    }

    /// Push one frame into the source pad.  `KEEP_REF` leaves ownership with
    /// the caller, so the frame can still be used after the call.
    pub fn push_frame(&mut self, frame: &mut Frame) -> Result<(), AvError> {
        // SAFETY: source is live and frame is a live borrowed AVFrame.
        let rc = unsafe {
            av_buffersrc_add_frame_flags(
                self.source.as_ptr(),
                frame.as_mut_ptr(),
                AV_BUFFERSRC_FLAG_KEEP_REF,
            )
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_buffersrc_add_frame_flags"));
        }
        Ok(())
    }

    /// Pull one filtered frame, or `None` on `EAGAIN`/`EOF`.
    pub fn pull_frame(&mut self) -> Result<Option<Frame>, AvError> {
        let mut frame = Frame::new()?;
        // SAFETY: sink is live and frame owns a live AVFrame.
        let rc = unsafe { av_buffersink_get_frame(self.sink.as_ptr(), frame.as_mut_ptr()) };
        if rc == 0 {
            return Ok(Some(frame));
        }
        if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
            return Ok(None);
        }
        Err(AvError::new(rc, "av_buffersink_get_frame"))
    }

    /// Send end-of-stream into the graph.
    pub fn finish(&mut self) -> Result<(), AvError> {
        // SAFETY: source is live; a NULL frame with no KEEP_REF flag signals
        // EOF to the graph.
        let rc = unsafe {
            av_buffersrc_add_frame_flags(self.source.as_ptr(), core::ptr::null_mut(), 0)
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_buffersrc_add_frame_flags"));
        }
        Ok(())
    }

    /// Sink time base after configuration.
    pub fn sink_time_base(&self) -> AVRational {
        // SAFETY: sink is live and configured.
        unsafe { av_buffersink_get_time_base(self.sink.as_ptr()) }
    }

    /// Negotiated output width after configuration.
    pub fn sink_width(&self) -> i32 {
        // SAFETY: sink is live and configured.
        unsafe { strim_buffersink_get_w(self.sink.as_ptr()) }
    }

    /// Negotiated output height after configuration.
    pub fn sink_height(&self) -> i32 {
        // SAFETY: sink is live and configured.
        unsafe { strim_buffersink_get_h(self.sink.as_ptr()) }
    }

    /// Whether `avfilter_graph_config` succeeded for this graph.
    pub fn is_configured(&self) -> bool {
        self.configured
    }
}

impl Drop for FilterGraph {
    fn drop(&mut self) {
        let mut graph = self.graph.as_ptr();
        // SAFETY: we own the graph and every filter in it exactly once.
        unsafe { avfilter_graph_free(&mut graph) };
        self.configured = false;
    }
}

// SAFETY: the graph is uniquely owned and may move between threads.
unsafe impl Send for FilterGraph {}

fn create_filter(
    graph: NonNull<AVFilterGraph>,
    filter_name: &str,
    instance_name: &str,
    args: &str,
) -> Result<NonNull<AVFilterContext>, AvError> {
    let filter_name = CString::new(filter_name)
        .map_err(|_| AvError::new(AVERROR_EINVAL, "avfilter_get_by_name"))?;
    let instance_name = CString::new(instance_name)
        .map_err(|_| AvError::new(AVERROR_EINVAL, "avfilter_graph_create_filter"))?;
    let args = CString::new(args)
        .map_err(|_| AvError::new(AVERROR_EINVAL, "avfilter_graph_create_filter"))?;

    // SAFETY: filter name is a live string; the descriptor is borrowed.
    let filter = unsafe { avfilter_get_by_name(filter_name.as_ptr()) };
    if filter.is_null() {
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_get_by_name"));
    }

    let mut context: *mut AVFilterContext = core::ptr::null_mut();
    // SAFETY: all strings outlive the call; graph is live and takes ownership
    // of the created filter.
    let rc = unsafe {
        avfilter_graph_create_filter(
            &mut context,
            filter,
            instance_name.as_ptr(),
            args.as_ptr(),
            core::ptr::null_mut(),
            graph.as_ptr(),
        )
    };
    if rc < 0 {
        return Err(AvError::new(rc, "avfilter_graph_create_filter"));
    }
    NonNull::new(context).ok_or(AvError::new(AVERROR_ENOMEM, "avfilter_graph_create_filter"))
}

fn link_single(
    inputs: *mut AVFilterInOut,
    outputs: *mut AVFilterInOut,
    source: NonNull<AVFilterContext>,
    sink: NonNull<AVFilterContext>,
) -> Result<(), AvError> {
    if inputs.is_null() || outputs.is_null() {
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_graph_parse_ptr"));
    }
    // SAFETY: both lists are non-null parse outputs owned by the caller.
    let input_filter = unsafe { strim_filterinout_filter(inputs) };
    let input_pad = unsafe { strim_filterinout_pad_idx(inputs) };
    let output_filter = unsafe { strim_filterinout_filter(outputs) };
    let output_pad = unsafe { strim_filterinout_pad_idx(outputs) };
    if input_filter.is_null() || output_filter.is_null() || input_pad < 0 || output_pad < 0 {
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_graph_parse_ptr"));
    }
    if unsafe { !strim_filterinout_next(inputs).is_null() || !strim_filterinout_next(outputs).is_null() } {
        // This wrapper only supports a single-input/single-output chain.
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_graph_parse_ptr"));
    }

    // SAFETY: link source output 0 -> chain input, then chain output -> sink.
    let rc = unsafe {
        avfilter_link(
            source.as_ptr(),
            0,
            input_filter,
            input_pad as u32,
        )
    };
    if rc < 0 {
        return Err(AvError::new(rc, "avfilter_link"));
    }
    // SAFETY: as above.
    let rc = unsafe {
        avfilter_link(
            output_filter,
            output_pad as u32,
            sink.as_ptr(),
            0,
        )
    };
    if rc < 0 {
        return Err(AvError::new(rc, "avfilter_link"));
    }
    Ok(())
}

fn free_inout(list: &mut *mut AVFilterInOut) {
    if list.is_null() {
        return;
    }
    // SAFETY: the list is owned by us and not used afterwards.
    unsafe { avfilter_inout_free(list) };
}

fn free_graph(graph: NonNull<AVFilterGraph>) {
    let mut graph_ptr = graph.as_ptr();
    // SAFETY: the graph owns every filter created on it; it is not used after.
    unsafe { avfilter_graph_free(&mut graph_ptr) };
}

#[cfg(test)]
mod hw_frames_contract_tests {
    use super::*;
    use crate::ffi::av::{
        av_buffer_unref, av_hwdevice_ctx_alloc, av_hwframe_ctx_alloc,
        strim_hwframes_ctx_set_params, AV_HWDEVICE_TYPE_CUDA, AV_PIX_FMT_CUDA,
        AV_PIX_FMT_P010LE,
    };

    /// D73: a HW pixel format without a buffer-source frames context is rejected
    /// by libav, and supplying one through the production shim lets the graph
    /// configure.  This uses an allocated (not CUDA-initialised) frames context
    /// so it runs without a GPU; `buffersrc` only needs a non-NULL context with
    /// valid format/sw_format/dimensions at config time.
    #[test]
    fn hw_buffer_source_requires_and_accepts_a_frames_context() {
        // SAFETY: allocates an uninitialised device/frames context; all three
        // handles are owned here and released below.
        unsafe {
            let mut device = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_CUDA);
            assert!(!device.is_null(), "av_hwdevice_ctx_alloc(CUDA)");
            let frames_raw = av_hwframe_ctx_alloc(device);
            assert!(!frames_raw.is_null(), "av_hwframe_ctx_alloc");
            assert_eq!(
                strim_hwframes_ctx_set_params(
                    frames_raw,
                    AV_PIX_FMT_CUDA,
                    AV_PIX_FMT_P010LE,
                    16,
                    16,
                ),
                0
            );
            let frames = HwFramesContext::from_owned(
                NonNull::new(frames_raw).expect("frames ref"),
            );

            let source_args = "video_size=16x16:pix_fmt=117:time_base=1/25";
            let params = VideoSourceParams {
                width: 16,
                height: 16,
                format: AV_PIX_FMT_CUDA,
                time_base: AVRational { num: 1, den: 25 },
                color_space: crate::ffi::av::AVCOL_SPC_UNSPECIFIED,
                color_range: crate::ffi::av::AVCOL_RANGE_UNSPECIFIED,
            };
            let without = FilterGraph::build(
                "buffer",
                "buffersink",
                "null",
                source_args,
                None,
                None,
                None,
            );
            assert!(
                without.is_err(),
                "a HW buffer source with NULL hw_frames_ctx must fail"
            );

            let graph = FilterGraph::build(
                "buffer",
                "buffersink",
                "null",
                source_args,
                None,
                Some(&frames),
                Some(params),
            )
            .expect("a HW buffer source with a frames context must configure");
            assert!(graph.is_configured());
            drop(graph);
            drop(frames);

            av_buffer_unref(&mut device);
            assert!(device.is_null());
        }
    }
}

#[cfg(test)]
mod aac_audio_chain_tests {
    use super::*;
    use crate::ffi::av::{
        av_channel_layout_default, av_frame_get_buffer, AV_CH_LAYOUT_STEREO, AV_SAMPLE_FMT_S16,
    };
    use crate::media::av::Encoder;
    use crate::media::filter::audio_filter_chain;

    /// D83: `abuffer -> aresample -> asetnsamples -> abuffersink` must hand
    /// libfdk_aac fixed 1024-sample frames even when the source frame sizes
    /// vary.  `p=1` pads the final frame, so every emitted frame is 1024.
    #[test]
    fn production_audio_chain_reframes_variable_input_for_libfdk_aac() {
        const ABUFFER_ARGS: &str =
            "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo";

        let mut graph = FilterGraph::audio(audio_filter_chain(), ABUFFER_ARGS)
            .expect("the production audio chain (with asetnsamples) must configure");

        // Deliberately not multiples of 1024 and not equal to each other, so a
        // chain that forwards the source frame sizes fails the encoder below.
        let mut pts = 0_i64;
        for nb_samples in [600_i32, 800, 200] {
            let mut frame = audio_frame(nb_samples, pts);
            pts += i64::from(nb_samples);
            graph.push_frame(&mut frame).expect("abuffer accepts the frame");
        }
        graph.finish().expect("EOS is accepted");

        let mut filtered = Vec::new();
        while let Some(frame) = graph.pull_frame().expect("abuffersink pull") {
            filtered.push(frame);
            assert!(filtered.len() <= 16, "asetnsamples must not emit unboundedly");
        }
        assert!(
            filtered.len() >= 2,
            "1600 input samples must produce at least two 1024-sample frames, got {}",
            filtered.len()
        );
        for frame in &filtered {
            assert_eq!(
                frame.nb_samples(),
                1024,
                "asetnsamples=n=1024:p=1 must make every output frame 1024 samples"
            );
        }

        let mut encoder = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
        encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, AV_CH_LAYOUT_STEREO)
            .expect("libfdk_aac audio format");
        encoder.open().expect("libfdk_aac opens");
        let mut encoded = 0;
        for frame in &filtered {
            encoder
                .send_frame(Some(frame))
                .expect("libfdk_aac must accept every non-last 1024-sample frame");
            // Drain the encoder between sends so its one-frame output queue
            // cannot make the next send return EAGAIN.
            while encoder.receive_packet().expect("receive packet").is_some() {
                encoded += 1;
            }
        }
        encoder.send_frame(None).expect("flush libfdk_aac");
        while encoder.receive_packet().expect("receive packet").is_some() {
            encoded += 1;
        }
        assert!(encoded > 0, "libfdk_aac must emit at least one packet");
    }

    fn audio_frame(nb_samples: i32, pts: i64) -> Frame {
        let mut frame = Frame::new().expect("audio frame alloc");
        // SAFETY: `frame` owns a live AVFrame.  Filling the public PCM fields
        // and asking libav to allocate the sample buffer is the normal source
        // setup; the `ch_layout` is initialised before the allocation.
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = AV_SAMPLE_FMT_S16;
            (*raw).sample_rate = 48_000;
            (*raw).nb_samples = nb_samples;
            (*raw).pts = pts;
            av_channel_layout_default(&mut (*raw).ch_layout, 2);
            assert_eq!(
                av_frame_get_buffer(raw, 0),
                0,
                "av_frame_get_buffer must allocate the audio frame"
            );
        }
        frame
    }
}
