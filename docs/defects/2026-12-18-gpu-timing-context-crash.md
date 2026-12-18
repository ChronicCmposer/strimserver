# Phase 01 defect log — GPU event context ownership and C-shim test seam

Date: 2026-12-18
Scope: `core/v2/ffi/gpu_timing.h`, `core/v2/ffi/av/gpu_timing.c`,
`core/v2/ffi/av/gpu.rs`, `core/v2/BUILD.bazel`, and the new
`core/v2/ffi/av/gpu_timing_test.c`.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| GT01-D1 | High | concurrency/crash | fixed | `/tmp/strimlogs-074701/bundle.log:86-88` (`SIGSEGV` in `cuEventQuery` on `telemetry-writer`); `core/v2/ffi/av/gpu_timing.c:126-157` previously called `cuEventQuery`/`cuEventElapsedTime`/`cuEventDestroy` without pushing the owning CUDA context, and event handles were raw `CUevent` values without a device-context reference. | Event handles did not own their CUDA context, so cross-thread query/elapsed/destroy ran with no current context. | Each handle now owns a cloned `AVBufferRef` and every event driver call is bracketed by context push/pop from the handle. Verified with fake-driver tests. |
| GT01-D2 | Low | resource-lifetime | fixed | `core/v2/ffi/av/gpu_timing.c` previously called `pop_ctx()` unconditionally after a driver call even when `push_ctx()` skipped pushing (`cuda_ctx`/symbol absent), and `strim_gpu_event_create` did not clone or release a device reference on a failed driver create. | Unbalanced context pop on skipped push; no owned device reference lifetime across event creation/destruction. | `create` clones the device ref before driver create and unrefs/frees on every error path; push failure fails closed; pop runs only after a successful push. Repeated destroy is a safe no-op. |
| GT01-D3 | Info | test-gap | fixed | `core/v2/BUILD.bazel` had no fake-driver C-shim test for `gpu_timing.c`. | No deterministic coverage proved push/pop balance, clone/unref lifetime, or exactly-once destroy without a GPU. | Added `//core/v2:gpu_timing_test` with a compile-time-only injectable driver table; passes locally. |

## Review scope and verification evidence

- `bazel test //core/v2:gpu_timing_test --test_output=all` — passes
  (`gpu_timing_test: ok`).
- `bazel test //core/v2:av_shim_test --test_output=errors` — passes.
- `git diff --check` — clean.
- Pre-existing dirty `tools/bazel/musl_tool_transition.bzl` left untouched.

## Phase 02 review — numeric trace fields, RAII events, pending ownership

Date: 2026-12-18
Scope: `core/v2/src/telemetry.rs`, `core/v2/src/runtime.rs`,
`core/v2/src/runtime/media_run.rs`, `core/v2/src/runtime_test.rs`,
`core/v2/ffi/av/gpu.rs`, and `core/v2/ffi/av/hw.rs`.

No defects found. Checked that `FrameTrace`/`StageSpan` remain Copy and hold
only numeric GPU fields, that every pending encode trace owns its unresolved
events through `PendingTrace` (drop/overwrite/overflow/flush/error paths destroy
exactly once), that `filter_gpu_start` is single-owner via `Option::take`, and
that the telemetry writer has no GPU callback or raw event destruction.

## Phase 03 review — GPU backend abstraction and deferred timing queue

Date: 2026-12-18
Scope: `core/v2/ffi/av/gpu.rs`,
`core/v2/src/media/gpu_timing_queue.rs`, `core/v2/src/media/mod.rs`,
`core/v2/src/telemetry.rs`, `core/v2/src/runtime.rs`, and
`core/v2/src/runtime_test.rs`.

No defects found. Checked that the backend trait has no synchronize operation
and production calls remain on the media-thread abstraction, that queue bounds
(capacity 64, max age 1s), FIFO head-only emission, query/elapsed error
handling, timeout/overflow emission without GPU fields, and force-flush are
covered by fake-backend tests, that every removal path (including queue drop
and a discarding telemetry sink) destroys each event exactly once, and that no
runtime poll/flush wiring or telemetry schema changes were introduced.

## Phase 04 review — media-loop queue wiring and writer CUDA removal

