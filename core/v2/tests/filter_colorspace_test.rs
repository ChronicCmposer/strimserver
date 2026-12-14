use strimserver_v2::ffi::av::{
    AVCOL_RANGE_MPEG, AVCOL_SPC_BT709, FilterGraph,
};
use strimserver_v2::ffi::av::log_bridge;
use strimserver_v2::media::av::{Decoder, SourceId};
use strimserver_v2::media::source::{
    open_offline_demux, seek_to_start, select_streams, video_source_args, video_source_params,
    PacketSource, TaggedDemuxer,
};
use strimserver_v2::media::decode::{decode_packet, DecodeAction, DecodeErrorTracker};
use strimserver_v2::media::demux::PacketKind;
use strimserver_v2::media::filter::video_filter_chain;

const FRAMES: usize = 60;

fn offline_clip_path() -> std::path::PathBuf {
    fn find(dir: &std::path::Path, depth: usize) -> Option<std::path::PathBuf> {
        if depth == 0 {
            return None;
        }
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|name| name == "strimserver-offline-2160p60.mp4")
            {
                return Some(path);
            }
            if path.is_dir() {
                if let Some(found) = find(&path, depth - 1) {
                    return Some(found);
                }
            }
        }
        None
    }
    let root = std::env::var("TEST_SRCDIR").expect("TEST_SRCDIR is set by bazel test");
    find(std::path::Path::new(&root), 8).expect("the offline clip is in the test runfiles")
}

#[test]
fn d113_buffer_source_advertises_bt709_tv_and_sends_no_property_warnings() {
    log_bridge::install_property_warning_counter();

    let path = offline_clip_path();
    let mut demux = open_offline_demux(path.to_str().expect("utf8 fixture path"))
        .expect("the offline fixture opens");
    seek_to_start(&mut demux).expect("the offline clip rewinds to its first keyframe");
    let selection = select_streams(&demux.stream_descriptors())
        .expect("the fixture passes the strict selector");
    let info = demux
        .stream_info(selection.video)
        .expect("the fixture has a video stream");
    assert_eq!(
        info.color_space, AVCOL_SPC_BT709,
        "fixture video stream must signal bt709"
    );
    assert_eq!(
        info.color_range, AVCOL_RANGE_MPEG,
        "fixture video stream must signal tv range"
    );

    let source_args = video_source_args(&info, info.format);
    assert!(
        source_args.contains("colorspace=1"),
        "buffer args must carry bt709 (1): {source_args}"
    );
    assert!(
        source_args.contains("range=1"),
        "buffer args must carry tv/mpeg range (1): {source_args}"
    );

    let chain = video_filter_chain(36, true)
        .expect("canvas size is valid")
        .replace("format=nv12", "format=yuv420p");

    let mut args_graph =
        FilterGraph::video(&chain, &source_args).expect("args buffer source configures");
    let params = video_source_params(&info, info.format);
    let mut params_graph = FilterGraph::video_with_params(&chain, params)
        .expect("AVBufferSrcParameters buffer source configures");

    let mut decoder = Decoder::new("hevc").expect("the pinned hevc decoder is linked");
    demux
        .configure_decoder(selection.video, &mut decoder)
        .expect("decoder parameters copy");
    decoder.open().expect("hevc decoder opens");

    let live_deadline = demux.deadline();
    let mut tagged = TaggedDemuxer::with_deadline(demux, selection, live_deadline);

    let mut tracker = DecodeErrorTracker::new();
    let mut decoded = 0usize;
    let mut pulled = 0usize;
    while decoded < FRAMES {
        let item = match tagged.next_packet() {
            Ok(Some(item)) => item,
            Ok(None) => panic!("the fixture ended after {decoded} decoded frames"),
            Err(error) => panic!("fixture read failed: {error:?}"),
        };
        if item.kind != PacketKind::Video {
            continue;
        }
        let mut frames = Vec::new();
        let action = decode_packet(
            &mut decoder,
            &item.packet,
            SourceId::Offline,
            1,
            &mut tracker,
            &mut frames,
        );
        assert_eq!(action, DecodeAction::Continue, "fixture decode error");
        for mut frame in frames {
            decoded += 1;
            args_graph
                .push_frame(frame.frame_mut())
                .expect("args graph accepts the decoded frame");
            while args_graph.pull_frame().expect("args graph pull").is_some() {
                pulled += 1;
            }
            params_graph
                .push_frame(frame.frame_mut())
                .expect("params graph accepts the decoded frame");
            while params_graph.pull_frame().expect("params graph pull").is_some() {
                pulled += 1;
            }
            if decoded >= FRAMES {
                break;
            }
        }
    }

    assert_eq!(decoded, FRAMES, "decoded frame count");
    assert!(
        pulled >= FRAMES,
        "the filter graphs must emit at least one frame per input, emitted {pulled}"
    );
    assert_eq!(
        log_bridge::property_warning_count(),
        0,
        "D113: buffer source color space/range must match the decoded frames"
    );
}
