/*
 * Smoke test for the vendored Fraunhofer FDK AAC 3.0.0 build (classic
 * cpp/ library, no xhe-aac).
 *
 * Checks the compiled-in library major versions (encoder 4 / decoder 3), then
 * runs a real stereo AAC-LC roundtrip: encode silence, pull the
 * AudioSpecificConfig from aacEncInfo, configure a raw-transport decoder with
 * it, feed the encoder's bitstream to the decoder, and decode one frame. This
 * exercises the version plumbing, the encoder/decoder entry points, and the
 * DSP path, so a broken source list, missing include dir, or miscompiled
 * static archive fails here.
 */

#include "aacdecoder_lib.h"
#include "aacenc_lib.h"

#include <cstdio>

namespace {

// Exact accepted majors for the pinned 3.0.0 release. A different value means
// the wrong archive or ABI was linked, so fail loudly with the actual value.
constexpr int kExpectedEncoderMajor = 4;
constexpr int kExpectedDecoderMajor = 3;

constexpr int kSampleRate = 44100;
constexpr UINT kChannelCount = 2;
constexpr UINT kBitrate = 128000;
constexpr int kFrameSamplesPerChannel = 1024;
constexpr int kMaxEncodeAttempts = 40;
constexpr int kOutputBytes = 8192;

bool versions_are_accepted()
{
  if (AACENCODER_LIB_VL0 != kExpectedEncoderMajor)
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: AACENCODER_LIB_VL0 is %d, want %d\n",
                 AACENCODER_LIB_VL0, kExpectedEncoderMajor);
    return false;
  }
  if (AACDECODER_LIB_VL0 != kExpectedDecoderMajor)
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: AACDECODER_LIB_VL0 is %d, want %d\n",
                 AACDECODER_LIB_VL0, kExpectedDecoderMajor);
    return false;
  }
  return true;
}

// RAII guards keep every early return leak-free without nesting cleanup.
class EncoderGuard
{
public:
  EncoderGuard() = default;
  EncoderGuard(const EncoderGuard&) = delete;
  EncoderGuard& operator=(const EncoderGuard&) = delete;
  ~EncoderGuard()
  {
    if (handle_ != nullptr)
    {
      aacEncClose(&handle_);
    }
  }

  HANDLE_AACENCODER* out() { return &handle_; }
  HANDLE_AACENCODER get() const { return handle_; }

private:
  HANDLE_AACENCODER handle_ = nullptr;
};

class DecoderGuard
{
public:
  DecoderGuard() = default;
  DecoderGuard(const DecoderGuard&) = delete;
  DecoderGuard& operator=(const DecoderGuard&) = delete;
  ~DecoderGuard()
  {
    if (handle_ != nullptr)
    {
      aacDecoder_Close(handle_);
    }
  }

  bool open(TRANSPORT_TYPE transport, UINT layers)
  {
    handle_ = aacDecoder_Open(transport, layers);
    return handle_ != nullptr;
  }
  HANDLE_AACDECODER get() const { return handle_; }

private:
  HANDLE_AACDECODER handle_ = nullptr;
};

bool set_encoder_param(HANDLE_AACENCODER encoder, AACENC_PARAM param, UINT value)
{
  const AACENC_ERROR status = aacEncoder_SetParam(encoder, param, value);
  if (status != AACENC_OK)
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: aacEncoder_SetParam(0x%x, %u) failed: 0x%x\n",
                 static_cast<unsigned>(param), value, status);
    return false;
  }
  return true;
}

// Encodes one access unit of stereo silence and returns the bitstream bytes in
// `out_bitstream`. AAC has a codec delay, so a few priming frames may produce
// no output before the first real access unit appears.
bool encode_silence(HANDLE_AACENCODER encoder,
                    AACENC_InfoStruct* out_info,
                    UCHAR* out_bitstream,
                    int out_capacity,
                    int* out_bytes)
{
  if (aacEncEncode(encoder, nullptr, nullptr, nullptr, nullptr) != AACENC_OK)
  {
    std::fprintf(stderr, "fdk_aac_smoke_test: encoder init failed\n");
    return false;
  }
  if (aacEncInfo(encoder, out_info) != AACENC_OK)
  {
    std::fprintf(stderr, "fdk_aac_smoke_test: aacEncInfo failed\n");
    return false;
  }
  if (out_info->confSize == 0)
  {
    std::fprintf(stderr, "fdk_aac_smoke_test: empty AudioSpecificConfig\n");
    return false;
  }

  INT_PCM input[kFrameSamplesPerChannel * kChannelCount] = {};
  void* in_buffers[] = {input};
  INT in_ids[] = {IN_AUDIO_DATA};
  INT in_sizes[] = {static_cast<INT>(sizeof(input))};
  INT in_el_sizes[] = {static_cast<INT>(sizeof(INT_PCM))};
  AACENC_BufDesc in_desc = {};
  in_desc.numBufs = 1;
  in_desc.bufs = in_buffers;
  in_desc.bufferIdentifiers = in_ids;
  in_desc.bufSizes = in_sizes;
  in_desc.bufElSizes = in_el_sizes;

  void* out_buffers[] = {out_bitstream};
  INT out_ids[] = {OUT_BITSTREAM_DATA};
  INT out_sizes[] = {out_capacity};
  INT out_el_sizes[] = {static_cast<INT>(sizeof(UCHAR))};
  AACENC_BufDesc out_desc = {};
  out_desc.numBufs = 1;
  out_desc.bufs = out_buffers;
  out_desc.bufferIdentifiers = out_ids;
  out_desc.bufSizes = out_sizes;
  out_desc.bufElSizes = out_el_sizes;

  for (int attempt = 0; attempt < kMaxEncodeAttempts; ++attempt)
  {
    AACENC_InArgs in_args = {};
    in_args.numInSamples =
        static_cast<INT>(kFrameSamplesPerChannel * kChannelCount);
    AACENC_OutArgs out_args = {};

    const AACENC_ERROR status = aacEncEncode(encoder, &in_desc, &out_desc,
                                             &in_args, &out_args);
    if (status != AACENC_OK)
    {
      std::fprintf(stderr,
                   "fdk_aac_smoke_test: aacEncEncode failed: 0x%x\n", status);
      return false;
    }
    if (out_args.numOutBytes > 0)
    {
      *out_bytes = out_args.numOutBytes;
      return true;
    }
  }

  std::fprintf(stderr,
               "fdk_aac_smoke_test: encoder produced no bitstream after %d frames\n",
               kMaxEncodeAttempts);
  return false;
}