Date: 2026-12-18
Scope: `core/v2/src/runtime.rs`,
`core/v2/src/runtime/media_run.rs`, `core/v2/src/runtime_test.rs`, and
`core/v2/src/telemetry.rs`.

No defects found. Checked that unresolved-GPU traces enter the media-thread
`GpuTimingQueue` at every emission/flush boundary while event-free traces go
directly to `telemetry.record`, that poll points (`MediaLoop::run` start and
post-dispatch) and force-flush points (`reset_epoch`, `begin_source_epoch`,
`begin_media_run`, `MediaLoop::finish`) preserve FIFO order and destroy each
event exactly once on success and error teardown, that numeric GPU fields still
serialize unchanged in `write_json`, and that the telemetry writer path has no
GPU callback, `try_elapsed`/`destroy_stage_events`, or writer-side event
destruction (the unused `gpu::available()` startup read was removed).

## Phase 05 review — run_writer decomposed into WriterState

Date: 2026-12-18
Scope: `core/v2/src/telemetry.rs`.

No defects found. Checked that `WriterState` holds only writer loop state and
focused methods (`handle_trace`, `write_summary_if_due`, `rotate_if_due`,
`drain_on_shutdown`, `finish`) with `run_writer` reduced to a short orchestrator,
that trace ordering/serialization, summary cadence/content, rotation and
compressor handoff, queue-depth counters, shutdown drain, summary-log sync, and
open/write error behavior are preserved, and that the writer path contains no
GPU/CUDA calls or event ownership.

## Phase 06 review — full local verification sweep

Date: 2026-12-18
Scope: full working-tree diff for phases 01–05 (`core/v2/BUILD.bazel`,
`core/v2/ffi/av/gpu.rs`, `core/v2/ffi/av/gpu_timing.c`,
`core/v2/ffi/av/gpu_timing_test.c`, `core/v2/ffi/av/hw.rs`,
`core/v2/ffi/gpu_timing.h`, `core/v2/src/media/mod.rs`,
`core/v2/src/media/gpu_timing_queue.rs`, `core/v2/src/runtime.rs`,
`core/v2/src/runtime/media_run.rs`, `core/v2/src/runtime_test.rs`,
`core/v2/src/telemetry.rs`).

No defects found. Checked that the full diff contains only the planned fix
files, that the new `gpu_timing_test.c` and `gpu_timing_queue.rs` are the only
untracked source files, that the pre-existing dirty
`tools/bazel/musl_tool_transition.bzl` is untouched, and that the writer path
(`WriterState` / `run_writer`) has no CUDA/libcuda or event ownership
references (remaining `gpu::` references in `telemetry.rs` belong to
`PendingTrace` resolution on the media-thread path).

### Verification evidence

- `bazel test //core/v2:gpu_timing_test --test_output=errors` — PASS (exit 0).
- `bazel test //core/v2:av_shim_test --test_output=errors` — PASS (exit 0).
- `bazel test //core/v2:v2_lib_test --test_output=errors` — PASS (exit 0).
- `bazel test //core/v2:strimserver_main_test --//core/v2:software_build=true --test_output=errors` — PASS (exit 0).
- `bazel test //core/v2:all --//core/v2:software_build=true --local_test_jobs=1 --test_output=errors` — PASS, 30/30 tests, exit 0.
- `git diff --check` — clean (exit 0).
- Writer-path CUDA grep: no `cuda`/`libcuda`/`cuEvent`/`cuCtx` references in `run_writer`/`WriterState`.

### Hardware-only verification gap

This host has no GPU/CUDA driver. Real CUDA device-context and driver event
behavior (context push/pop, event create/record/query/elapsed/destroy) is
verified only through the C-shim fake-driver seam in
`//core/v2:gpu_timing_test` plus code inspection; no hardware/CUDA runtime
verification was performed or claimed.

## Phase 07 — final code review, defect classification, and final defect log

Date: 2026-12-18
Scope: full working-tree diff for phases 01–06:
`core/v2/BUILD.bazel`, `core/v2/ffi/av/gpu.rs`,
`core/v2/ffi/av/gpu_timing.c`, `core/v2/ffi/av/gpu_timing_test.c`,
`core/v2/ffi/av/hw.rs`, `core/v2/ffi/gpu_timing.h`,
`core/v2/src/media/mod.rs`, `core/v2/src/media/gpu_timing_queue.rs`,
`core/v2/src/runtime.rs`, `core/v2/src/runtime/media_run.rs`,
`core/v2/src/runtime_test.rs`, `core/v2/src/telemetry.rs`.

