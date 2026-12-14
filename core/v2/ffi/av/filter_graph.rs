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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoSourceParams {
    pub width: i32,
    pub height: i32,
    pub format: i32,
    pub time_base: AVRational,
    pub color_space: i32,
    pub color_range: i32,
}

pub struct FilterGraph {
    graph: NonNull<AVFilterGraph>,
    source: NonNull<AVFilterContext>,
    sink: NonNull<AVFilterContext>,
    configured: bool,
    #[cfg(feature = "software")]
    next_push_error: Option<AvError>,
    #[cfg(feature = "software")]
    next_pull_error: Option<AvError>,
}

impl FilterGraph {
    pub fn video(chain: &str, source_args: &str) -> Result<Self, AvError> {
        Self::build("buffer", "buffersink", chain, source_args, None, None, None)
    }

    pub fn video_with_hw(
        chain: &str,
        source_args: &str,
        hw: &HwDevice,
    ) -> Result<Self, AvError> {
        Self::build("buffer", "buffersink", chain, source_args, Some(hw), None, None)
    }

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

        let graph = unsafe { avfilter_graph_alloc() };
        let graph = NonNull::new(graph)
            .ok_or(AvError::new(AVERROR_ENOMEM, "avfilter_graph_alloc"))?;

        let source = match source_params {
            Some(params) => {
                let name = CString::new("in").expect("static filter name");
                let mut context: *mut AVFilterContext = core::ptr::null_mut();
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
            unsafe { avfilter_graph_free(&mut graph_ptr) };
            return Err(AvError::new(rc, "avfilter_graph_parse_ptr"));
        }

        if let Some(hw) = hw {
            let rc =
                unsafe { strim_filtergraph_set_filter_hw_device(graph.as_ptr(), hw.as_ptr()) };
            if rc < 0 {
                free_inout(&mut inputs);
                free_inout(&mut outputs);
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
            unsafe { avfilter_graph_free(&mut graph_ptr) };
            return Err(error);
        }

        let rc = unsafe { avfilter_graph_config(graph.as_ptr(), core::ptr::null_mut()) };
        if rc < 0 {
            let mut graph_ptr = graph.as_ptr();
            unsafe { avfilter_graph_free(&mut graph_ptr) };
            return Err(AvError::new(rc, "avfilter_graph_config"));
        }

        Ok(Self {
            graph,
            source,
            sink,
            configured: true,
            #[cfg(feature = "software")]
            next_push_error: None,
            #[cfg(feature = "software")]
            next_pull_error: None,
        })
    }

    pub fn push_frame(&mut self, frame: &mut Frame) -> Result<(), AvError> {
        #[cfg(feature = "software")]
        if let Some(error) = self.next_push_error.take() {
            return Err(error);
        }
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

    pub fn pull_frame(&mut self) -> Result<Option<Frame>, AvError> {
        #[cfg(feature = "software")]
        if let Some(error) = self.next_pull_error.take() {
            return Err(error);
        }
        let mut frame = Frame::new()?;
        let rc = unsafe { av_buffersink_get_frame(self.sink.as_ptr(), frame.as_mut_ptr()) };
        if rc == 0 {
            return Ok(Some(frame));
        }
        if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
            return Ok(None);
        }
        Err(AvError::new(rc, "av_buffersink_get_frame"))
    }

    #[cfg(feature = "software")]
    pub fn inject_next_push_error(&mut self, error: AvError) {
        self.next_push_error = Some(error);
    }

    #[cfg(feature = "software")]
    pub fn inject_next_pull_error(&mut self, error: AvError) {
        self.next_pull_error = Some(error);
    }

    pub fn finish(&mut self) -> Result<(), AvError> {
        let rc = unsafe {
            av_buffersrc_add_frame_flags(self.source.as_ptr(), core::ptr::null_mut(), 0)
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_buffersrc_add_frame_flags"));
        }
        Ok(())
    }

    pub fn sink_time_base(&self) -> AVRational {
        unsafe { av_buffersink_get_time_base(self.sink.as_ptr()) }
    }

    pub fn sink_width(&self) -> i32 {
        unsafe { strim_buffersink_get_w(self.sink.as_ptr()) }
    }

    pub fn sink_height(&self) -> i32 {
        unsafe { strim_buffersink_get_h(self.sink.as_ptr()) }
    }

    pub fn is_configured(&self) -> bool {
        self.configured
    }
}

impl Drop for FilterGraph {
    fn drop(&mut self) {
        let mut graph = self.graph.as_ptr();
        unsafe { avfilter_graph_free(&mut graph) };
        self.configured = false;
    }
}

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

    let filter = unsafe { avfilter_get_by_name(filter_name.as_ptr()) };
    if filter.is_null() {
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_get_by_name"));
    }

    let mut context: *mut AVFilterContext = core::ptr::null_mut();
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
    let input_filter = unsafe { strim_filterinout_filter(inputs) };
    let input_pad = unsafe { strim_filterinout_pad_idx(inputs) };
    let output_filter = unsafe { strim_filterinout_filter(outputs) };
    let output_pad = unsafe { strim_filterinout_pad_idx(outputs) };
    if input_filter.is_null() || output_filter.is_null() || input_pad < 0 || output_pad < 0 {
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_graph_parse_ptr"));
    }
    if unsafe { !strim_filterinout_next(inputs).is_null() || !strim_filterinout_next(outputs).is_null() } {
        return Err(AvError::new(AVERROR_EINVAL, "avfilter_graph_parse_ptr"));
    }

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
    unsafe { avfilter_inout_free(list) };
}

fn free_graph(graph: NonNull<AVFilterGraph>) {
    let mut graph_ptr = graph.as_ptr();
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

    #[test]
    fn hw_buffer_source_requires_and_accepts_a_frames_context() {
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

    #[test]
    fn production_audio_chain_reframes_variable_input_for_libfdk_aac() {
        const ABUFFER_ARGS: &str =
            "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo";

        let mut graph = FilterGraph::audio(audio_filter_chain(), ABUFFER_ARGS)
            .expect("the production audio chain (with asetnsamples) must configure");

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
