/*
 * Smoke test for the vendored FFmpeg/nv-codec-headers build (tag n13.1.15.0).
 *
 * This is a header-only compile/version check. There is nothing to link: the
 * library exposes only the ffnvcodec headers. The test proves two things that
 * a broken archive, a missing include root, or a mis-set pin would break:
 *
 *   1. Consumers can include both <ffnvcodec/nvEncodeAPI.h> and
 *      <ffnvcodec/dynlink_loader.h> through the library's `includes` path.
 *   2. The pinned SDK reports the expected version (NVENC API 13.1), which
 *      matches the Video Codec SDK 13.1.15 correspondence in the README.
 *
 * It is arch-neutral: the same headers serve the FFmpeg build on amd64 and
 * arm64.
 */

#include <ffnvcodec/dynlink_loader.h>
#include <ffnvcodec/nvEncodeAPI.h>

#include <cstdio>

namespace {

// Exact accepted values for the pinned n13.1.15.0 tag. A different value means
// the wrong archive was fetched or the pin drifted, so fail loudly.
constexpr int kExpectedMajor = 13;
constexpr int kExpectedMinor = 1;

// version_is_expected returns true when both SDK components match the pin. The
// guard clauses fail fast on the first mismatch with the actual value.
bool version_is_expected()
{
  if (NVENCAPI_MAJOR_VERSION != kExpectedMajor)
  {
    std::fprintf(stderr,
                 "nv_codec_headers_smoke_test: NVENCAPI_MAJOR_VERSION is %d, want %d\n",
                 NVENCAPI_MAJOR_VERSION, kExpectedMajor);
    return false;
  }
  if (NVENCAPI_MINOR_VERSION != kExpectedMinor)
  {
    std::fprintf(stderr,
                 "nv_codec_headers_smoke_test: NVENCAPI_MINOR_VERSION is %d, want %d\n",
                 NVENCAPI_MINOR_VERSION, kExpectedMinor);
    return false;
  }
  return true;
}

} // namespace

int main()
{
  if (!version_is_expected())
  {
    return 1;
  }
  std::printf("nv_codec_headers_smoke_test: PASS (NVENC API %d.%d)\n",
              NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION);
  return 0;
}