Review performed by the same agent (no separate read-only review sub-agent was
used in this stage). Layers checked: correctness, security/data-safety,
performance/resource lifetime, and style/maintainability. No source changes
were required in this stage.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| GT07-D1 | High | concurrency/crash (original incident) | fixed | `/tmp/strimlogs-074701/bundle.log:86-88` (`SIGSEGV` in `cuEventQuery` on `telemetry-writer`); historical `core/v2/ffi/av/gpu_timing.c:126-157` called `cuEventQuery`/`cuEventElapsedTime`/`cuEventDestroy` without pushing the owning CUDA context; raw `CUevent` handles had no context reference. | Original crash: `telemetry-writer` resolved/destroyed GPU events on a thread with no current CUDA context, and events did not own their device context. | Fixed across phases 01–05: each event handle owns a cloned `AVBufferRef` and every driver call is bracketed by context push/pop; writer no longer touches GPU events; resolution moved to the media-thread queue. Tests: `//core/v2:gpu_timing_test`, `//core/v2:v2_lib_test` (queue/writer tests), and `//core/v2:all` software build all pass. |
| GT07-D2 | High | context/ownership | fixed | `core/v2/ffi/av/gpu_timing.c:120-337`; `core/v2/ffi/av/gpu_timing_test.c:227-356`; no `cuEventSynchronize` call remains. | Missing context push/pop on `query`/`elapsed`/`destroy`; any missing symbol or skipped push could leave the context stack unbalanced or run the driver without a current context. | `push_context` fails closed; `pop_context` runs only after a successful push; all four event APIs push/pop the handle's owning context; event handles are refcounted and unlinked before exactly-once destroy. Verified by fake-driver bracket tests. |
| GT07-D3 | High | error-path lifetime | fixed | `core/v2/ffi/av/gpu.rs:149-159`; `core/v2/ffi/av/gpu_timing_test.c:392-460`; old `record_event` called `strim_gpu_event_destroy` directly after a failed record without a pushed context. | `record_event` failure destroyed the freshly created event through the old context-less destroy path (crash risk and unbalanced lifetime). | `GpuEvent` is constructed before recording so a failed `record` follows the same `Drop` path, which destroys through the context-owning shim exactly once. Covered by `failed_record_still_destroys_the_created_event` and create error-path tests. |
| GT07-D4 | High | resource-lifetime/leak | fixed | Historical `StageSpan` stored raw `gpu_start_event`/`gpu_end_event` in a `Copy` trace; old destroy only ran in the writer after a successful JSON write. Paths dropping/overwriting a trace (pace stop, encode/filter/decoder error, pending overwrite/duplicate PTS, shutdown drain write failure, telemetry disconnect) leaked raw event handles. | Dropped or overwritten trace events were not destroyed exactly once; some paths could destroy from the writer without a context. | `PendingTrace` owns four non-`Copy` `GpuEvent` values; `FrameTrace` holds only numeric fields. Every consume path (`finish`, `finish_resolved`, `finish_without_gpu`, drop) destroys owned events exactly once; shutdown drain writes numeric traces only. Tests pin drop/destroy counts. |
| GT07-D5 | High | ownership/double-free | fixed | Historical `core/v2/src/runtime/media_run.rs` passed `filter_gpu_start: Option<u64>` by value to each pulled filtered frame; new code uses `&mut Option<GpuEvent>` with `take()` (`media_run.rs:486, 523, 644`) and drops leftover starts. | The same raw `filter_gpu_start` handle could be copied into multiple traces from one input frame, risking double destroy or use-after-free. | `filter_gpu_start` is now single-owner: `take()` transfers it to the first consumed frame; `StopBeforeSubmit` drops it explicitly; unclaimed starts drop at loop end. `gpu_timing_queue`/runtime tests exercise one-to-one and FIFO behavior. |
| GT07-D6 | High | queue/overflow/disconnect | fixed | `core/v2/src/media/gpu_timing_queue.rs:59-123`, tests `capacity_overflow_emits_oldest_without_gpu_fields`, `telemetry_disconnected_drop_still_destroys_events_once`, `dropping_queue_with_pending_entries_destroys_events_once`; `runtime.rs:615-638` duplicate-PTS insert drops replaced `PendingTrace`. | Overflow/overwrite/disconnect cleanup needed to guarantee no leaked or double-destroyed events and to keep FIFO head-only emission without synchronization. | Queue bounds (capacity 64, max age 1s), overflow emission of the oldest without GPU fields, error/timeout emission, force-flush, duplicate-PTS replacement, and dropped/disconnected sinks all destroy owned events exactly once; all covered by fake-backend tests. |
| GT07-D7 | High | writer coupling/reviewability | fixed | `core/v2/src/telemetry.rs:927-1097` (`WriterState`/`run_writer`); writer-path grep finds no CUDA/`cuEvent`/`libcuda`/`try_elapsed`/`destroy_stage_events`; `WriterState` tests write numeric GPU fields and publish traces. | The writer thread previously coupled to GPU timing (query/elapsed/destroy) and was a large monolithic function, making the crash path hard to isolate and review. | Writer now consumes only `FrameTrace` numeric fields; `WriterState` isolates trace writing, summary, rotation, drain, and finish; behavior/order/schema preserved and covered by writer tests. |
| GT07-D8 | Low | schema/semantics | fixed (confirmed) | `core/v2/src/telemetry.rs:185-190, 394-418`; tests `trace_json_emits_numeric_gpu_timing_only_when_present`, `writer_writes_numeric_gpu_fields_and_publishes_the_trace`, queue tests asserting `gpu_enter_ns == 0`. | `gpu_enter_ns` is always `0` (elapsed-only contract) and `gpu_exit_ns` carries elapsed nanoseconds; JSON must emit these fields only when timings are present and keep `schema_version` and field names/order unchanged. | `gpu_present` gates emission; numeric fields are written after media-thread resolution; `schema_version` remains 1 and JSON shape is unchanged. Verified by unit and writer tests. |
| GT07-D9 | Info | test-gap (hardware) | open (accepted) | This host has no GPU/CUDA driver; only `//core/v2:gpu_timing_test` fake-driver seam and code inspection exercise context push/pop and driver event calls. | Hardware-only verification gap: real CUDA context/event behavior on a GPU host is not exercised locally. | Accepted and explicitly documented; requires a GPU/CUDA host for hardware verification. No hardware verification is claimed. |

