/*
 * controller_test.c — state-machine regression suite (C port of
 * core/controller/controller_test.go, plus the inflight-timeout retry, the
 * queue/submit surface, and the two M1 concurrency regressions: shutdown
 * ordering (Close suppresses reconcile fires before WaitForOps) and the
 * generation-stamped clear-inflight (a failed op can never unblock a newer
 * retry into a third, concurrent op).
 *
 * The Go oracle drives the unexported handlers directly on a single
 * goroutine; this suite does the same through the public handle_* functions
 * (controller.h exposes them for exactly this reason). Reconcile fires ops on
 * the worker pool, so the recording op signals a condvar and the tests wait
 * on it — the C analogue of the Go tests' `fired` channel + awaitFire.
 *
 * These tests become the Wave-3 regression suite; keep them clean.
 *
 * License: project code (see LICENSE). No GPL.
 */

#include <errno.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "controller.h"

static int g_failures = 0;

#define CHECK(cond)                                                       \
    do {                                                                  \
        if (!(cond)) {                                                    \
            fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
            g_failures++;                                                 \
        }                                                                 \
    } while (0)

/* run_thread is defined with the listener/submit tests below; the M1
 * queue-driver tests use it earlier. */
static void *run_thread(void *arg);

/* testInFlightTimeout is generous on purpose (Go: time.Minute). */
#define TEST_INFLIGHT_TIMEOUT_MS (60 * 1000)

/* -------------------------------------------------------------------------
 * Fake clock
 * ------------------------------------------------------------------------- */

static int64_t g_now_ms = 0;

static int64_t fake_now_ms(void) {
    return g_now_ms;
}

/* -------------------------------------------------------------------------
 * Recording op — increments calls and signals `cond` each invocation
 * (Go: recordingOp + the `fired` channel).
 * ------------------------------------------------------------------------- */

typedef struct recording_op {
    int calls;
    pthread_mutex_t lock;
    pthread_cond_t  cond;
} recording_op;

static void recording_op_init(recording_op *r) {
    r->calls = 0;
    pthread_mutex_init(&r->lock, NULL);
    pthread_cond_init(&r->cond, NULL);
}

static void recording_op_destroy(recording_op *r) {
    pthread_mutex_destroy(&r->lock);
    pthread_cond_destroy(&r->cond);
}

static int recording_op_fn(void *ctx, int64_t timeout_ms,
                           const strim_stage_op_cancel *cancel) {
    recording_op *r = ctx;
    (void)timeout_ms;
    (void)cancel;
    pthread_mutex_lock(&r->lock);
    r->calls++;
    pthread_cond_broadcast(&r->cond);
    pthread_mutex_unlock(&r->lock);
    return 0;
}

static int recording_op_calls(recording_op *r) {
    int n;
    pthread_mutex_lock(&r->lock);
    n = r->calls;
    pthread_mutex_unlock(&r->lock);
    return n;
}

/* awaitFire: block until the op has run at least once (Go: awaitFire). */
static void await_fire(recording_op *r) {
    pthread_mutex_lock(&r->lock);
    while (r->calls < 1) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&r->cond, &r->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&r->lock);
            fprintf(stderr,
                    "FAIL: expected an op to run during reconcile, but none "
                    "did within 1s\n");
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&r->lock);
}

/* awaitCalls: block until the op has run at least `want` times. */
static void await_calls(recording_op *r, int want) {
    pthread_mutex_lock(&r->lock);
    while (r->calls < want) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&r->cond, &r->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&r->lock);
            fprintf(stderr, "FAIL: expected %d op runs, saw only %d\n",
                    want, r->calls);
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&r->lock);
}

/* Teardown recording op — the synchronous stop op the Teardown path fires
 * (controller.go:331-348). Unlike the reconcile-fired ops above it runs on
 * the ACTION-QUEUE thread, and the public strim_controller_teardown blocks
 * until it has completed, so the tests read the counters only after teardown
 * returns (no await needed). It records invocations plus whether the
 * Teardown path passed a NULL cancel handle — the WithoutCancel contract the
 * header pins down ("Teardown runs with NO cancellation"). */
typedef struct teardown_op {
    int calls;
    int cancel_was_null;
    pthread_mutex_t lock;
} teardown_op;

static void teardown_op_init(teardown_op *t) {
    memset(t, 0, sizeof *t);
    pthread_mutex_init(&t->lock, NULL);
}

static void teardown_op_destroy(teardown_op *t) {
    pthread_mutex_destroy(&t->lock);
}

static int teardown_op_fn(void *ctx, int64_t timeout_ms,
                          const strim_stage_op_cancel *cancel) {
    teardown_op *t = ctx;
    (void)timeout_ms;
    pthread_mutex_lock(&t->lock);
    t->calls++;
    t->cancel_was_null = (cancel == NULL);
    pthread_mutex_unlock(&t->lock);
    return 0;
}

static int teardown_op_calls(teardown_op *t) {
    int n;
    pthread_mutex_lock(&t->lock);
    n = t->calls;
    pthread_mutex_unlock(&t->lock);
    return n;
}

static int teardown_op_cancel_was_null(teardown_op *t) {
    int was_null;
    pthread_mutex_lock(&t->lock);
    was_null = t->cancel_was_null;
    pthread_mutex_unlock(&t->lock);
    return was_null;
}

/* -------------------------------------------------------------------------
 * Blocking listener — parks the action-queue thread at a deterministic
 * point. submit_add_listener invokes the listener on the queue thread, so a
 * listener that blocks (until the test releases it) holds the queue thread
 * exactly where the M1 shutdown/clear regressions need it: a queued action
 * cannot be drained until the test says so. The queue thread holds no locks
 * while inside the listener, so the test may safely call the direct handlers
 * (the suite's normal style) while it is parked. Only the FIRST invocation
 * blocks; later invocations return immediately.
 * ------------------------------------------------------------------------- */

typedef struct blocking_listener {
    pthread_mutex_t lock;
    pthread_cond_t  cond;
    int entered;   /* the listener is running on the queue thread */
    int release;   /* 1 = the listener may return */
    int calls;     /* invocations seen (only the first blocks) */
} blocking_listener;

static void blocking_listener_init(blocking_listener *b) {
    memset(b, 0, sizeof *b);
    pthread_mutex_init(&b->lock, NULL);
    pthread_cond_init(&b->cond, NULL);
}

static void blocking_listener_destroy(blocking_listener *b) {
    pthread_mutex_destroy(&b->lock);
    pthread_cond_destroy(&b->cond);
}

static void blocking_listener_fn(const strim_controller_status *status,
                                 void *userdata) {
    blocking_listener *b = userdata;
    (void)status;
    pthread_mutex_lock(&b->lock);
    b->calls++;
    if (b->calls == 1) {
        b->entered = 1;
        pthread_cond_broadcast(&b->cond);
        while (!b->release) {
            pthread_cond_wait(&b->cond, &b->lock);
        }
    }
    pthread_mutex_unlock(&b->lock);
}

static void await_listener_entered(blocking_listener *b) {
    pthread_mutex_lock(&b->lock);
    while (!b->entered) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&b->cond, &b->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&b->lock);
            fprintf(stderr,
                    "FAIL: the blocking listener never ran on the queue "
                    "thread\n");
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&b->lock);
}

static void release_listener(blocking_listener *b) {
    pthread_mutex_lock(&b->lock);
    b->release = 1;
    pthread_cond_broadcast(&b->cond);
    pthread_mutex_unlock(&b->lock);
}

typedef struct add_listener_arg {
    strim_controller  *c;
    blocking_listener *bl;
    int result; /* the submit result, written by add_listener_thread */
} add_listener_arg;

/* Registers the blocking listener. The submit blocks until the listener
 * returns (the queue thread parks inside it), so this must run on its own
 * thread. */
static void *add_listener_thread(void *arg) {
    add_listener_arg *a = arg;
    a->result = strim_controller_submit_add_listener(a->c,
                                                     blocking_listener_fn,
                                                     a->bl);
    return NULL;
}

/* -------------------------------------------------------------------------
 * WaitForOps observer — runs wait_for_ops on a helper thread so the test can
 * assert that it is still blocked while an op is genuinely running, and that
 * it returns once the op finishes.
 * ------------------------------------------------------------------------- */

typedef struct wait_ops_arg {
    strim_controller *c;
    int returned; /* 1 = wait_for_ops has returned */
    pthread_mutex_t lock;
    pthread_cond_t  cond;
} wait_ops_arg;

static void wait_ops_arg_init(wait_ops_arg *a, strim_controller *c) {
    a->c = c;
    a->returned = 0;
    pthread_mutex_init(&a->lock, NULL);
    pthread_cond_init(&a->cond, NULL);
}

static void wait_ops_arg_destroy(wait_ops_arg *a) {
    pthread_mutex_destroy(&a->lock);
    pthread_cond_destroy(&a->cond);
}

static void *wait_ops_thread(void *arg) {
    wait_ops_arg *a = arg;
    strim_controller_wait_for_ops(a->c);
    pthread_mutex_lock(&a->lock);
    a->returned = 1;
    pthread_cond_broadcast(&a->cond);
    pthread_mutex_unlock(&a->lock);
    return NULL;
}

/* Assert WaitForOps has NOT returned within 150ms — the shutdown-ordering
 * contract: while an op is genuinely running, WaitForOps must remain
 * blocked. */
static void await_wait_ops_still_pending(wait_ops_arg *a) {
    pthread_mutex_lock(&a->lock);
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 150 * 1000 * 1000;
    if (ts.tv_nsec >= 1000000000) {
        ts.tv_sec++;
        ts.tv_nsec -= 1000000000;
    }
    pthread_cond_timedwait(&a->cond, &a->lock, &ts);
    int returned = a->returned;
    pthread_mutex_unlock(&a->lock);
    if (returned) {
        fprintf(stderr,
                "FAIL: WaitForOps returned while an op was still running "
                "(shutdown ordering violated)\n");
        g_failures++;
    }
}

