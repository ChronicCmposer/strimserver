/*
 * Smoke test for the vendored NVIDIA CUDA redistributable headers (release
 * 13.5.0, component archives 13.5.37).
 *
 * This is a header-only compile/version check. It deliberately does NOT link
 * the prebuilt glibc libcudart/libnvvm archives: they do not match this repo's
 * musl/zig toolchain, and none of this host-side CUDA tooling is linked into
 * the shipped controller. The test proves three things a broken archive, a
 * wrong include root, or a drifted pin would break:
 *
 *   1. <cuda_runtime.h> resolves through the stable composed :cuda_cudart
 *      label, and its quoted "crt/host_config.h" include resolves through the
 *      cuda_crt include root that :cuda_cudart also composes.
 *   2. <crt/host_config.h> is directly includable as a public header.
 *   3. <nvvm.h> resolves through :libnvvm_headers' nvvm/include root.
 *
 * Besides compiling, it asserts the pinned runtime version. CUDART_VERSION is
 * 13050 for CUDA 13.5 (major*1000 + minor*10, independent of the 13.5.37 patch
 * build), so a different value means the wrong archive was fetched.
 */

// The crt headers are "internal" and #warning when included without this
// marker, which nvcc normally sets. Defining it keeps the check warning-free
// while still exercising the real include path.
#define __CUDA_INCLUDE_COMPILER_INTERNAL_HEADERS__

#include <crt/host_config.h>
#include <cuda_runtime.h>
#include <nvvm.h>

#include <cstdio>
#include <type_traits>

namespace {

constexpr int kExpectedCudartVersion = 13050; // CUDA 13.5

// libnvvm ships no compile-time version macro, so there is no NVVM version
// constant to assert. Check the ABI instead: nvvmVersion must keep the
// documented `nvvmResult nvvmVersion(int*, int*)` signature. decltype is
// unevaluated, so this compiles without linking libnvvm.
using NvvmVersionFn = nvvmResult (*)(int*, int*);
static_assert(
    std::is_same<decltype(&nvvmVersion), NvvmVersionFn>::value,
    "nvvmVersion signature is not nvvmResult(int*, int*); libnvvm.h ABI drifted");

// cudart_version_is_expected fails fast on a mismatch so a drifted pin or a
// wrong archive is reported with the actual value, not a silent pass.
bool cudart_version_is_expected()
{
  if (CUDART_VERSION != kExpectedCudartVersion)
  {
    std::fprintf(stderr,
                 "cuda_headers_smoke_test: CUDART_VERSION is %d, want %d\n",
                 CUDART_VERSION, kExpectedCudartVersion);
    return false;
  }
  return true;
}

} // namespace

int main()
{
  if (!cudart_version_is_expected())
  {
    return 1;
  }
  std::printf("cuda_headers_smoke_test: PASS (CUDART_VERSION %d)\n",
              CUDART_VERSION);
  return 0;
}
