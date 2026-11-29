#!/bin/sh
# ffmpeg stage runner. The env file holds the Twitch stream key, so xtrace
# stays off, the umask is tightened, and ffmpeg stderr is passed through a
# redaction filter before it can reach the logs.
set -euo pipefail
umask 027

FFMPEG_BIN="${FFMPEG_BIN:-/ffmpeg}"
ENV_FILE="${STRIMSERVER_ENV_FILE:-/strimserver.env}"

set -a
. "$ENV_FILE"
set +a

# Run ffmpeg behind a FIFO so its stderr can be redacted in-flight. The active
# stage function does NOT exec past the filter: it waits for ffmpeg, waits for
# the filter to drain, and returns ffmpeg's exit status unchanged.
run_ffmpeg() {
   fifo_dir="$(mktemp -d "${TMPDIR:-/tmp}/strimserver-transcode.XXXXXX")" || {
      printf 'transcode: cannot create temp dir for the stderr filter\n' >&2
      return 1
   }
   fifo="$fifo_dir/stderr.fifo"
   if ! mkfifo "$fifo"; then
      printf 'transcode: cannot create the stderr filter FIFO\n' >&2
      rm -rf "$fifo_dir"
      return 1
   fi
   if [ -n "${TWITCH_STREAM_KEY:-}" ]; then
      sed "s|${TWITCH_STREAM_KEY}|REDACTED|g" <"$fifo" >&2 &
   else
      cat <"$fifo" >&2 &
   fi
   filter_pid=$!
   nice -n "$FFMPEG_NICE" "$FFMPEG_BIN" "$@" 2>"$fifo" &
   ffmpeg_pid=$!
   # The shell now owns ffmpeg instead of exec'ing it, so forward shutdown
   # signals explicitly; otherwise a container stop would orphan the encoder.
   trap 'kill -TERM "$ffmpeg_pid" 2>/dev/null || true' TERM INT
   ffmpeg_status=0
   wait "$ffmpeg_pid" || ffmpeg_status=$?
   trap - TERM INT
   wait "$filter_pid" || true
   rm -rf "$fifo_dir"
   return "$ffmpeg_status"
}

# loglevel is a string or a number containing one of the following values:
#
# ‘quiet, -8’
# Show nothing at all; be silent.
#
# ‘panic, 0’
# Only show fatal errors which could lead the process to crash, such as an assertion failure. This is not currently used for anything.
#
# ‘fatal, 8’
# Only show fatal errors. These are errors after which the process absolutely cannot continue.
#
# ‘error, 16’
# Show all errors, including ones which can be recovered from.
#
# ‘warning, 24’
# Show all warnings and errors. Any message related to possibly incorrect or unexpected events will be shown.
#
# ‘info, 32’
# Show informative messages during processing. This is in addition to warnings and errors. This is the default value.
#
# ‘verbose, 40’
# Same as info, except more verbose.
#
# ‘debug, 48’
# Show everything, including debugging information.
#
# ‘trace, 56’
: "${FFMPEG_LOG_LEVEL:?FFMPEG_LOG_LEVEL is not set}"
: "${FFMPEG_NICE:?FFMPEG_NICE is not set}"


: "${STRIMSERVER_RTSP_PORT:?STRIMSERVER_RTSP_PORT is not set}"

# Fail fast if missing
: "${NORMALIZED_MPEGTS_SOCKET:?NORMALIZED_MPEGTS_SOCKET is required}"


INGRESS0_PATH="ingress0"
NORMALIZED_PATH="normalized"

RTSP_READ_URL_TEMPLATE="rtsp://127.0.0.1:$STRIMSERVER_RTSP_PORT/%s"

INGRESS0_READ_URL="$(printf "$RTSP_READ_URL_TEMPLATE" "$INGRESS0_PATH")"

NORMALIZED_PUBLISH_URL="unix:$NORMALIZED_MPEGTS_SOCKET"
NORMALIZED_READ_URL="$(printf "$RTSP_READ_URL_TEMPLATE" "$NORMALIZED_PATH")"