static void await_wait_ops_returned(wait_ops_arg *a) {
    pthread_mutex_lock(&a->lock);
    while (!a->returned) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&a->cond, &a->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&a->lock);
            fprintf(stderr,
                    "FAIL: WaitForOps did not return after the op finished\n");
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&a->lock);
}

/* -------------------------------------------------------------------------
 * Test controller construction (mirrors newTestController + main.go wiring)
 * ------------------------------------------------------------------------- */

typedef struct test_setup {
    strim_controller_config cfg;
    strim_route path_routes[4];
    strim_route control_routes[4];
} test_setup;

static void base_setup(test_setup *s) {
    memset(s, 0, sizeof *s);
    for (size_t i = 0; i < STRIM_PATH_NAME_COUNT; i++) {
        s->cfg.initial_paths[i] = STRIM_PATH_UNKNOWN;
    }
    for (size_t i = 0; i < STRIM_STAGE_NAME_COUNT; i++) {
        s->cfg.stages[i].name = (strim_stage_name)i;
        s->cfg.stages[i].status.desired = STRIM_STAGE_STOPPED;
        s->cfg.stages[i].status.actual = STRIM_STAGE_STOPPED;
    }
    /* Every route slot starts as the end sentinel so unset tables count 0. */
    for (size_t i = 0; i < sizeof(s->path_routes) / sizeof(s->path_routes[0]); i++) {
        s->path_routes[i] = (strim_route){ .kind = 0xFFFF };
        s->control_routes[i] = (strim_route){ .kind = 0xFFFF };
    }
    s->cfg.now_ms = fake_now_ms;
    s->cfg.inflight_timeout_ms = TEST_INFLIGHT_TIMEOUT_MS;
    s->cfg.actions_buffer_size = 16;
    s->cfg.path_routes = s->path_routes;
    s->cfg.control_routes = s->control_routes;
}

/* Sentinel for "no more routes" in the fixed route arrays. */
#define ROUTE_END (strim_route){ .kind = 0xFFFF }

static size_t count_routes(const strim_route *routes, size_t cap) {
    size_t n = 0;
    while (n < cap && routes[n].kind != 0xFFFF) {
        n++;
    }
    return n;
}

static strim_controller *build_controller(test_setup *s) {
    s->cfg.n_path_routes = count_routes(s->path_routes,
                                        sizeof(s->path_routes) /
                                            sizeof(s->path_routes[0]));
    s->cfg.n_control_routes = count_routes(s->control_routes,
                                           sizeof(s->control_routes) /
                                               sizeof(s->control_routes[0]));

    strim_controller *c = NULL;
    int rc = strim_controller_new(&s->cfg, &c);
    if (rc != 0) {
        fprintf(stderr, "FAIL: strim_controller_new returned %d\n", rc);
        g_failures++;
        return NULL;
    }
    return c;
}

/* -------------------------------------------------------------------------
 * Prerequisite gate (Go createPathReadyPrerequisite)
 * ------------------------------------------------------------------------- */

typedef struct prereq_data {
    strim_path_name  path;
    strim_path_status want;
} prereq_data;

static int path_ready_prerequisite(strim_controller *c, void *userdata) {
    prereq_data *p = userdata;
    strim_controller_status st;
    if (strim_controller_handle_status(c, &st) != 0) {
        return -1;
    }
    return (st.paths[p->path] == p->want) ? 0 : -1;
}

/* -------------------------------------------------------------------------
 * Test cases
 * ------------------------------------------------------------------------- */

/* Go TestControllerReceivesIngress0Ready: a path event only records intent;
 * the op is deferred to reconcile, which fires it exactly once. */
static void test_path_event_intent_then_reconcile_fires_once(void) {
    recording_op op;
    recording_op_init(&op);

    test_setup s;
    base_setup(&s);
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    /* Phase 1: record intent. Desired = running, op NOT yet run. */
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_handle_path_event(c, &e) == 0);

    strim_controller_status st;
    CHECK(strim_controller_handle_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_NORMALIZE].desired == STRIM_STAGE_RUNNING);
    CHECK(recording_op_calls(&op) == 0);

    /* Phase 2: converge. The Running op fires exactly once. */
    strim_controller_handle_reconcile(c);
    await_fire(&op);
    CHECK(recording_op_calls(&op) == 1);

    strim_controller_wait_for_ops(c);
    strim_controller_destroy(c);
    recording_op_destroy(&op);
}

/* Go TestControllerLaunchesEgress / "prerequisites satisfied". */
static void test_control_prerequisite_satisfied(void) {
    recording_op op;
    recording_op_init(&op);
    prereq_data prereq = {STRIM_PATH_NORMALIZED, STRIM_PATH_READY};

    test_setup s;
    base_setup(&s);
    s.cfg.initial_paths[STRIM_PATH_NORMALIZED] = STRIM_PATH_READY;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].op_ctx = &op;
    s.control_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_CONTROL,
        .component = STRIM_COMPONENT_EGRESS,
        .action = STRIM_ACTION_START,
        .target_stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .target_state = STRIM_STAGE_RUNNING,
        .prerequisite = path_ready_prerequisite,
        .prerequisite_userdata = &prereq,
    };
    s.control_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    /* Phase 1: the prerequisite passes, so this records intent only. */
    strim_control_command cmd = {STRIM_COMPONENT_EGRESS, STRIM_ACTION_START};
    CHECK(strim_controller_handle_control(c, &cmd) == 0);

    strim_controller_status st;
    CHECK(strim_controller_handle_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_SCALE_AND_EGRESS].desired ==
          STRIM_STAGE_RUNNING);
    CHECK(recording_op_calls(&op) == 0);

    /* Phase 2: converge; the launcher fires exactly once. */
    strim_controller_handle_reconcile(c);
    await_fire(&op);
    CHECK(recording_op_calls(&op) == 1);

    strim_controller_wait_for_ops(c);
    strim_controller_destroy(c);
    recording_op_destroy(&op);
}

/* Go TestControllerLaunchesEgress / "prerequisites not satisfied". */
static void test_control_prerequisite_rejected(void) {
    recording_op op;
    recording_op_init(&op);
    prereq_data prereq = {STRIM_PATH_NORMALIZED, STRIM_PATH_READY};

    test_setup s;
    base_setup(&s);
    s.cfg.initial_paths[STRIM_PATH_NORMALIZED] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].op_ctx = &op;
    s.control_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_CONTROL,
        .component = STRIM_COMPONENT_EGRESS,
        .action = STRIM_ACTION_START,
        .target_stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .target_state = STRIM_STAGE_RUNNING,
        .prerequisite = path_ready_prerequisite,
        .prerequisite_userdata = &prereq,
    };
    s.control_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    /* The prerequisite fails: the control returns an error and Desired is
     * left at its seeded "stopped" value. */
    strim_control_command cmd = {STRIM_COMPONENT_EGRESS, STRIM_ACTION_START};
    CHECK(strim_controller_handle_control(c, &cmd) == STRIM_CTRL_ERR_PREREQ);

    strim_controller_status st;
    CHECK(strim_controller_handle_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_SCALE_AND_EGRESS].desired ==
          STRIM_STAGE_STOPPED);

    /* A reconcile here is a no-op guard (Go expectNoFire): every stage is
     * already converged, so no op runs. Wait a short window to prove the op
     * never signals. */
    strim_controller_handle_reconcile(c);
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 100 * 1000 * 1000; /* 100ms */
    if (ts.tv_nsec >= 1000000000) {
        ts.tv_sec++;
        ts.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&op.lock);
    int rc = pthread_cond_timedwait(&op.cond, &op.lock, &ts);
    pthread_mutex_unlock(&op.lock);
    CHECK(rc == ETIMEDOUT); /* no fire within the window */
    CHECK(recording_op_calls(&op) == 0);

    strim_controller_destroy(c);
    recording_op_destroy(&op);
}

/* Inflight-timeout retry (the exactly-once + timed-out retry contract,
 * controller.go:316-320): a fired op suppresses re-firing until its
 * inflight period elapses, then a timed-out reconcile re-issues it. */
static void test_inflight_timeout_retry(void) {
    recording_op op;
    recording_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    /* Record intent + first reconcile: fires once, sets InFlightSince. */
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_handle_path_event(c, &e) == 0);
    strim_controller_handle_reconcile(c);
    await_fire(&op);
    CHECK(recording_op_calls(&op) == 1);

    /* Second reconcile before the timeout: still in flight, no re-fire. */
    strim_controller_handle_reconcile(c);
    CHECK(recording_op_calls(&op) == 1);

    /* Advance past the inflight timeout: the next reconcile re-issues the
     * desired-state op exactly once (the timed-out retry). */
    g_now_ms += TEST_INFLIGHT_TIMEOUT_MS + 1;
    strim_controller_handle_reconcile(c);
    await_calls(&op, 2);
    CHECK(recording_op_calls(&op) == 2);

    strim_controller_wait_for_ops(c);
    strim_controller_destroy(c);
    recording_op_destroy(&op);
}

/* -------------------------------------------------------------------------
 * M1 regression: a timed-out retry must never run concurrently with the
 * still-running first op (the create-vs-delete race). The fix combines a
 * per-stage generation token (strim_stage_op_cancel: a retry supersedes the
 * older op, which aborts at its next safe point) with an absolute deadline
 * (the op bounds its RPCs by the remaining budget, so it cannot outlive the
 * inflight timeout). These tests drive a slow op that simulates a hung RPC.
 * ------------------------------------------------------------------------- */

