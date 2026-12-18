    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::ffi::av::gpu::{GpuEvent, GpuQuery, GpuTimingBackend};
    use crate::ffi::av::AVBufferRef;
    use crate::telemetry::{
        FrameTrace, StageSpan, MEDIA_VIDEO, SOURCE_LIVE, STAGE_ENCODE, STAGE_FILTER,
    };

    struct FakeEventState {
        query: GpuQuery,
        elapsed: Result<u64, i32>,
    }

    impl Default for FakeEventState {
        fn default() -> Self {
            Self {
                query: GpuQuery::Complete,
                elapsed: Ok(0),
            }
        }
    }

    struct FakeBackend {
        next_handle: Mutex<u64>,
        states: Mutex<HashMap<u64, FakeEventState>>,
        destroy_counts: Mutex<HashMap<u64, usize>>,
        query_calls: AtomicUsize,
        elapsed_calls: AtomicUsize,
        synchronize_calls: AtomicUsize,
    }

    impl FakeBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                next_handle: Mutex::new(1),
                states: Mutex::new(HashMap::new()),
                destroy_counts: Mutex::new(HashMap::new()),
                query_calls: AtomicUsize::new(0),
                elapsed_calls: AtomicUsize::new(0),
                synchronize_calls: AtomicUsize::new(0),
            })
        }

        fn set_query(&self, handle: u64, query: GpuQuery) {
            self.states
                .lock()
                .expect("lock")
                .entry(handle)
                .or_default()
                .query = query;
        }

        fn set_elapsed(&self, handle: u64, elapsed: Result<u64, i32>) {
            self.states
                .lock()
                .expect("lock")
                .entry(handle)
                .or_default()
                .elapsed = elapsed;
        }

        fn destroy_count(&self, handle: u64) -> usize {
            *self
                .destroy_counts
                .lock()
                .expect("lock")
                .get(&handle)
                .unwrap_or(&0)
        }

        fn all_destroyed_exactly_once(&self, handles: &[u64]) {
            for &handle in handles {
                assert_eq!(
                    self.destroy_count(handle),
                    1,
                    "event {handle} must be destroyed exactly once"
                );
            }
        }
    }

    impl GpuTimingBackend for FakeBackend {
        fn create(&self, _device_ref: *mut AVBufferRef) -> Option<u64> {
            let mut next = self.next_handle.lock().expect("lock");
            let handle = *next;
            *next += 1;
            self.states
                .lock()
                .expect("lock")
                .insert(handle, FakeEventState::default());
            Some(handle)
        }

        fn record(&self, _device_ref: *mut AVBufferRef, _event: u64) -> bool {
            true
        }

        fn query(&self, event: u64) -> GpuQuery {
            self.query_calls.fetch_add(1, Ordering::Relaxed);
            self.states
                .lock()
                .expect("lock")
                .get(&event)
                .map(|state| state.query)
                .unwrap_or(GpuQuery::Error(-1))
        }

        fn elapsed(&self, start: u64, _end: u64) -> Result<u64, i32> {
            self.elapsed_calls.fetch_add(1, Ordering::Relaxed);
            self.states
                .lock()
                .expect("lock")
                .get(&start)
                .map(|state| state.elapsed)
                .unwrap_or(Err(-1))
        }

        fn destroy(&self, event: u64) {
            *self
                .destroy_counts
                .lock()
                .expect("lock")
                .entry(event)
                .or_insert(0) += 1;
        }
    }

    struct PendingFixture {
        pending: PendingTrace,
        handles: Vec<u64>,
        filter_handles: Option<(u64, u64)>,
        encode_handles: Option<(u64, u64)>,
    }

    fn event(backend: &Arc<FakeBackend>) -> (GpuEvent, u64) {
        let event =
            GpuEvent::create(backend.clone(), std::ptr::null_mut()).expect("fake event");
        let handle = event.handle();
        (event, handle)
    }

    /// Build a pending trace with a filter and/or encode event pair. The
    /// trace's `pts_us` is the tag used to assert FIFO emission order.
    fn pending(
        backend: &Arc<FakeBackend>,
        tag: i64,
        with_filter: bool,
        with_encode: bool,
    ) -> PendingFixture {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.pts_us = tag;
        trace.stage_mut(STAGE_FILTER).mark(10, 20);
        trace.stage_mut(STAGE_ENCODE).mark(20, 30);
        let mut pending = PendingTrace::new(trace);
        let mut handles = Vec::new();
        let mut filter_handles = None;
        let mut encode_handles = None;
        if with_filter {
            let (start, start_handle) = event(backend);
            let (end, end_handle) = event(backend);
            handles.extend([start_handle, end_handle]);
            filter_handles = Some((start_handle, end_handle));
            pending.set_filter_gpu_start(Some(start));
            pending.set_filter_gpu_end(Some(end));
        }
        if with_encode {
            let (start, start_handle) = event(backend);
            let (end, end_handle) = event(backend);
            handles.extend([start_handle, end_handle]);
            encode_handles = Some((start_handle, end_handle));
            pending.set_encode_gpu_start(Some(start));
            pending.set_encode_gpu_end(Some(end));
        }
        PendingFixture {
            pending,
            handles,
            filter_handles,
            encode_handles,
        }
    }

    fn emit_all(queue: &mut GpuTimingQueue, now_ns: u64) -> Vec<FrameTrace> {
        let mut emitted = Vec::new();
        queue.poll(now_ns, &mut |trace| emitted.push(trace));
        emitted
    }

    fn has_gpu_fields(stage: &StageSpan) -> bool {
        stage.gpu_present != 0
    }

    #[test]
    fn all_ready_events_populate_numeric_fields_and_destroy_once() {
        let backend = FakeBackend::new();
        let fixture = pending(&backend, 1, true, true);
        let filter = fixture.filter_handles.expect("filter pair");
        let encode = fixture.encode_handles.expect("encode pair");
        backend.set_elapsed(filter.0, Ok(1_100));
        backend.set_elapsed(encode.0, Ok(2_200));
        let handles = fixture.handles.clone();

        let mut queue = GpuTimingQueue::new();
        queue.push(fixture.pending, 0, &mut |_| {});
        let emitted = emit_all(&mut queue, 10);
        assert_eq!(emitted.len(), 1);
        assert!(queue.is_empty());
        let trace = &emitted[0];
        assert_eq!(trace.stages[STAGE_FILTER].gpu_enter_ns, 0);
        assert_eq!(trace.stages[STAGE_FILTER].gpu_exit_ns, 1_100);
        assert!(has_gpu_fields(&trace.stages[STAGE_FILTER]));
        assert_eq!(trace.stages[STAGE_ENCODE].gpu_enter_ns, 0);
        assert_eq!(trace.stages[STAGE_ENCODE].gpu_exit_ns, 2_200);
        assert!(has_gpu_fields(&trace.stages[STAGE_ENCODE]));
        backend.all_destroyed_exactly_once(&handles);
        assert_eq!(backend.synchronize_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn not_ready_head_keeps_fifo_order_and_blocks_later_entries() {
        let backend = FakeBackend::new();
        let first = pending(&backend, 1, true, false);
        let second = pending(&backend, 2, true, false);
        let first_pair = first.filter_handles.expect("first pair");
        backend.set_query(first_pair.0, GpuQuery::NotReady);
        backend.set_elapsed(first_pair.0, Ok(500));
        backend.set_elapsed(second.filter_handles.expect("second pair").0, Ok(600));
        let handles = [first.handles.clone(), second.handles.clone()].concat();

        let mut queue = GpuTimingQueue::new();
        queue.push(first.pending, 0, &mut |_| {});
        queue.push(second.pending, 0, &mut |_| {});

        let emitted = emit_all(&mut queue, 10);
        assert!(emitted.is_empty(), "not-ready head must block later entries");
        assert_eq!(queue.len(), 2);

        backend.set_query(first_pair.0, GpuQuery::Complete);
        let emitted = emit_all(&mut queue, 20);
        let tags: Vec<i64> = emitted.iter().map(|trace| trace.pts_us).collect();
        assert_eq!(tags, vec![1, 2]);
        assert_eq!(emitted[0].stages[STAGE_FILTER].gpu_exit_ns, 500);
        assert_eq!(emitted[1].stages[STAGE_FILTER].gpu_exit_ns, 600);
        backend.all_destroyed_exactly_once(&handles);
    }

    #[test]
    fn timeout_emits_without_gpu_fields_and_destroys_once() {
        let backend = FakeBackend::new();
        let fixture = pending(&backend, 1, true, true);
        let filter_pair = fixture.filter_handles.expect("filter pair");
        let encode_pair = fixture.encode_handles.expect("encode pair");
        backend.set_query(encode_pair.1, GpuQuery::NotReady);
        backend.set_elapsed(filter_pair.0, Ok(999));
        let handles = fixture.handles.clone();

        let mut queue = GpuTimingQueue::with_limits(64, 1_000);
        queue.push(fixture.pending, 100, &mut |_| {});
        assert!(emit_all(&mut queue, 1_099).is_empty());

        let emitted = emit_all(&mut queue, 1_100);
        assert_eq!(emitted.len(), 1);
        let trace = &emitted[0];
        assert!(!has_gpu_fields(&trace.stages[STAGE_FILTER]));
        assert!(!has_gpu_fields(&trace.stages[STAGE_ENCODE]));
        assert_eq!(trace.stages[STAGE_FILTER].gpu_exit_ns, 0);
        assert_eq!(trace.stages[STAGE_ENCODE].gpu_exit_ns, 0);
        backend.all_destroyed_exactly_once(&handles);
    }

    #[test]
    fn capacity_overflow_emits_oldest_without_gpu_fields() {
        let backend = FakeBackend::new();
        let first = pending(&backend, 1, true, false);
        let second = pending(&backend, 2, true, false);
        let third = pending(&backend, 3, true, false);
        backend.set_elapsed(first.filter_handles.expect("first pair").0, Ok(111));
        let first_handles = first.handles.clone();
        let remaining_handles = [second.handles.clone(), third.handles.clone()].concat();

        let mut queue = GpuTimingQueue::with_limits(2, 1_000_000);
        let mut emitted = Vec::new();
        queue.push(first.pending, 0, &mut |trace| emitted.push(trace));
        queue.push(second.pending, 0, &mut |trace| emitted.push(trace));
        assert!(emitted.is_empty());
        queue.push(third.pending, 0, &mut |trace| emitted.push(trace));

        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].pts_us, 1);
        assert!(!has_gpu_fields(&emitted[0].stages[STAGE_FILTER]));
        assert!(!has_gpu_fields(&emitted[0].stages[STAGE_ENCODE]));
        assert_eq!(queue.len(), 2);
        backend.all_destroyed_exactly_once(&first_handles);
        for &handle in &remaining_handles {
            assert_eq!(backend.destroy_count(handle), 0);
        }

        queue.force_flush(&mut |trace| emitted.push(trace));
        let tags: Vec<i64> = emitted.iter().map(|trace| trace.pts_us).collect();
        assert_eq!(tags, vec![1, 2, 3]);
        backend.all_destroyed_exactly_once(&remaining_handles);
    }

    #[test]
    fn query_error_emits_without_gpu_fields_and_destroys_once() {
        let backend = FakeBackend::new();
        let fixture = pending(&backend, 1, true, true);
        let filter_pair = fixture.filter_handles.expect("filter pair");
        let encode_pair = fixture.encode_handles.expect("encode pair");
        backend.set_elapsed(filter_pair.0, Ok(700));
        backend.set_query(encode_pair.0, GpuQuery::Error(-5));
        let handles = fixture.handles.clone();

        let mut queue = GpuTimingQueue::new();
        queue.push(fixture.pending, 0, &mut |_| {});
        let emitted = emit_all(&mut queue, 10);
        assert_eq!(emitted.len(), 1);
        assert!(!has_gpu_fields(&emitted[0].stages[STAGE_FILTER]));
        assert!(!has_gpu_fields(&emitted[0].stages[STAGE_ENCODE]));
        assert_eq!(emitted[0].stages[STAGE_FILTER].gpu_exit_ns, 0);
        backend.all_destroyed_exactly_once(&handles);
    }

    #[test]
    fn elapsed_error_emits_without_gpu_fields_and_destroys_once() {
        let backend = FakeBackend::new();
        let fixture = pending(&backend, 1, true, true);
        let filter_pair = fixture.filter_handles.expect("filter pair");
        backend.set_elapsed(filter_pair.0, Err(-6));
        let handles = fixture.handles.clone();

        let mut queue = GpuTimingQueue::new();
        queue.push(fixture.pending, 0, &mut |_| {});
        let emitted = emit_all(&mut queue, 10);
        assert_eq!(emitted.len(), 1);
        assert!(!has_gpu_fields(&emitted[0].stages[STAGE_FILTER]));
        assert!(!has_gpu_fields(&emitted[0].stages[STAGE_ENCODE]));
        backend.all_destroyed_exactly_once(&handles);
    }

    #[test]
    fn force_flush_emits_all_fifo_with_available_timings_then_without() {
        let backend = FakeBackend::new();
        let first = pending(&backend, 1, true, false);
        let second = pending(&backend, 2, true, false);
        let first_pair = first.filter_handles.expect("first pair");
        let second_pair = second.filter_handles.expect("second pair");
        backend.set_elapsed(first_pair.0, Ok(1_234));
        backend.set_query(second_pair.0, GpuQuery::NotReady);
        backend.set_elapsed(second_pair.0, Ok(4_321));
        let handles = [first.handles.clone(), second.handles.clone()].concat();

        let mut queue = GpuTimingQueue::new();
        queue.push(first.pending, 0, &mut |_| {});
        queue.push(second.pending, 0, &mut |_| {});

        let mut emitted = Vec::new();
        queue.force_flush(&mut |trace| emitted.push(trace));
        assert!(queue.is_empty());
        let tags: Vec<i64> = emitted.iter().map(|trace| trace.pts_us).collect();
        assert_eq!(tags, vec![1, 2]);
        assert_eq!(emitted[0].stages[STAGE_FILTER].gpu_exit_ns, 1_234);
        assert!(has_gpu_fields(&emitted[0].stages[STAGE_FILTER]));
        assert!(!has_gpu_fields(&emitted[1].stages[STAGE_FILTER]));
        assert_eq!(emitted[1].stages[STAGE_FILTER].gpu_exit_ns, 0);
        backend.all_destroyed_exactly_once(&handles);
    }

    #[test]
    fn telemetry_disconnected_drop_still_destroys_events_once() {
        let backend = FakeBackend::new();
        let ready = pending(&backend, 1, true, true);
        let pending_head = pending(&backend, 2, true, true);
        let pending_pair = pending_head.filter_handles.expect("pending pair");
        backend.set_query(pending_pair.0, GpuQuery::NotReady);
        let handles = [ready.handles.clone(), pending_head.handles.clone()].concat();

        let mut queue = GpuTimingQueue::new();
        queue.push(ready.pending, 0, &mut |_| {});
        queue.push(pending_head.pending, 0, &mut |_| {});

        // A disconnected telemetry sink drops every trace it receives.
        let mut dropped = 0usize;
        queue.poll(10, &mut |_trace| dropped += 1);
        queue.force_flush(&mut |_trace| dropped += 1);
        assert_eq!(dropped, 2);
        assert!(queue.is_empty());
        backend.all_destroyed_exactly_once(&handles);
    }

    #[test]
    fn dropping_queue_with_pending_entries_destroys_events_once() {
        let backend = FakeBackend::new();
        let fixture = pending(&backend, 1, true, true);
        let handles = fixture.handles.clone();
        {
            let mut queue = GpuTimingQueue::new();
            queue.push(fixture.pending, 0, &mut |_| {});
            assert_eq!(queue.len(), 1);
        }
        backend.all_destroyed_exactly_once(&handles);
    }