normalize() {

   INPUT_RTSP_URL="$INGRESS0_READ_URL"

   OUTPUT_SOCKET_URL="$NORMALIZED_PUBLISH_URL"

   : "${NORMALIZED_VIDEO_BITRATE:?NORMALIZED_VIDEO_BITRATE is not set}"
   : "${NORMALIZED_VIDEO_MAXRATE:?NORMALIZED_VIDEO_MAXRATE is not set}"
   : "${NORMALIZED_VIDEO_MINRATE:?NORMALIZED_VIDEO_MINRATE is not set}"
   : "${NORMALIZED_VIDEO_BUFSIZE:?NORMALIZED_VIDEO_BUFSIZE is not set}"
   : "${NORMALIZED_AUDIO_BITRATE:?NORMALIZED_AUDIO_BITRATE is not set}"

   VIDEO_FILTER="\
   scale_cuda=w=iw:h=ih:format=p010le:interp_algo=bicubic:passthrough=0,\
   fps=60,setpts=N/(60*TB),\
   "

   AUDIO_FILTER="aresample=out_sample_rate=48000:out_sample_fmt=s16:out_chlayout=stereo"

   run_ffmpeg \
     -loglevel "$FFMPEG_LOG_LEVEL" \
     -noauto_conversion_filters \
     -init_hw_device cuda=strim_gpu:0 \
     -filter_hw_device strim_gpu \
     -err_detect ignore_err \
     -fflags +nobuffer+discardcorrupt+genpts \
     -flags low_delay+output_corrupt \
     -analyzeduration 0 \
     -probesize 32 \
     -thread_queue_size 16 \
     -flags2 +showall \
     -hwaccel cuda \
     -hwaccel_output_format cuda \
     -c:v hevc_cuvid \
     -rtsp_transport tcp \
     -i "$INPUT_RTSP_URL" \
     -map 0:v:0 \
     -map 0:a:0 \
     -filter:v "$VIDEO_FILTER" \
     -filter:a "$AUDIO_FILTER" \
     -noautoscale \
     -r:v 60 \
     -fps_mode:v cfr \
     -c:v hevc_nvenc \
     -b:v "$NORMALIZED_VIDEO_BITRATE" \
     -maxrate "$NORMALIZED_VIDEO_MAXRATE" \
     -minrate "$NORMALIZED_VIDEO_MINRATE" \
     -bufsize "$NORMALIZED_VIDEO_BUFSIZE" \
     -preset p4 \
     -tune ull \
     -rc cbr \
     -zerolatency 1 \
     -delay 0 \
     -rc-lookahead 0 \
     -profile:v main10 \
     -g 120 \
     -bf 0 \
     -multipass qres \
     -spatial-aq 1 -aq-strength 8 \
     -temporal-aq 1 \
     -c:a libfdk_aac -b:a "$NORMALIZED_AUDIO_BITRATE" \
     -flush_packets 1 \
     -avioflags direct \
     -f mpegts \
     "$OUTPUT_SOCKET_URL"
}