typedef struct slow_op {
    pthread_mutex_t lock;
    pthread_cond_t  cond;
    int calls;       /* op invocations started */
    int active;      /* ops currently inside the critical section */
    int max_active;  /* high-water mark of active */
    int completed;   /* ops that finished the critical section normally */
    int superseded;  /* ops that aborted because a retry superseded them */
    int deadline;    /* ops that aborted because the deadline expired */
    int release;     /* 1 = let blocked ops finish normally */
    int fail;        /* 1 = the next safe point returns an error instead of
                      * completing (simulates an RPC failure) */
    int failed;      /* ops that returned an error via the fail flag */
} slow_op;

static void slow_op_init(slow_op *s) {
    memset(s, 0, sizeof *s);
    pthread_mutex_init(&s->lock, NULL);
    pthread_cond_init(&s->cond, NULL);
}

static void slow_op_destroy(slow_op *s) {
    pthread_mutex_destroy(&s->lock);
    pthread_cond_destroy(&s->cond);
}

/* A slow op that simulates a hung RPC: it enters a critical section (the
 * "RPC step"), records concurrent execution, and blocks until the test
 * releases it, its deadline expires (the remaining-budget bound), or a newer
 * fire supersedes it (the generation token). Returns 0 in every case — a
 * superseded op is a no-op, exactly like the real ops. */
static int slow_op_fn(void *ctx, int64_t timeout_ms,
                      const strim_stage_op_cancel *cancel) {
    slow_op *s = ctx;
    (void)timeout_ms;
    int rc = 0;
    pthread_mutex_lock(&s->lock);
    s->calls++;
    pthread_cond_broadcast(&s->cond);

    /* Safe point before the RPC step. */
    if (strim_stage_op_superseded(cancel)) {
        s->superseded++;
        pthread_mutex_unlock(&s->lock);
        return 0;
    }

    s->active++;
    if (s->active > s->max_active) {
        s->max_active = s->active;
    }
    pthread_cond_broadcast(&s->cond);

    for (;;) {
        if (s->release) {
            s->completed++;
            break;
        }
        if (strim_stage_op_superseded(cancel)) {
            s->superseded++;
            break;
        }
        /* The test sets fail to make an op return an error at its next safe
         * point (simulating an RPC failure that must clear InFlight). Checked
         * BEFORE the deadline so the failure is observable even after the
         * fake clock has passed the op's deadline. */
        if (s->fail) {
            s->failed++;
            rc = -1;
            break;
        }
        int64_t remaining = strim_stage_op_remaining_ms(cancel);
        if (remaining <= 0) {
            s->deadline++;
            break;
        }
        /* Wait until the (fake-clock) deadline in real time; the test wakes
         * us early with a broadcast. */
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += remaining / 1000;
        ts.tv_nsec += (remaining % 1000) * 1000000L;
        if (ts.tv_nsec >= 1000000000) {
            ts.tv_sec++;
            ts.tv_nsec -= 1000000000;
        }
        pthread_cond_timedwait(&s->cond, &s->lock, &ts);
    }
    s->active--;
    pthread_cond_broadcast(&s->cond);
    pthread_mutex_unlock(&s->lock);
    return rc;
}

static void await_active(slow_op *s, int want) {
    pthread_mutex_lock(&s->lock);
    while (s->active < want) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&s->cond, &s->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&s->lock);
            fprintf(stderr, "FAIL: expected %d active op(s), saw %d\n",
                    want, s->active);
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&s->lock);
}

static void await_inactive(slow_op *s) {
    pthread_mutex_lock(&s->lock);
    while (s->active > 0) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&s->cond, &s->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&s->lock);
            fprintf(stderr,
                    "FAIL: expected the op to leave its critical section "
                    "within 1s\n");
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&s->lock);
}

static void slow_op_await_calls(slow_op *s, int want) {
    pthread_mutex_lock(&s->lock);
    while (s->calls < want) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&s->cond, &s->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&s->lock);
            fprintf(stderr, "FAIL: expected %d op runs, saw only %d\n",
                    want, s->calls);
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&s->lock);
}

static void await_superseded(slow_op *s) {
    pthread_mutex_lock(&s->lock);
    while (s->superseded < 1) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 1;
        int rc = pthread_cond_timedwait(&s->cond, &s->lock, &ts);
        if (rc == ETIMEDOUT) {
            pthread_mutex_unlock(&s->lock);
            fprintf(stderr, "FAIL: expected the first op to abort via the "
                            "generation token within 1s\n");
            g_failures++;
            return;
        }
    }
    pthread_mutex_unlock(&s->lock);
}

/* Test 1 (the deadline bound, design b): an op that overruns the inflight
 * timeout is bounded by its absolute deadline — the timed-out retry fires
 * only AFTER the first op has left its critical section, so at most one op
 * executes per stage at any moment. */
static void test_inflight_timeout_no_concurrent_ops(void) {
    slow_op op;
    slow_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = slow_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        slow_op_destroy(&op);
        return;
    }

    /* Record intent + first reconcile: fires op #1, which enters its RPC
     * step and blocks (it will overrun the inflight timeout). */
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_handle_path_event(c, &e) == 0);
    strim_controller_handle_reconcile(c);
    await_active(&op, 1);
    CHECK(op.calls == 1);
    CHECK(op.max_active == 1);

    /* Advance past the deadline and wake op #1: bounded by its remaining
     * budget, it aborts (deadline, NOT completed) and leaves the critical
     * section. */
    g_now_ms += TEST_INFLIGHT_TIMEOUT_MS + 1;
    pthread_mutex_lock(&op.lock);
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    await_inactive(&op);
    CHECK(op.deadline == 1);
    CHECK(op.completed == 0);
    CHECK(op.superseded == 0);

    /* The timed-out retry now fires op #2; it runs alone (release is set, so
     * it completes immediately). At no point were two ops in the critical
     * section together. */
    pthread_mutex_lock(&op.lock);
    op.release = 1;
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    strim_controller_handle_reconcile(c);
    slow_op_await_calls(&op, 2);
    await_inactive(&op);
    CHECK(op.calls == 2);
    CHECK(op.max_active == 1); /* the retry never overlapped the first op */
    CHECK(op.completed == 1);
    CHECK(op.deadline == 1);
    CHECK(op.superseded == 0);

    strim_controller_wait_for_ops(c);
    strim_controller_destroy(c);
    slow_op_destroy(&op);
}

/* Test 2 (the generation token, design a): when the timed-out retry fires
 * while the first op is still blocked, the retry SUPERSEDES it — the first
 * op aborts at its next safe point and never completes its destructive step.
 * Only the retry completes the step (exactly-once destructive execution).
 * (The residual overlap window — the first op still unwinding while the
 * retry enters — is bounded by the deadline tested above.) */
static void test_inflight_timeout_supersedes_previous_op(void) {
    slow_op op;
    slow_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = slow_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        slow_op_destroy(&op);
        return;
    }

    /* Fire op #1; it blocks inside its RPC step. */
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_handle_path_event(c, &e) == 0);
    strim_controller_handle_reconcile(c);
    await_active(&op, 1);
    CHECK(op.calls == 1);

    /* Advance past the timeout and reconcile: the retry fires op #2, which
     * bumps the stage generation and supersedes op #1. */
    g_now_ms += TEST_INFLIGHT_TIMEOUT_MS + 1;
    strim_controller_handle_reconcile(c);

    /* Wake op #1: it sees the generation mismatch and aborts via the token
     * (not the deadline, not a normal completion). */
    pthread_mutex_lock(&op.lock);
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    slow_op_await_calls(&op, 2);
    await_superseded(&op);
    CHECK(op.superseded == 1);
    CHECK(op.deadline == 0);
    CHECK(op.completed == 0);

    /* Release op #2: the retry is the only op that completes its step. */
    pthread_mutex_lock(&op.lock);
    op.release = 1;
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    await_inactive(&op);
    CHECK(op.completed == 1);
    CHECK(op.calls == 2);

    strim_controller_wait_for_ops(c);
    strim_controller_destroy(c);
    slow_op_destroy(&op);
}

/* M1 regression: the stale, generation-unaware ACTION_CLEAR_INFLIGHT. A
 * failed op stamps its clear-inflight action with the FIRE generation; the
 * queue clears InFlight only if that generation is still the LIVE one (see
 * the supersede rationale on strim_stage_op_superseded). Before the fix, op
 * #1's failure clear ran after a timed-out retry (op #2) had already fired,
 * wiped op #2's InFlight marker, and the next reconcile fired a THIRD op —
 * two ops ran concurrently. Sequence (deterministic via the blocking
 * listener + fake clock):
 *   - op #1 fires (gen 1) and blocks past the inflight timeout;
 *   - the timed-out retry reconcile (R2) is queued while the queue thread is
 *     parked inside the blocking listener;
 *   - op #1 is released and FAILS; not yet superseded (R2 has not run), so
 *     its clear (stamped gen 1) is queued BEHIND R2;
 *   - the queue thread drains R2 (the retry fires op #2, gen 2, and sets its
 *     InFlight marker) and then the stale clear (gen 1 != live gen 2): the
 *     fix DROPS it, so op #2's marker survives;
 *   - a final reconcile (R3) must NOT fire a third op — exactly one op runs
 *     at a time for the stage (the supersede-by-timeout guarantee; the
 *     event-cleared-InFlight divergence documented in the header is out of
 *     scope here).
 * The direct handle_reconcile below is safe because the queue thread is
 * parked inside the listener (holding no locks); this is the suite's usual
 * direct-handler style. */
