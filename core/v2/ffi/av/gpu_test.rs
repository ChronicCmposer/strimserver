    use super::*;
    use std::sync::Mutex;

    struct FakeBackend {
        next_handle: Mutex<u64>,
        query: Mutex<GpuQuery>,
        elapsed: Mutex<Result<u64, i32>>,
        destroyed: Mutex<Vec<u64>>,
        record_ok: Mutex<bool>,
    }

    impl FakeBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                next_handle: Mutex::new(1),
                query: Mutex::new(GpuQuery::Complete),
                elapsed: Mutex::new(Ok(0)),
                destroyed: Mutex::new(Vec::new()),
                record_ok: Mutex::new(true),
            })
        }

        fn destroyed(&self) -> Vec<u64> {
            self.destroyed.lock().expect("lock").clone()
        }
    }

    impl GpuTimingBackend for FakeBackend {
        fn create(&self, _device_ref: *mut AVBufferRef) -> Option<u64> {
            let mut next = self.next_handle.lock().expect("lock");
            let handle = *next;
            *next += 1;
            Some(handle)
        }

        fn record(&self, _device_ref: *mut AVBufferRef, _event: u64) -> bool {
            *self.record_ok.lock().expect("lock")
        }

        fn query(&self, _event: u64) -> GpuQuery {
            *self.query.lock().expect("lock")
        }

        fn elapsed(&self, _start: u64, _end: u64) -> Result<u64, i32> {
            *self.elapsed.lock().expect("lock")
        }

        fn destroy(&self, event: u64) {
            self.destroyed.lock().expect("lock").push(event);
        }
    }

    #[test]
    fn drop_destroys_through_the_backend_exactly_once() {
        let backend = FakeBackend::new();
        let event = GpuEvent::create(backend.clone(), core::ptr::null_mut()).expect("create");
        let handle = event.handle();
        drop(event);
        assert_eq!(backend.destroyed(), vec![handle]);
    }

    #[test]
    fn failed_record_still_destroys_the_created_event() {
        let backend = FakeBackend::new();
        *backend.record_ok.lock().expect("lock") = false;
        let event = GpuEvent::create(backend.clone(), core::ptr::null_mut()).expect("create");
        let handle = event.handle();
        assert!(!event.record(core::ptr::null_mut()));
        // record_event rejects a null device before touching the backend; the
        // wrapper drop path is what this pins.
        drop(event);
        assert_eq!(backend.destroyed(), vec![handle]);
    }

    #[test]
    fn elapsed_requires_ready_events_and_preserves_backend_errors() {
        let backend = FakeBackend::new();
        let start = GpuEvent::create(backend.clone(), core::ptr::null_mut()).expect("start");
        let end = GpuEvent::create(backend.clone(), core::ptr::null_mut()).expect("end");

        *backend.query.lock().expect("lock") = GpuQuery::NotReady;
        assert_eq!(elapsed(&start, &end), None);

        *backend.query.lock().expect("lock") = GpuQuery::Complete;
        *backend.elapsed.lock().expect("lock") = Ok(4200);
        assert_eq!(elapsed(&start, &end), Some((0, 4200)));

        *backend.elapsed.lock().expect("lock") = Err(-7);
        assert_eq!(elapsed(&start, &end), None);
    }