scale_and_egress() {

   : "${TWITCH_INGEST_SERVER:?TWITCH_INGEST_SERVER is not set (e.g. ingest.global-contribute.live-video.net)}"
   : "${TWITCH_STREAM_KEY:?TWITCH_STREAM_KEY is not set - you should get this from twitch...}"
   : "${BANDWIDTH_TEST:?BANDWIDTH_TEST is not set}"

   case "${BANDWIDTH_TEST:-}" in
     1|true|TRUE|True|yes|YES|Yes|y|Y|on|ON|On)
       BW_PARAM="?bandwidthtest=true"
       ;;
     0|false|FALSE|False|no|NO|No|n|N|off|OFF|Off|"")
       BW_PARAM=""
       ;;
     *)
       echo "Invalid BANDWIDTH_TEST: '${BANDWIDTH_TEST:-}' (use true/false)"
       exit 2
       ;;
   esac

   INPUT_RTSP_URL="$NORMALIZED_READ_URL"
   TWITCH_RTMP_URL="rtmp://${TWITCH_INGEST_SERVER}/app/${TWITCH_STREAM_KEY}${BW_PARAM}"

   # In-container backstop: a decimal-seconds file shared through /tmp. Missing,
   # empty, "0", or any non-digit content (including internal whitespace such as
   # "12 34"/"12\n34") leaves the backstop disabled.
   EGRESS_TIMEOUT_FILE="${EGRESS_TIMEOUT_FILE:-/tmp/strimserver-egress-timeout}"
   BACKSTOP_ARGS=""
   if [ -r "$EGRESS_TIMEOUT_FILE" ]; then
      # Drop CR, trim leading/trailing spaces and tabs per line. Command
      # substitution drops the trailing newline(s); internal whitespace/newlines
      # stay put so a corrupt "12 34" or "12\n34" is rejected below.
      backstop_secs="$(tr -d '\r' < "$EGRESS_TIMEOUT_FILE" 2>/dev/null \
         | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' || true)"
      case "$backstop_secs" in
         ''|*[!0-9]*) : ;;
         0)           : ;;
         *)           BACKSTOP_ARGS="-t $backstop_secs" ;;
      esac
   fi
   # run_ffmpeg passes $BACKSTOP_ARGS unquoted immediately before the RTMP URL:
   # it expands to either nothing or exactly "-t <seconds>" (two words) -- never
   # shell text, and no eval is used.

   : "${SCALED_VIDEO_HEIGHT_PIXELS:?SCALED_VIDEO_HEIGHT_PIXELS is not set}"

   : "${EGRESS_VIDEO_BITRATE:?EGRESS_VIDEO_BITRATE is not set}"
   : "${EGRESS_VIDEO_MAXRATE:?EGRESS_VIDEO_MAXRATE is not set}"
   : "${EGRESS_VIDEO_MINRATE:?EGRESS_VIDEO_MINRATE is not set}"
   : "${EGRESS_VIDEO_BUFSIZE:?EGRESS_VIDEO_BUFSIZE is not set}"
   : "${EGRESS_AUDIO_BITRATE:?EGRESS_AUDIO_BITRATE is not set}"

   VIDEO_FILTER="\
   scale_cuda=-2:${SCALED_VIDEO_HEIGHT_PIXELS}:format=nv12:interp_algo=bicubic:passthrough=0,\
   fps=60,setpts=N/(60*TB),\
   "

   AUDIO_FILTER="aresample=out_sample_rate=48000:out_sample_fmt=s16:out_chlayout=stereo"

   run_ffmpeg \
     -loglevel "$FFMPEG_LOG_LEVEL" \
     -noauto_conversion_filters \
     -init_hw_device cuda=strim_gpu:0 \
     -filter_hw_device strim_gpu \
     -err_detect ignore_err \
     -fflags +nobuffer \
     -flags low_delay \
     -analyzeduration 0 \
     -probesize 32 \
     -thread_queue_size 16 \
     -flags2 +showall \
     -hwaccel cuda \
     -hwaccel_output_format cuda \
     -c:v hevc_cuvid \
     -rtsp_transport tcp \
     -i "$INPUT_RTSP_URL" \
     -map 0:v:0 \
     -map 0:a:0 \
     -filter:v "$VIDEO_FILTER" \
     -filter:a "$AUDIO_FILTER" \
     -r:v 60 \
     -fps_mode:v cfr \
     -c:v h264_nvenc \
     -b:v "$EGRESS_VIDEO_BITRATE" \
     -maxrate "$EGRESS_VIDEO_MAXRATE" \
     -minrate "$EGRESS_VIDEO_MINRATE" \
     -bufsize "$EGRESS_VIDEO_BUFSIZE" \
     -preset p5 \
     -tune ull \
     -rc cbr \
     -zerolatency 1 \
     -delay 0 \
     -rc-lookahead 0 \
     -profile:v high \
     -g 120 \
     -bf 0 \
     -multipass qres \
     -spatial-aq 1 -aq-strength 8 \
     -temporal-aq 1 \
     -c:a libfdk_aac -b:a "$EGRESS_AUDIO_BITRATE" \
     -flvflags no_duration_filesize \
     -flush_packets 1 \
     -avioflags direct \
     -f flv \
     $BACKSTOP_ARGS \
     "$TWITCH_RTMP_URL"
}