static void test_inflight_timeout_stale_clear_no_third_op(void) {
    slow_op op;
    slow_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = slow_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        slow_op_destroy(&op);
        return;
    }

    /* Record intent through the queue, then start the Run loop. */
    pthread_t qtid;
    CHECK(pthread_create(&qtid, NULL, run_thread, c) == 0);
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_submit_path_event(c, &e) == 0);

    /* Park the queue thread inside the blocking listener: while parked, the
     * queue cannot drain, which is what makes the action ordering below
     * deterministic. */
    blocking_listener bl;
    blocking_listener_init(&bl);
    add_listener_arg aa = {c, &bl, 0};
    pthread_t atid;
    CHECK(pthread_create(&atid, NULL, add_listener_thread, &aa) == 0);
    await_listener_entered(&bl);

    /* Fire op #1 (gen 1); it blocks in its RPC step and will overrun the
     * inflight timeout. */
    strim_controller_handle_reconcile(c);
    await_active(&op, 1);
    CHECK(op.calls == 1);

    /* Advance past the timeout and queue the timed-out retry (R2). It sits
     * in the queue until the listener is released. */
    g_now_ms += TEST_INFLIGHT_TIMEOUT_MS + 1;
    pthread_mutex_lock(&op.lock);
    op.fail = 1;
    pthread_mutex_unlock(&op.lock);
    strim_controller_request_reconcile(c);

    /* Release op #1: at its next safe point it sees the fail flag and
     * returns an error. The stage generation is still 1 (R2 has not run), so
     * the failed op's clear is queued — stamped gen 1, behind R2. */
    pthread_mutex_lock(&op.lock);
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    await_inactive(&op);
    CHECK(op.failed == 1);
    pthread_mutex_lock(&op.lock);
    op.fail = 0;
    pthread_mutex_unlock(&op.lock);

    /* Release the queue thread: it drains R2 (the timed-out retry fires op
     * #2, gen 2, which blocks) and then the stale clear. The fix drops the
     * clear (gen 1 != live gen 2); the bug clears op #2's InFlight marker. */
    release_listener(&bl);
    await_active(&op, 1);
    CHECK(op.calls == 2);

    /* A final reconcile must NOT fire a third op. Synchronize with the queue
     * via a blocking status submit (queued after R3), then watch a window. */
    strim_controller_request_reconcile(c);
    strim_controller_status st;
    CHECK(strim_controller_submit_status(c, &st) == 0);

    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 200 * 1000 * 1000; /* 200ms */
    if (ts.tv_nsec >= 1000000000) {
        ts.tv_sec++;
        ts.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&op.lock);
    int rc = pthread_cond_timedwait(&op.cond, &op.lock, &ts);
    pthread_mutex_unlock(&op.lock);
    CHECK(rc == ETIMEDOUT);      /* no third op within the window */
    CHECK(op.calls == 2);        /* exactly the two expected fires */
    CHECK(op.max_active == 1);   /* at most one op ran at a time */

    /* Release op #2: only the retry completes the step. */
    pthread_mutex_lock(&op.lock);
    op.release = 1;
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    await_inactive(&op);
    CHECK(op.completed == 1);
    CHECK(op.calls == 2);

    strim_controller_wait_for_ops(c);
    pthread_join(atid, NULL);
    CHECK(aa.result == 0);
    strim_controller_close(c);
    pthread_join(qtid, NULL);
    strim_controller_destroy(c);
    blocking_listener_destroy(&bl);
    slow_op_destroy(&op);
}

/* Stage events update Actual and clear InFlight; NoTarget is rejected on
 * the wire (controller.go:236-248). */
static void test_stage_event_updates_actual(void) {
    test_setup s;
    base_setup(&s);

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        return;
    }

    strim_stage_event ev = {STRIM_STAGE_MEDIA_MTX, STRIM_STAGE_RUNNING};
    CHECK(strim_controller_handle_stage_event(c, &ev) == 0);

    strim_controller_status st;
    CHECK(strim_controller_handle_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_MEDIA_MTX].actual == STRIM_STAGE_RUNNING);

    /* Invalid state (NoTarget never arrives on the wire) is rejected. */
    strim_stage_event bad = {STRIM_STAGE_MEDIA_MTX, STRIM_STAGE_NO_TARGET};
    CHECK(strim_controller_handle_stage_event(c, &bad) ==
          STRIM_CTRL_ERR_BADARG);

    strim_controller_destroy(c);
}

/* Listeners: add receives an immediate snapshot and is notified on change;
 * remove stops notifications (Go controller.go:250-267). Uses the submit
 * surface, so it runs the full queue. */
typedef struct counter_listener {
    int calls;
} counter_listener;

static void count_listener(const strim_controller_status *status,
                           void *userdata) {
    (void)status;
    counter_listener *cl = userdata;
    cl->calls++;
}

static void *run_thread(void *arg) {
    strim_controller_run(arg);
    return NULL;
}

static void test_listeners(void) {
    counter_listener l1 = {0};
    counter_listener l2 = {0};

    test_setup s;
    base_setup(&s);

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        return;
    }

    pthread_t tid;
    CHECK(pthread_create(&tid, NULL, run_thread, c) == 0);

    /* Adding a listener delivers the immediate snapshot (Go: f(handleStatus)). */
    CHECK(strim_controller_submit_add_listener(c, count_listener, &l1) == 0);
    CHECK(l1.calls == 1);

    CHECK(strim_controller_submit_add_listener(c, count_listener, &l2) == 0);
    CHECK(l2.calls == 1);

    /* A stage-state change notifies every listener exactly once. */
    strim_stage_event ev = {STRIM_STAGE_MEDIA_MTX, STRIM_STAGE_RUNNING};
    CHECK(strim_controller_submit_stage_event(c, &ev) == 0);
    CHECK(l1.calls == 2);
    CHECK(l2.calls == 2);

    /* Removing a listener stops its notifications. */
    CHECK(strim_controller_submit_remove_listener(c, count_listener, &l1) == 0);
    strim_stage_event ev2 = {STRIM_STAGE_MEDIA_MTX, STRIM_STAGE_STOPPED};
    CHECK(strim_controller_submit_stage_event(c, &ev2) == 0);
    CHECK(l1.calls == 2); /* unchanged */
    CHECK(l2.calls == 3);

    /* Removing an unknown listener is an error. */
    CHECK(strim_controller_submit_remove_listener(c, count_listener, &l1) ==
          STRIM_CTRL_ERR_UNKNOWN);

    strim_controller_close(c);
    pthread_join(tid, NULL);
    strim_controller_destroy(c);
}

/* A successful op converges Actual to its target even when containerd never
 * delivers the TaskExit event (runc-shim /tasks/exit race, containerd issue
 * #14433). Before the fix, Actual stayed Running and reconcile re-fired the
 * stop op every InFlight timeout forever. */
static void test_successful_op_converges_without_event(void) {
    recording_op op;
    recording_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].status.desired =
        STRIM_STAGE_STOPPED;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].status.actual =
        STRIM_STAGE_RUNNING;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].stop_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].op_ctx = &op;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    pthread_t tid;
    CHECK(pthread_create(&tid, NULL, run_thread, c) == 0);

    strim_controller_request_reconcile(c);
    await_fire(&op);
    CHECK(recording_op_calls(&op) == 1);

    /* wait_for_ops returns after the worker enqueued OP_COMPLETE; a
     * subsequent submit is FIFO behind it. */
    strim_controller_wait_for_ops(c);

    strim_controller_status st;
    CHECK(strim_controller_submit_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_SCALE_AND_EGRESS].actual == STRIM_STAGE_STOPPED);

    /* Converged: no further stop op even after the inflight window passes. */
    g_now_ms += TEST_INFLIGHT_TIMEOUT_MS + 1;
    strim_controller_request_reconcile(c);
    CHECK(strim_controller_submit_status(c, &st) == 0);
    CHECK(recording_op_calls(&op) == 1);

    strim_controller_close(c);
    pthread_join(tid, NULL);
    strim_controller_destroy(c);
    recording_op_destroy(&op);
}

/* -------------------------------------------------------------------------
 * Wire-string helpers (the JSON contract the HTTP lane serializes)
 * ------------------------------------------------------------------------- */