// Decodes the first access unit of `bitstream` into a throwaway PCM buffer and
// requires AAC_DEC_OK.
bool decode_bitstream(HANDLE_AACDECODER decoder,
                      UCHAR* asc_buf,
                      UINT asc_size,
                      UCHAR* bitstream,
                      int bitstream_bytes)
{
  UCHAR* asc_buffers[] = {asc_buf};
  UINT asc_sizes[] = {asc_size};
  if (aacDecoder_ConfigRaw(decoder, asc_buffers, asc_sizes) != AAC_DEC_OK)
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: aacDecoder_ConfigRaw failed\n");
    return false;
  }

  UINT bytes_valid = static_cast<UINT>(bitstream_bytes);
  UCHAR* input_buffers[] = {bitstream};
  UINT input_sizes[] = {static_cast<UINT>(bitstream_bytes)};
  const AAC_DECODER_ERROR fill_status =
      aacDecoder_Fill(decoder, input_buffers, input_sizes, &bytes_valid);
  if (fill_status != AAC_DEC_OK)
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: aacDecoder_Fill failed: 0x%x\n",
                 fill_status);
    return false;
  }

  INT_PCM decoded[kFrameSamplesPerChannel * kChannelCount] = {};
  const AAC_DECODER_ERROR decode_status =
      aacDecoder_DecodeFrame(decoder, decoded,
                             static_cast<INT>(kFrameSamplesPerChannel *
                                              kChannelCount),
                             0);
  if (decode_status != AAC_DEC_OK)
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: aacDecoder_DecodeFrame failed: 0x%x\n",
                 decode_status);
    return false;
  }
  return true;
}

bool encoder_decoder_roundtrip_works()
{
  EncoderGuard encoder;
  const AACENC_ERROR open_status = aacEncOpen(encoder.out(), 0, kChannelCount);
  if (open_status != AACENC_OK || encoder.get() == nullptr)
  {
    std::fprintf(stderr, "fdk_aac_smoke_test: aacEncOpen failed: 0x%x\n",
                 open_status);
    return false;
  }

  // Configure a 44.1 kHz stereo AAC-LC raw-transport encoder at 128 kbps.
  if (!set_encoder_param(encoder.get(), AACENC_AOT, AOT_AAC_LC) ||
      !set_encoder_param(encoder.get(), AACENC_SAMPLERATE, kSampleRate) ||
      !set_encoder_param(encoder.get(), AACENC_CHANNELMODE, MODE_2) ||
      !set_encoder_param(encoder.get(), AACENC_BITRATE, kBitrate) ||
      !set_encoder_param(encoder.get(), AACENC_TRANSMUX, TT_MP4_RAW))
  {
    return false;
  }

  AACENC_InfoStruct info = {};
  UCHAR bitstream[kOutputBytes] = {};
  int bitstream_bytes = 0;
  if (!encode_silence(encoder.get(), &info, bitstream, kOutputBytes,
                      &bitstream_bytes))
  {
    return false;
  }

  DecoderGuard decoder;
  if (!decoder.open(TT_MP4_RAW, 1))
  {
    std::fprintf(stderr,
                 "fdk_aac_smoke_test: aacDecoder_Open returned null\n");
    return false;
  }
  if (!decode_bitstream(decoder.get(), info.confBuf, info.confSize, bitstream,
                        bitstream_bytes))
  {
    return false;
  }
  return true;
}

} // namespace

int main()
{
  if (!versions_are_accepted())
  {
    return 1;
  }
  if (!encoder_decoder_roundtrip_works())
  {
    return 1;
  }

  std::printf(
      "fdk_aac_smoke_test: PASS: encoder v%d / decoder v%d roundtrip\n",
      AACENCODER_LIB_VL0, AACDECODER_LIB_VL0);
  return 0;
}