single_stage_egress() {

   : "${TWITCH_INGEST_SERVER:?TWITCH_INGEST_SERVER is not set (e.g. ingest.global-contribute.live-video.net)}"
   : "${TWITCH_STREAM_KEY:?TWITCH_STREAM_KEY is not set - you should get this from twitch...}"
   : "${BANDWIDTH_TEST:?BANDWIDTH_TEST is not set}"

   case "${BANDWIDTH_TEST:-}" in
     1|true|TRUE|True|yes|YES|Yes|y|Y|on|ON|On)
       BW_PARAM="?bandwidthtest=true"
       ;;
     0|false|FALSE|False|no|NO|No|n|N|off|OFF|Off|"")
       BW_PARAM=""
       ;;
     *)
       echo "Invalid BANDWIDTH_TEST: '${BANDWIDTH_TEST:-}' (use true/false)"
       exit 2
       ;;
   esac

   INPUT_RTSP_URL="$INGRESS0_READ_URL"
   TWITCH_RTMP_URL="rtmp://${TWITCH_INGEST_SERVER}/app/${TWITCH_STREAM_KEY}${BW_PARAM}"

   # In-container backstop: a decimal-seconds file shared through /tmp. Missing,
   # empty, "0", or any non-digit content (including internal whitespace such as
   # "12 34"/"12\n34") leaves the backstop disabled.
   EGRESS_TIMEOUT_FILE="${EGRESS_TIMEOUT_FILE:-/tmp/strimserver-egress-timeout}"
   BACKSTOP_ARGS=""
   if [ -r "$EGRESS_TIMEOUT_FILE" ]; then
      # Drop CR, trim leading/trailing spaces and tabs per line. Command
      # substitution drops the trailing newline(s); internal whitespace/newlines
      # stay put so a corrupt "12 34" or "12\n34" is rejected below.
      backstop_secs="$(tr -d '\r' < "$EGRESS_TIMEOUT_FILE" 2>/dev/null \
         | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' || true)"
      case "$backstop_secs" in
         ''|*[!0-9]*) : ;;
         0)           : ;;
         *)           BACKSTOP_ARGS="-t $backstop_secs" ;;
      esac
   fi
   # run_ffmpeg passes $BACKSTOP_ARGS unquoted immediately before the RTMP URL:
   # it expands to either nothing or exactly "-t <seconds>" (two words) -- never
   # shell text, and no eval is used.

   : "${SCALED_VIDEO_HEIGHT_PIXELS:?SCALED_VIDEO_HEIGHT_PIXELS is not set}"

   : "${EGRESS_VIDEO_BITRATE:?EGRESS_VIDEO_BITRATE is not set}"
   : "${EGRESS_VIDEO_MAXRATE:?EGRESS_VIDEO_MAXRATE is not set}"
   : "${EGRESS_VIDEO_MINRATE:?EGRESS_VIDEO_MINRATE is not set}"
   : "${EGRESS_VIDEO_BUFSIZE:?EGRESS_VIDEO_BUFSIZE is not set}"
   : "${EGRESS_AUDIO_BITRATE:?EGRESS_AUDIO_BITRATE is not set}"

   VIDEO_FILTER="\
   scale_cuda=-2:${SCALED_VIDEO_HEIGHT_PIXELS}:format=nv12:interp_algo=bicubic:passthrough=0,\
   fps=60,setpts=N/(60*TB),\
   "

   AUDIO_FILTER="aresample=out_sample_rate=48000:out_sample_fmt=s16:out_chlayout=stereo"

   run_ffmpeg \
     -loglevel "$FFMPEG_LOG_LEVEL" \
     -noauto_conversion_filters \
     -init_hw_device cuda=strim_gpu:0 \
     -filter_hw_device strim_gpu \
     -err_detect ignore_err \
     -fflags +nobuffer+discardcorrupt+genpts \
     -flags low_delay+output_corrupt \
     -analyzeduration 0 \
     -probesize 32 \
     -thread_queue_size 16 \
     -flags2 +showall \
     -hwaccel cuda \
     -hwaccel_output_format cuda \
     -c:v hevc_cuvid \
     -rtsp_transport tcp \
     -i "$INPUT_RTSP_URL" \
     -map 0:v:0 \
     -map 0:a:0 \
     -filter:v "$VIDEO_FILTER" \
     -filter:a "$AUDIO_FILTER" \
     -r:v 60 \
     -fps_mode:v cfr \
     -c:v h264_nvenc \
     -b:v "$EGRESS_VIDEO_BITRATE" \
     -maxrate "$EGRESS_VIDEO_MAXRATE" \
     -minrate "$EGRESS_VIDEO_MINRATE" \
     -bufsize "$EGRESS_VIDEO_BUFSIZE" \
     -preset p7 \
     -tune hq \
     -rc cbr \
     -profile:v high \
     -g 120 \
     -bf 4 \
     -multipass qres \
     -spatial-aq 1 -aq-strength 8 \
     -temporal-aq 1 \
     -c:a libfdk_aac -b:a "$EGRESS_AUDIO_BITRATE" \
     -flvflags no_duration_filesize \
     -flush_packets 1 \
     -avioflags direct \
     -f flv \
     $BACKSTOP_ARGS \
     "$TWITCH_RTMP_URL"

     # -zerolatency 1 \
     # -delay 0 \
     # -rc-lookahead 0 \
}

STAGE="${1:?usage: transcode.sh <normalize|scale_and_egress|single_stage_egress>}"

printf 'transcode: stage=%s\n' "$STAGE"

case "$STAGE" in
   normalize|scale_and_egress|single_stage_egress) "$STAGE" ;;
   *) echo "transcode.sh: unknown stage '$STAGE' (want: normalize|scale_and_egress|single_stage_egress)" >&2; exit 64 ;;
esac