static void test_wire_strings(void) {
    CHECK(strcmp(strim_path_status_to_string(STRIM_PATH_READY), "ready") == 0);
    CHECK(strcmp(strim_path_status_to_string(STRIM_PATH_NOT_READY),
                 "not-ready") == 0);
    CHECK(strcmp(strim_path_status_to_string(STRIM_PATH_UNKNOWN), "unknown") == 0);
    CHECK(strim_path_status_to_string((strim_path_status)99) == NULL);

    CHECK(strcmp(strim_stage_state_to_string(STRIM_STAGE_RUNNING), "running") == 0);
    CHECK(strcmp(strim_stage_state_to_string(STRIM_STAGE_STOPPED), "stopped") == 0);
    CHECK(strcmp(strim_stage_state_to_string(STRIM_STAGE_NO_TARGET), "") == 0);

    CHECK(strcmp(strim_path_name_to_string(STRIM_PATH_INGRESS0), "ingress0") == 0);
    CHECK(strcmp(strim_path_name_to_string(STRIM_PATH_NORMALIZED),
                 "normalized") == 0);

    CHECK(strcmp(strim_stage_name_to_string(STRIM_STAGE_MEDIA_MTX),
                 "mediamtx") == 0);
    CHECK(strcmp(strim_stage_name_to_string(STRIM_STAGE_NORMALIZE),
                 "normalize") == 0);
    CHECK(strcmp(strim_stage_name_to_string(STRIM_STAGE_SCALE_AND_EGRESS),
                 "scale_and_egress") == 0);
    CHECK(strcmp(strim_stage_name_to_string(STRIM_STAGE_SINGLE_STAGE_EGRESS),
                 "single_stage_egress") == 0);

    CHECK(strcmp(strim_control_component_to_string(STRIM_COMPONENT_EGRESS),
                 "egress") == 0);
    CHECK(strcmp(strim_control_action_to_string(STRIM_ACTION_START),
                 "start") == 0);
    CHECK(strcmp(strim_control_action_to_string(STRIM_ACTION_STOP), "stop") == 0);
    CHECK(strcmp(strim_control_component_to_string(STRIM_COMPONENT_TIMER),
                 "timer") == 0);
    CHECK(strcmp(strim_control_action_to_string(STRIM_ACTION_ARM), "arm") == 0);
    CHECK(strcmp(strim_control_action_to_string(STRIM_ACTION_CLEAR),
                 "clear") == 0);
    CHECK(strcmp(strim_timer_state_to_string(STRIM_TIMER_IDLE), "idle") == 0);
    CHECK(strcmp(strim_timer_state_to_string(STRIM_TIMER_ARMED), "armed") == 0);
    CHECK(strcmp(strim_timer_state_to_string(STRIM_TIMER_RUNNING),
                 "running") == 0);
    CHECK(strcmp(strim_timer_state_to_string(STRIM_TIMER_EXPIRED),
                 "expired") == 0);
    {
        strim_timer_state ts;
        CHECK(strim_timer_state_from_string("running", &ts) == 0 &&
              ts == STRIM_TIMER_RUNNING);
        CHECK(strim_timer_state_from_string("bogus", &ts) == -1);
    }

    strim_path_status ps;
    CHECK(strim_path_status_from_string("ready", &ps) == 0 &&
          ps == STRIM_PATH_READY);
    CHECK(strim_path_status_from_string("bogus", &ps) == -1);

    strim_stage_name sn;
    CHECK(strim_stage_name_from_string("scale_and_egress", &sn) == 0 &&
          sn == STRIM_STAGE_SCALE_AND_EGRESS);
    CHECK(strim_stage_name_from_string("scale-and-egress", &sn) == -1);

    /* Round trips for every enum value. */
    for (int i = 0; i < STRIM_PATH_STATUS_COUNT; i++) {
        strim_path_status v = (strim_path_status)i;
        const char *s = strim_path_status_to_string(v);
        strim_path_status back;
        CHECK(s != NULL &&
              strim_path_status_from_string(s, &back) == 0 && back == v);
    }
    for (int i = 0; i < STRIM_STAGE_STATE_COUNT; i++) {
        strim_stage_state v = (strim_stage_state)i;
        const char *s = strim_stage_state_to_string(v);
        strim_stage_state back;
        CHECK(s != NULL &&
              strim_stage_state_from_string(s, &back) == 0 && back == v);
    }
    for (int i = 0; i < STRIM_STAGE_NAME_COUNT; i++) {
        strim_stage_name v = (strim_stage_name)i;
        const char *s = strim_stage_name_to_string(v);
        strim_stage_name back;
        CHECK(s != NULL &&
              strim_stage_name_from_string(s, &back) == 0 && back == v);
    }
}

/* -------------------------------------------------------------------------
 * Queue + submit surface (the blocking enqueue + Run loop)
 * ------------------------------------------------------------------------- */

static void test_submit_surface(void) {
    recording_op op;
    recording_op_init(&op);

    test_setup s;
    base_setup(&s);
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    pthread_t tid;
    CHECK(pthread_create(&tid, NULL, run_thread, c) == 0);

    /* Blocking submit: enqueues, the queue thread runs it, returns the
     * handler's result. */
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_submit_path_event(c, &e) == 0);

    strim_controller_status st;
    CHECK(strim_controller_submit_status(c, &st) == 0);
    CHECK(st.paths[STRIM_PATH_INGRESS0] == STRIM_PATH_READY);
    CHECK(st.stages[STRIM_STAGE_NORMALIZE].desired == STRIM_STAGE_RUNNING);

    /* Non-blocking reconcile; the op fires on the worker pool. */
    strim_controller_request_reconcile(c);
    await_fire(&op);
    CHECK(recording_op_calls(&op) == 1);

    strim_controller_wait_for_ops(c);

    strim_controller_close(c);
    pthread_join(tid, NULL);

    /* Submitting after Close fails with STRIM_CTRL_ERR_CLOSED. */
    CHECK(strim_controller_submit_status(c, &st) == STRIM_CTRL_ERR_CLOSED);

    strim_controller_destroy(c);
    recording_op_destroy(&op);
}

/* M1 regression: the WaitGroup "Add concurrent with Wait" race. The fix
 * gives Close the shutdown-ordering guarantee — Close suppresses new
 * reconcile fires before WaitForOps runs, so WaitForOps waits for exactly the
 * ops that were already counted (shutdown order: Close -> WaitForOps ->
 * Teardown -> Run returns -> Destroy, per the header). The exact race needs a
 * reconcile firing on the queue thread in the same instant WaitForOps reads
 * the (empty) WaitGroup, which is not deterministically reachable through the
 * public API; this test locks in the observable shutdown contract instead:
 *   - Close does not abort an op that is genuinely running;
 *   - WaitForOps must NOT return while that op is still running;
 *   - a post-Close reconcile request is dropped (no new fire).
 * The deterministic heart of the suppression — a reconcile already queued
 * when Close runs — is covered by
 * test_shutdown_close_suppresses_queued_reconcile_fires below. Teardown is
 * out of scope: no stage here is actually Running, so it would be a no-op. */
static void test_shutdown_wait_for_ops_waits_for_running_op(void) {
    slow_op op;
    slow_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = slow_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        slow_op_destroy(&op);
        return;
    }

    /* Fire op #1; it blocks inside its RPC step and is genuinely running. */
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_handle_path_event(c, &e) == 0);
    strim_controller_handle_reconcile(c);
    await_active(&op, 1);
    CHECK(op.calls == 1);

    /* Shutdown step one: Close. This suppresses any further fires and must
     * NOT abort the op that is still running. */
    strim_controller_close(c);

    /* Shutdown step two: WaitForOps, on a helper thread so we can observe it.
     * The op is still inside its critical section, so WaitForOps must remain
     * blocked — the exact symptom of the race being fixed. */
    wait_ops_arg wa;
    wait_ops_arg_init(&wa, c);
    pthread_t wtid;
    CHECK(pthread_create(&wtid, NULL, wait_ops_thread, &wa) == 0);
    await_wait_ops_still_pending(&wa);

    /* A post-Close reconcile request is dropped: no new fire may start after
     * Close (the queue is closed; the request is a no-op). */
    strim_controller_request_reconcile(c);
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 100 * 1000 * 1000; /* 100ms */
    if (ts.tv_nsec >= 1000000000) {
        ts.tv_sec++;
        ts.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&op.lock);
    int rc = pthread_cond_timedwait(&op.cond, &op.lock, &ts);
    pthread_mutex_unlock(&op.lock);
    CHECK(rc == ETIMEDOUT); /* no new fire within the window */
    CHECK(op.calls == 1);
    CHECK(op.max_active == 1);

    /* Release op #1: it finishes normally (Close does not abort in-flight
     * ops), and only then does WaitForOps return. */
    pthread_mutex_lock(&op.lock);
    op.release = 1;
    pthread_cond_broadcast(&op.cond);
    pthread_mutex_unlock(&op.lock);
    await_inactive(&op);
    await_wait_ops_returned(&wa);
    CHECK(op.completed == 1);
    CHECK(op.calls == 1);

    pthread_join(wtid, NULL);
    wait_ops_arg_destroy(&wa);
    strim_controller_destroy(c);
    slow_op_destroy(&op);
}

/* M1 regression, deterministic heart: a reconcile that was ALREADY queued
 * when Close ran must not fire afterwards. Before the fix, Close only closed
 * the queue; Run still drains queued actions, so the reconcile ran AFTER
 * Close, called wg_add concurrently with the caller's WaitForOps, and could
 * strand an op that started after WaitForOps returned. The fix adds an
 * internal shutting_down flag that suppresses reconcile fires, so a drained
 * post-Close reconcile is a no-op. We make the interleaving deterministic by
 * parking the queue thread inside a blocking listener, enqueueing the
 * reconcile, calling Close, and only then releasing the listener: the
 * reconcile is provably processed after Close, and the test asserts no op
 * fires. */
static void test_shutdown_close_suppresses_queued_reconcile_fires(void) {
    recording_op op;
    recording_op_init(&op);

    test_setup s;
    base_setup(&s);
    g_now_ms = 1000;
    s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_UNKNOWN;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &op;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.path_routes[1] = ROUTE_END;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        recording_op_destroy(&op);
        return;
    }

    /* Run loop first, then record intent through the normal submit surface
     * (the blocking submit needs the queue thread). */
    pthread_t qtid;
    CHECK(pthread_create(&qtid, NULL, run_thread, c) == 0);
    strim_path_event e = {STRIM_PATH_INGRESS0, STRIM_PATH_READY};
    CHECK(strim_controller_submit_path_event(c, &e) == 0);

    /* Park the queue thread inside a blocking listener. */
    blocking_listener bl;
    blocking_listener_init(&bl);
    add_listener_arg aa = {c, &bl, 0};
    pthread_t atid;
    CHECK(pthread_create(&atid, NULL, add_listener_thread, &aa) == 0);
    await_listener_entered(&bl);

    /* The queue thread is provably parked: queue a reconcile (non-blocking;
     * it will be drained AFTER Close) and then begin shutdown. The stage
     * still wants to run (desired != actual), so a non-suppressed reconcile
     * would fire the op. */
    strim_controller_request_reconcile(c);
    strim_controller_close(c);

    /* Release the queue thread: it drains the queued reconcile. The fix
     * suppresses the fire (shutting_down), so no op may start. */
    release_listener(&bl);

    /* Give the queue time to drain and assert no op ever fires. */
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 200 * 1000 * 1000; /* 200ms */
    if (ts.tv_nsec >= 1000000000) {
        ts.tv_sec++;
        ts.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&op.lock);
    int rc = pthread_cond_timedwait(&op.cond, &op.lock, &ts);
    pthread_mutex_unlock(&op.lock);
    CHECK(rc == ETIMEDOUT); /* no fire within the window */
    CHECK(recording_op_calls(&op) == 0);

    strim_controller_wait_for_ops(c);
    pthread_join(atid, NULL);
    CHECK(aa.result == 0); /* the add-listener submit itself succeeded */
    pthread_join(qtid, NULL);
    strim_controller_destroy(c);
    blocking_listener_destroy(&bl);
    recording_op_destroy(&op);
}