No additional defects found in the Phase 07 review beyond the recorded set above.
Checked: context ownership and exactly-once `GpuEvent` RAII across drop, early
return, overwrite, overflow, cancel, error, disconnect, and teardown paths;
C-shim push/pop balance, refcount lifetime, and concurrent acquire/destroy;
absence of CUDA/libcuda calls in `telemetry-writer` and absence of
`cuEventSynchronize` calls; queue bounds, FIFO head-only poll, expiry, and
force-flush semantics; telemetry JSON schema/field preservation; writer refactor
behavior preservation; `filter_gpu_start` single ownership; and isolation of the
preexisting dirty `tools/bazel/musl_tool_transition.bzl`.

### Phase 07 verification evidence

- `bazel test //core/v2:gpu_timing_test //core/v2:av_shim_test //core/v2:v2_lib_test --test_output=errors` — PASS, 3/3 tests pass (exit 0).
- `bazel test //core/v2:strimserver_main_test --//core/v2:software_build=true --test_output=errors` — PASS, 1/1 test passes (exit 0).
- `bazel test //core/v2:all --//core/v2:software_build=true --local_test_jobs=1 --test_output=errors` — PASS, 30/30 tests pass (exit 0).
- `git diff --check` — clean (exit 0).
- Writer-path CUDA grep: no `cuda`/`libcuda`/`cuEvent`/`cuCtx` references in `run_writer`/`WriterState`; remaining `gpu::` references in `telemetry.rs` are `PendingTrace` media-thread ownership/resolution only.
- Preexisting dirty `tools/bazel/musl_tool_transition.bzl` preserved untouched; no commit, tag, or push performed.