/* Teardown (controller.go:331-348): a stage seeded RUNNING — and converged
 * (desired == actual == RUNNING, so no reconcile ever interferes) — is
 * stopped synchronously by the public strim_controller_teardown. The stop op
 * runs exactly once, with a NULL cancel handle (the WithoutCancel contract),
 * and the stage lands on desired/actual == Stopped. Teardown is a blocking
 * queue submit, so the run thread must be alive and the queue open. */
static void test_teardown_stops_running_stage(void) {
    teardown_op top;
    teardown_op_init(&top);

    test_setup s;
    base_setup(&s);
    s.cfg.stages[STRIM_STAGE_NORMALIZE].status.desired = STRIM_STAGE_RUNNING;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].status.actual = STRIM_STAGE_RUNNING;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].stop_op = teardown_op_fn;
    s.cfg.stages[STRIM_STAGE_NORMALIZE].op_ctx = &top;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        teardown_op_destroy(&top);
        return;
    }

    /* Teardown needs the queue open and running: start the Run loop first. */
    pthread_t tid;
    CHECK(pthread_create(&tid, NULL, run_thread, c) == 0);

    CHECK(strim_controller_teardown(c) == 0);

    /* The stop op ran synchronously on the queue thread — exactly once, with
     * no cancellation handle. */
    CHECK(teardown_op_calls(&top) == 1);
    CHECK(teardown_op_cancel_was_null(&top));

    /* The stage is now converged on Stopped. */
    strim_controller_status st;
    CHECK(strim_controller_submit_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_NORMALIZE].desired == STRIM_STAGE_STOPPED);
    CHECK(st.stages[STRIM_STAGE_NORMALIZE].actual == STRIM_STAGE_STOPPED);

    strim_controller_close(c);
    pthread_join(tid, NULL);
    strim_controller_destroy(c);
    teardown_op_destroy(&top);
}

/* The teardown-after-close contract: teardown is a blocking queue submit, so
 * once Close has closed the queue it fails fast with STRIM_CTRL_ERR_CLOSED
 * (the header's "must be called BEFORE close(), while the queue is still
 * open"). No run thread is needed: Close flips q_closed and the submit
 * refuses before touching the queue. */
static void test_teardown_after_close_returns_closed(void) {
    test_setup s;
    base_setup(&s);

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        return;
    }

    strim_controller_close(c);
    CHECK(strim_controller_teardown(c) == STRIM_CTRL_ERR_CLOSED);

    strim_controller_destroy(c);
}

/* Teardown only stops stages whose actual state is Running (the loop's
 * guard): a stage seeded (and converged) Stopped must NOT have its stop op
 * invoked, and its status stays Stopped. */
static void test_teardown_skips_non_running_stage(void) {
    teardown_op top;
    teardown_op_init(&top);

    test_setup s;
    base_setup(&s); /* every stage seeded desired/actual == STOPPED */
    s.cfg.stages[STRIM_STAGE_MEDIA_MTX].stop_op = teardown_op_fn;
    s.cfg.stages[STRIM_STAGE_MEDIA_MTX].op_ctx = &top;

    strim_controller *c = build_controller(&s);
    CHECK(c != NULL);
    if (c == NULL) {
        teardown_op_destroy(&top);
        return;
    }

    pthread_t tid;
    CHECK(pthread_create(&tid, NULL, run_thread, c) == 0);

    CHECK(strim_controller_teardown(c) == 0);
    CHECK(teardown_op_calls(&top) == 0); /* no stop for a non-running stage */

    strim_controller_status st;
    CHECK(strim_controller_submit_status(c, &st) == 0);
    CHECK(st.stages[STRIM_STAGE_MEDIA_MTX].desired == STRIM_STAGE_STOPPED);
    CHECK(st.stages[STRIM_STAGE_MEDIA_MTX].actual == STRIM_STAGE_STOPPED);

    strim_controller_close(c);
    pthread_join(tid, NULL);
    strim_controller_destroy(c);
    teardown_op_destroy(&top);
}

/* Construction validation (Go NewController's error paths). */
static void test_construction_validation(void) {
    test_setup s;
    base_setup(&s);
    strim_controller *c = NULL;

    /* Zero inflight timeout is rejected. */
    s.cfg.inflight_timeout_ms = 0;
    CHECK(strim_controller_new(&s.cfg, &c) == STRIM_CTRL_ERR_BADARG);
    s.cfg.inflight_timeout_ms = TEST_INFLIGHT_TIMEOUT_MS;

    /* A route targeting a state the stage has no op for is rejected. */
    s.cfg.path_routes = s.path_routes;
    s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_NORMALIZE,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.cfg.n_path_routes = 1; /* no op on normalize -> rejected */
    CHECK(strim_controller_new(&s.cfg, &c) == STRIM_CTRL_ERR_BADARG);

    /* An out-of-range stage name is rejected. */
    s.cfg.n_path_routes = 0;
    s.cfg.stages[0].name = STRIM_STAGE_NORMALIZE; /* index 0 wants MEDIA_MTX */
    CHECK(strim_controller_new(&s.cfg, &c) == STRIM_CTRL_ERR_BADARG);
}

/* =========================================================================
 * Timer parity (mirrors Go controller_test.go cases 1-19; case 20, the
 * durationSec JSON shapes, is covered in http_server_test.c). These drive the
 * handlers directly on one thread like the Go oracle.
 * ========================================================================= */

typedef struct timer_fixture {
    test_setup s;
    recording_op start_op;
    recording_op stop_op;
    strim_controller *c;
} timer_fixture;

static void timer_fixture_init(timer_fixture *f, int64_t default_target_ms) {
    memset(f, 0, sizeof *f);
    base_setup(&f->s);
    g_now_ms = 0;
    recording_op_init(&f->start_op);
    recording_op_init(&f->stop_op);

    f->s.cfg.initial_paths[STRIM_PATH_INGRESS0] = STRIM_PATH_READY;
    f->s.cfg.initial_paths[STRIM_PATH_NORMALIZED] = STRIM_PATH_READY;
    f->s.cfg.default_target_ms = default_target_ms;

    /* strim_stage_config has one op_ctx shared by both ops, so both point at
     * the same recorder. Every fired op (start or stop) increments start_op. */
    f->s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].start_op = recording_op_fn;
    f->s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].stop_op = recording_op_fn;
    f->s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].op_ctx = &f->start_op;

    f->s.control_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_CONTROL,
        .component = STRIM_COMPONENT_EGRESS,
        .action = STRIM_ACTION_START,
        .target_stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .target_state = STRIM_STAGE_RUNNING,
    };
    f->s.control_routes[1] = (strim_route){
        .kind = STRIM_ROUTE_CONTROL,
        .component = STRIM_COMPONENT_EGRESS,
        .action = STRIM_ACTION_STOP,
        .target_stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .target_state = STRIM_STAGE_STOPPED,
    };
    /* A path-event route that moves egress desired -> running WITHOUT touching
     * the timer (used to simulate a slipped-in start for sticky expiry). */
    f->s.path_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_PATH_EVENT,
        .path = STRIM_PATH_INGRESS0,
        .path_status = STRIM_PATH_READY,
        .target_stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .target_state = STRIM_STAGE_RUNNING,
    };

    f->c = build_controller(&f->s);
}

static void timer_fixture_destroy(timer_fixture *f) {
    if (f->c != NULL) {
        strim_controller_destroy(f->c);
        f->c = NULL;
    }
    recording_op_destroy(&f->start_op);
    recording_op_destroy(&f->stop_op);
}

static strim_timer_status fixture_timer(timer_fixture *f) {
    strim_controller_status st;
    memset(&st, 0, sizeof st);
    CHECK(strim_controller_handle_status(f->c, &st) == 0);
    return st.timer;
}

static void assert_timer(timer_fixture *f, strim_timer_state state,
                         int64_t target_sec, int64_t remaining_sec) {
    strim_timer_status t = fixture_timer(f);
    CHECK(t.state == state);
    CHECK(t.target_sec == target_sec);
    CHECK(t.remaining_sec == remaining_sec);
}

static void fixture_control(timer_fixture *f, strim_control_component comp,
                            strim_control_action act, int64_t duration_sec) {
    strim_control_command cmd = {
        .component = comp,
        .action = act,
        .duration_sec = duration_sec,
    };
    int rc = strim_controller_handle_control(f->c, &cmd);
    CHECK(rc == 0);
}

static void fixture_egress_start(timer_fixture *f) {
    fixture_control(f, STRIM_COMPONENT_EGRESS, STRIM_ACTION_START, 0);
}

static void fixture_stage(timer_fixture *f, strim_stage_state state) {
    strim_stage_event e = {
        .stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .state = state,
    };
    CHECK(strim_controller_handle_stage_event(f->c, &e) == 0);
}

static strim_stage_state fixture_desired(timer_fixture *f) {
    strim_controller_status st;
    CHECK(strim_controller_handle_status(f->c, &st) == 0);
    return st.stages[STRIM_STAGE_SCALE_AND_EGRESS].desired;
}

static strim_stage_state fixture_actual(timer_fixture *f) {
    strim_controller_status st;
    CHECK(strim_controller_handle_status(f->c, &st) == 0);
    return st.stages[STRIM_STAGE_SCALE_AND_EGRESS].actual;
}

/* Case 1. */
static void test_timer_arm_before_start(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    assert_timer(&f, STRIM_TIMER_ARMED, 7200, 7200);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7200);
    g_now_ms += 10 * 1000;
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7190);
    timer_fixture_destroy(&f);
}

/* Case 2. */
static void test_timer_expiry_fires_stop_once(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 7200 * 1000;
    strim_controller_handle_reconcile(f.c);
    await_fire(&f.start_op); /* shared recorder */
    CHECK(recording_op_calls(&f.start_op) == 1);
    assert_timer(&f, STRIM_TIMER_EXPIRED, 7200, 0);
    CHECK(fixture_desired(&f) == STRIM_STAGE_STOPPED);
    timer_fixture_destroy(&f);
}

/* Case 3. */
static void test_timer_sticky_expiry(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 7200 * 1000;
    strim_controller_handle_reconcile(f.c);
    await_fire(&f.start_op);

    /* A duplicate running event while expired keeps it expired. */
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_EXPIRED, 7200, 0);

    /* A slipped-in start (desired running without an explicit egress start)
     * is re-stopped by the sticky-expiry branch on the next reconcile. */
    {
        strim_path_event pe = { .path = STRIM_PATH_INGRESS0,
                                .status = STRIM_PATH_READY };
        CHECK(strim_controller_handle_path_event(f.c, &pe) == 0);
    }
    strim_controller_handle_reconcile(f.c);
    await_calls(&f.start_op, 2);
    CHECK(fixture_desired(&f) == STRIM_STAGE_STOPPED);
    CHECK(recording_op_calls(&f.start_op) == 2);
    timer_fixture_destroy(&f);
}

/* Case 4. */
static void test_timer_arm_during_running_restarts(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 100 * 1000;
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7100);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 600);
    assert_timer(&f, STRIM_TIMER_RUNNING, 600, 600);
    g_now_ms += 50 * 1000;
    assert_timer(&f, STRIM_TIMER_RUNNING, 600, 550);
    timer_fixture_destroy(&f);
}

/* Case 5. */
static void test_timer_clear(void) {
    {
        timer_fixture f;
        timer_fixture_init(&f, 0);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_CLEAR, 0);
        assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
        CHECK(recording_op_calls(&f.start_op) == 0);
        timer_fixture_destroy(&f);
    }
    {
        timer_fixture f;
        timer_fixture_init(&f, 0);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 60);
        fixture_stage(&f, STRIM_STAGE_RUNNING);
        g_now_ms += 60 * 1000;
        strim_controller_handle_reconcile(f.c);
        await_fire(&f.start_op);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_CLEAR, 0);
        assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
        CHECK(fixture_desired(&f) == STRIM_STAGE_STOPPED);
        timer_fixture_destroy(&f);
    }
}

/* Case 6. */
static void test_timer_manual_stop_vs_crash(void) {
    {
        timer_fixture f;
        timer_fixture_init(&f, 0);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
        fixture_egress_start(&f);
        fixture_stage(&f, STRIM_STAGE_RUNNING);
        fixture_control(&f, STRIM_COMPONENT_EGRESS, STRIM_ACTION_STOP, 0);
        assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
        CHECK(fixture_desired(&f) == STRIM_STAGE_STOPPED);
        timer_fixture_destroy(&f);
    }
    {
        timer_fixture f;
        timer_fixture_init(&f, 0);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
        fixture_egress_start(&f);
        fixture_stage(&f, STRIM_STAGE_RUNNING);
        fixture_stage(&f, STRIM_STAGE_STOPPED); /* TaskExit: does NOT clear */
        assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7200);
        timer_fixture_destroy(&f);
    }
}

/* Case 7. */
static void test_timer_crash_restart_before_deadline(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    fixture_egress_start(&f);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 100 * 1000;
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7100);
    fixture_stage(&f, STRIM_STAGE_STOPPED);
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7100);
    g_now_ms += 10 * 1000;
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7090);
    timer_fixture_destroy(&f);
}

/* Case 8. */
static void test_timer_expired_stopped_goes_idle_then_default_rearms(void) {
    timer_fixture f;
    timer_fixture_init(&f, 600 * 1000);
    assert_timer(&f, STRIM_TIMER_ARMED, 600, 600);
    fixture_egress_start(&f);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_RUNNING, 600, 600);
    g_now_ms += 600 * 1000;
    strim_controller_handle_reconcile(f.c);
    await_fire(&f.start_op);
    assert_timer(&f, STRIM_TIMER_EXPIRED, 600, 0);
    fixture_stage(&f, STRIM_STAGE_STOPPED);
    assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_RUNNING, 600, 600);
    timer_fixture_destroy(&f);
}

/* Case 9 (regression C2). */
static void test_timer_stopped_before_deadline_not_stuck_expired(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    fixture_egress_start(&f);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 10 * 1000;
    fixture_stage(&f, STRIM_STAGE_STOPPED);
    g_now_ms += 8000 * 1000;
    strim_controller_handle_reconcile(f.c);
    assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
    CHECK(recording_op_calls(&f.start_op) == 0);
    timer_fixture_destroy(&f);
}

/* Case 10 (gating C1). */
static void test_timer_gating_only_egress_stage(void) {
    timer_fixture f;
    strim_stage_event ev;
    timer_fixture_init(&f, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);

    ev = (strim_stage_event){ STRIM_STAGE_MEDIA_MTX, STRIM_STAGE_RUNNING };
    CHECK(strim_controller_handle_stage_event(f.c, &ev) == 0);
    ev = (strim_stage_event){ STRIM_STAGE_NORMALIZE, STRIM_STAGE_RUNNING };
    CHECK(strim_controller_handle_stage_event(f.c, &ev) == 0);
    ev = (strim_stage_event){ STRIM_STAGE_NORMALIZE, STRIM_STAGE_STOPPED };
    CHECK(strim_controller_handle_stage_event(f.c, &ev) == 0);
    assert_timer(&f, STRIM_TIMER_ARMED, 7200, 7200);

    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_RUNNING, 7200, 7200);
    timer_fixture_destroy(&f);
}

/* Case 11. */
static void test_timer_env_default(void) {
    timer_fixture f;
    timer_fixture_init(&f, 3600 * 1000);
    assert_timer(&f, STRIM_TIMER_ARMED, 3600, 3600);
    fixture_egress_start(&f);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_RUNNING, 3600, 3600);
    g_now_ms += 60 * 1000;
    assert_timer(&f, STRIM_TIMER_RUNNING, 3600, 3540);
    timer_fixture_destroy(&f);
}

/* Case 12. */
static void test_timer_status_snapshot_all_states(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);
    assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 100);
    assert_timer(&f, STRIM_TIMER_ARMED, 100, 100);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 40 * 1000;
    assert_timer(&f, STRIM_TIMER_RUNNING, 100, 60);
    g_now_ms += 60 * 1000;
    strim_controller_handle_reconcile(f.c);
    assert_timer(&f, STRIM_TIMER_EXPIRED, 100, 0);
    timer_fixture_destroy(&f);
}

/* Case 13. */
static void test_timer_arm_validation_bad_request(void) {
    timer_fixture f;
    static const int64_t bad[] = { 0, -1, -7200, 604801, (int64_t)1 << 40 };
    size_t i;
    timer_fixture_init(&f, 0);

    for (i = 0; i < sizeof bad / sizeof bad[0]; i++) {
        strim_control_command cmd = {
            .component = STRIM_COMPONENT_TIMER,
            .action = STRIM_ACTION_ARM,
            .duration_sec = bad[i],
        };
        CHECK(strim_controller_handle_control(f.c, &cmd) ==
              STRIM_CTRL_ERR_BADREQUEST);
    }
    {
        strim_control_command cmd = {
            .component = STRIM_COMPONENT_EGRESS,
            .action = STRIM_ACTION_START,
            .duration_sec = -5,
        };
        CHECK(strim_controller_handle_control(f.c, &cmd) ==
              STRIM_CTRL_ERR_BADREQUEST);
    }
    {
        strim_control_command cmd = {
            .component = STRIM_COMPONENT_EGRESS,
            .action = STRIM_ACTION_START,
            .duration_sec = 604801,
        };
        CHECK(strim_controller_handle_control(f.c, &cmd) ==
              STRIM_CTRL_ERR_BADREQUEST);
    }
    timer_fixture_destroy(&f);
}

/* Case 14. */
static void test_timer_route_key_ignores_duration(void) {
    timer_fixture f;
    timer_fixture_init(&f, 0);

    fixture_egress_start(&f);
    CHECK(fixture_desired(&f) == STRIM_STAGE_RUNNING);

    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 300);
    fixture_control(&f, STRIM_COMPONENT_EGRESS, STRIM_ACTION_STOP, 999);
    CHECK(fixture_desired(&f) == STRIM_STAGE_STOPPED);
    assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
    timer_fixture_destroy(&f);
}

/* Case 15. */
static void test_timer_start_while_running_and_arm_while_expired(void) {
    {
        /* idle + default + egress already running + start arms from now. Reach
         * idle + suppressed, make egress running without auto-arming, then an
         * explicit start re-enables the default and arms from now. */
        timer_fixture f;
        timer_fixture_init(&f, 600 * 1000);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_CLEAR, 0);
        assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);
        fixture_stage(&f, STRIM_STAGE_RUNNING);
        assert_timer(&f, STRIM_TIMER_IDLE, 0, 0); /* suppressed default */
        fixture_egress_start(&f);
        assert_timer(&f, STRIM_TIMER_RUNNING, 600, 600);
        timer_fixture_destroy(&f);
    }
    {
        timer_fixture f;
        timer_fixture_init(&f, 0);
        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 60);
        fixture_egress_start(&f);
        fixture_stage(&f, STRIM_STAGE_RUNNING);
        g_now_ms += 60 * 1000;
        strim_controller_handle_reconcile(f.c);
        await_fire(&f.start_op);
        assert_timer(&f, STRIM_TIMER_EXPIRED, 60, 0);

        fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 300);
        CHECK(fixture_desired(&f) == STRIM_STAGE_RUNNING);
        assert_timer(&f, STRIM_TIMER_RUNNING, 300, 300);
        timer_fixture_destroy(&f);
    }
}

/* Case 17. */
static void test_timer_clear_suppresses_env_default(void) {
    timer_fixture f;
    timer_fixture_init(&f, 600 * 1000);
    fixture_egress_start(&f);
    fixture_stage(&f, STRIM_STAGE_RUNNING);

    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_CLEAR, 0);
    assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);

    /* Crash/restart must not silently re-arm the suppressed default. */
    fixture_stage(&f, STRIM_STAGE_STOPPED);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    assert_timer(&f, STRIM_TIMER_IDLE, 0, 0);

    /* An explicit egress start re-enables the default and re-arms. */
    fixture_egress_start(&f);
    assert_timer(&f, STRIM_TIMER_RUNNING, 600, 600);
    timer_fixture_destroy(&f);
}

/* Case 18. */
static void test_timer_partial_route_pair_degrades(void) {
    test_setup s;
    strim_controller *c = NULL;
    int rc;
    base_setup(&s);
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].start_op = recording_op_fn;
    s.cfg.stages[STRIM_STAGE_SCALE_AND_EGRESS].op_ctx = &s; /* any valid ptr */
    s.control_routes[0] = (strim_route){
        .kind = STRIM_ROUTE_CONTROL,
        .component = STRIM_COMPONENT_EGRESS,
        .action = STRIM_ACTION_START,
        .target_stage = STRIM_STAGE_SCALE_AND_EGRESS,
        .target_state = STRIM_STAGE_RUNNING,
    };
    s.cfg.n_path_routes = 0;

    s.cfg.n_control_routes = 1;
    rc = strim_controller_new(&s.cfg, &c);
    CHECK(rc == 0);
    if (rc != 0) {
        return;
    }

    /* The lone route still works as an ordinary control route. */
    {
        strim_control_command cmd = {
            .component = STRIM_COMPONENT_EGRESS,
            .action = STRIM_ACTION_START,
        };
        CHECK(strim_controller_handle_control(c, &cmd) == 0);
    }
    {
        strim_controller_status st;
        CHECK(strim_controller_handle_status(c, &st) == 0);
        CHECK(st.stages[STRIM_STAGE_SCALE_AND_EGRESS].desired ==
              STRIM_STAGE_RUNNING);
    }
    /* Timer commands are unavailable (no valid pair). */
    {
        strim_control_command cmd = {
            .component = STRIM_COMPONENT_TIMER,
            .action = STRIM_ACTION_ARM,
            .duration_sec = 60,
        };
        CHECK(strim_controller_handle_control(c, &cmd) != 0);
    }
    strim_controller_destroy(c);
}

/* Case 19. */
static void test_timer_construction_default_armed(void) {
    timer_fixture f;
    timer_fixture_init(&f, 7200 * 1000);
    assert_timer(&f, STRIM_TIMER_ARMED, 7200, 7200);
    timer_fixture_destroy(&f);
}

/* Construction rejects a default without a valid pair. */
static void test_timer_default_without_pair_rejected(void) {
    test_setup s;
    strim_controller *c = NULL;
    base_setup(&s);
    s.cfg.default_target_ms = 600 * 1000;
    CHECK(strim_controller_new(&s.cfg, &c) == STRIM_CTRL_ERR_BADARG);
}

/* SubmitTimerRemaining (design §8.2 seam): the whole-second effective target
 * the egress before_start hook writes. Uses a live queue for the round-trip. */
static void test_timer_submit_remaining(void) {
    timer_fixture f;
    pthread_t tid;
    timer_fixture_init(&f, 0);
    CHECK(f.c != NULL);
    if (f.c == NULL) {
        return;
    }
    CHECK(pthread_create(&tid, NULL, run_thread, f.c) == 0);

    /* armed -> targetSec */
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 7200);
    CHECK(strim_controller_submit_timer_remaining(f.c) == 7200);

    /* running -> ceil(remaining): target 600s, 10s elapsed -> 590. */
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_ARM, 600);
    fixture_stage(&f, STRIM_STAGE_RUNNING);
    g_now_ms += 10 * 1000;
    CHECK(strim_controller_submit_timer_remaining(f.c) == 590);

    /* idle, no default -> 0 */
    fixture_control(&f, STRIM_COMPONENT_TIMER, STRIM_ACTION_CLEAR, 0);
    CHECK(strim_controller_submit_timer_remaining(f.c) == 0);

    strim_controller_close(f.c);
    pthread_join(tid, NULL);
    timer_fixture_destroy(&f);

    /* Suppressed default -> 0 (clear while armed, then read). */
    {
        timer_fixture g;
        pthread_t gtid;
        timer_fixture_init(&g, 900 * 1000);
        CHECK(pthread_create(&gtid, NULL, run_thread, g.c) == 0);
        fixture_control(&g, STRIM_COMPONENT_TIMER, STRIM_ACTION_CLEAR, 0);
        CHECK(strim_controller_submit_timer_remaining(g.c) == 0);
        strim_controller_close(g.c);
        pthread_join(gtid, NULL);
        timer_fixture_destroy(&g);
    }
}

/* -------------------------------------------------------------------------
 * main
 * ------------------------------------------------------------------------- */

int main(void) {
    printf("=== core controller state machine ===\n");

    test_wire_strings();
    printf("[ok] test_wire_strings\n");
    test_path_event_intent_then_reconcile_fires_once();
    printf("[ok] test_path_event_intent_then_reconcile_fires_once\n");
    test_control_prerequisite_satisfied();
    printf("[ok] test_control_prerequisite_satisfied\n");
    test_control_prerequisite_rejected();
    printf("[ok] test_control_prerequisite_rejected\n");
    test_inflight_timeout_retry();
    printf("[ok] test_inflight_timeout_retry\n");
    test_inflight_timeout_no_concurrent_ops();
    printf("[ok] test_inflight_timeout_no_concurrent_ops\n");
    test_inflight_timeout_supersedes_previous_op();
    printf("[ok] test_inflight_timeout_supersedes_previous_op\n");
    test_inflight_timeout_stale_clear_no_third_op();
    printf("[ok] test_inflight_timeout_stale_clear_no_third_op\n");
    test_stage_event_updates_actual();
    printf("[ok] test_stage_event_updates_actual\n");
    test_successful_op_converges_without_event();
    printf("[ok] test_successful_op_converges_without_event\n");
    test_listeners();
    printf("[ok] test_listeners\n");
    test_submit_surface();
    printf("[ok] test_submit_surface\n");
    test_shutdown_wait_for_ops_waits_for_running_op();
    printf("[ok] test_shutdown_wait_for_ops_waits_for_running_op\n");
    test_shutdown_close_suppresses_queued_reconcile_fires();
    printf("[ok] test_shutdown_close_suppresses_queued_reconcile_fires\n");
    test_teardown_stops_running_stage();
    printf("[ok] test_teardown_stops_running_stage\n");
    test_teardown_after_close_returns_closed();
    printf("[ok] test_teardown_after_close_returns_closed\n");
    test_teardown_skips_non_running_stage();
    printf("[ok] test_teardown_skips_non_running_stage\n");
    test_construction_validation();
    printf("[ok] test_construction_validation\n");

    test_timer_arm_before_start();
    printf("[ok] test_timer_arm_before_start\n");
    test_timer_expiry_fires_stop_once();
    printf("[ok] test_timer_expiry_fires_stop_once\n");
    test_timer_sticky_expiry();
    printf("[ok] test_timer_sticky_expiry\n");
    test_timer_arm_during_running_restarts();
    printf("[ok] test_timer_arm_during_running_restarts\n");
    test_timer_clear();
    printf("[ok] test_timer_clear\n");
    test_timer_manual_stop_vs_crash();
    printf("[ok] test_timer_manual_stop_vs_crash\n");
    test_timer_crash_restart_before_deadline();
    printf("[ok] test_timer_crash_restart_before_deadline\n");
    test_timer_expired_stopped_goes_idle_then_default_rearms();
    printf("[ok] test_timer_expired_stopped_goes_idle_then_default_rearms\n");
    test_timer_stopped_before_deadline_not_stuck_expired();
    printf("[ok] test_timer_stopped_before_deadline_not_stuck_expired\n");
    test_timer_gating_only_egress_stage();
    printf("[ok] test_timer_gating_only_egress_stage\n");
    test_timer_env_default();
    printf("[ok] test_timer_env_default\n");
    test_timer_status_snapshot_all_states();
    printf("[ok] test_timer_status_snapshot_all_states\n");
    test_timer_arm_validation_bad_request();
    printf("[ok] test_timer_arm_validation_bad_request\n");
    test_timer_route_key_ignores_duration();
    printf("[ok] test_timer_route_key_ignores_duration\n");
    test_timer_start_while_running_and_arm_while_expired();
    printf("[ok] test_timer_start_while_running_and_arm_while_expired\n");
    test_timer_clear_suppresses_env_default();
    printf("[ok] test_timer_clear_suppresses_env_default\n");
    test_timer_partial_route_pair_degrades();
    printf("[ok] test_timer_partial_route_pair_degrades\n");
    test_timer_construction_default_armed();
    printf("[ok] test_timer_construction_default_armed\n");
    test_timer_default_without_pair_rejected();
    printf("[ok] test_timer_default_without_pair_rejected\n");
    test_timer_submit_remaining();
    printf("[ok] test_timer_submit_remaining\n");

    if (g_failures == 0) {
        printf("ALL PASS\n");
        return 0;
    }
    printf("%d FAILURE(S)\n", g_failures);
    return 1;
}