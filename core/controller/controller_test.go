package main

import (
   "context"
   "errors"
   "fmt"
   "os"
   "sync"
   "sync/atomic"
   "testing"
   "time"
)

// testInFlightTimeout is generous on purpose: the ops these tests register
// return immediately, so the value only needs to be large enough that
// planReconcile never spuriously reports a timeout between a stage going
// in-flight and the next reconcile check.
const testInFlightTimeout = time.Minute

// newTestController wires a Controller the same way main.go does. Each stage is a
// *Stage carrying both its StageStatus and its Ops table; NewController takes the
// stages map plus the path-event and command routing maps, a context, a clock, an
// in-flight timeout, and an actions buffer size.
//
// Each test supplies only the maps relevant to the behavior under test and passes
// nil for the dimensions it does not exercise. Both known stages are always
// seeded (with an empty Ops table when a test gives none) so that
// applyDesiredStageTarget's c.stages[...].Status access never hits a nil *Stage,
// regardless of which routes a given test drives.
//
// Unlike the public Submit* entry points, the tests below drive the unexported
// handlers (handlePathEvent / handleControl / handleReconcile) directly. Those
// handlers run serially on a single goroutine in production, so calling them
// from a single-threaded test preserves that invariant without having to start
// Run() and synchronize through the actions channel.
func newTestController(
   t *testing.T,
   paths map[PathName]PathStatus,
   ops map[StageName]map[StageState]func(context.Context) error,
   pathEventRoutes map[PathEvent]StageTarget,
   commandRoutes map[ControlCommand]StageTarget,
) *Controller {
   t.Helper()

   stages := map[StageName]*Stage{
      "normalize":        {Status: StageStatus{Desired: Stopped, Actual: Stopped}},
      "scale-and-egress": {Status: StageStatus{Desired: Stopped, Actual: Stopped}},
   }
   for name, stage := range stages {
      if stageOps, ok := ops[name]; ok {
         stage.Ops = stageOps
      } else {
         stage.Ops = map[StageState]func(context.Context) error{}
      }
   }
   if pathEventRoutes == nil {
      pathEventRoutes = map[PathEvent]StageTarget{}
   }
   if commandRoutes == nil {
      commandRoutes = map[ControlCommand]StageTarget{}
   }

   c, err := NewController(
      context.Background(),
      paths,
      stages,
      pathEventRoutes,
      commandRoutes,
      0, // defaultTarget: timer disabled unless a test opts in
      time.Now,
      testInFlightTimeout,
      16, // actions buffer; unused on the success path, sized for safety
   )
   if err != nil {
      t.Fatalf("NewController returned unexpected error: %v", err)
   }
   return c
}

// recordingOp builds an op for a stage's Ops table together with the machinery to
// observe it. handleReconcile launches ops in their own goroutine, so an op's
// effects are NOT visible the instant handleReconcile returns: tests must wait on
// fired before trusting calls, and calls is touched only through sync/atomic so
// the read in the test goroutine races neither the op goroutine nor the race
// detector. fired is buffered so the op never blocks even if a test chooses not
// to drain it.
func recordingOp() (op func(context.Context) error, calls *int32, fired chan struct{}) {
   var n int32
   f := make(chan struct{}, 8)
   op = func(context.Context) error {
      atomic.AddInt32(&n, 1)
      f <- struct{}{}
      return nil
   }
   return op, &n, f
}

// awaitFire fails the test unless an op signals within a short deadline.
func awaitFire(t *testing.T, fired <-chan struct{}) {
   t.Helper()
   select {
   case <-fired:
   case <-time.After(time.Second):
      t.Fatal("expected an op to run during reconcile, but none did within 1s")
   }
}

// expectNoFire fails the test if an op signals within the window. The window is a
// best-effort negative check: a launch we failed to prevent would almost always
// fire well inside it.
func expectNoFire(t *testing.T, fired <-chan struct{}, window time.Duration) {
   t.Helper()
   select {
   case <-fired:
      t.Fatal("an op ran during reconcile but none should have")
   case <-time.After(window):
   }
}

// State transitions happen in two phases. handlePathEvent / handleControl only
// record intent by setting a stage's Desired state (gated, for commands, by any
// Prerequisite). The Ops that perform the actual launch/teardown run later, in
// handleReconcile, for every stage whose Actual still differs from its Desired.
// Tests therefore drive the handler to record intent and then call handleReconcile
// to converge Actual toward Desired before asserting that the corresponding op
// fired.

func TestControllerReceivesIngress0Ready(t *testing.T) {
   op, calls, fired := recordingOp()

   paths := map[PathName]PathStatus{
      "ingress0": Unknown,
   }

   ops := map[StageName]map[StageState]func(context.Context) error{
      "normalize": {
         Running: op,
      },
   }

   pathEventRoutes := map[PathEvent]StageTarget{
      {Path: "ingress0", Status: Ready}: {Stage: "normalize", State: Running},
   }

   c := newTestController(t, paths, ops, pathEventRoutes, nil)

   // Phase 1: record intent. This sets normalize.Desired = running but does not
   // yet invoke any op.
   if err := c.handlePathEvent(PathEvent{Path: "ingress0", Status: Ready}); err != nil {
      t.Fatalf("handlePathEvent returned unexpected error: %v", err)
   }

   if got := c.stages["normalize"].Status.Desired; got != Running {
      t.Fatalf("normalize Desired = %q after event; want %q", got, Running)
   }

   if n := atomic.LoadInt32(calls); n != 0 {
      t.Fatalf("normalize launcher ran during handlePathEvent; want it deferred to reconcile (got %d calls)", n)
   }

   // Phase 2: converge. reconcile sees normalize.Actual (stopped) != Desired
   // (running) and launches the Running op. The launch is asynchronous, so wait
   // for the op to signal before asserting it ran exactly once.
   c.handleReconcile()
   awaitFire(t, fired)

   if n := atomic.LoadInt32(calls); n != 1 {
      t.Errorf("normalize launcher called %d times; want 1", n)
   }
}

func TestControllerLaunchesEgress(t *testing.T) {

   // egressRoutes mirrors the scale-and-egress "start" route defined in main.go:
   // launching egress is gated on the normalized path being ready. It is read,
   // never mutated, by both subtests, so a single shared value is fine.
   egressRoutes := map[ControlCommand]StageTarget{
      {Component: "scale-and-egress", Action: "start"}: {
         Stage: "scale-and-egress",
         State: Running,
         Prerequisite: func(c *Controller) error {
            if c.paths["normalized"] != Ready {
               return fmt.Errorf("normalized path is not ready")
            }
            return nil
         },
      },
   }

   t.Run("prerequisites satisfied", func(t *testing.T) {
      op, calls, fired := recordingOp()

      paths := map[PathName]PathStatus{
         "normalized": Ready,
      }

      ops := map[StageName]map[StageState]func(context.Context) error{
         "scale-and-egress": {
            Running: op,
         },
      }

      c := newTestController(t, paths, ops, nil, egressRoutes)

      // Phase 1: the prerequisite passes, so this records
      // scale-and-egress.Desired = running. The launcher has not run yet.
      err := c.handleControl(ControlCommand{
         Component: "scale-and-egress",
         Action:    "start",
      })

      if err != nil {
         t.Fatalf("handleControl returned unexpected error: %v", err)
      }

      if got := c.stages["scale-and-egress"].Status.Desired; got != Running {
         t.Fatalf("scale-and-egress Desired = %q after control; want %q", got, Running)
      }

      if n := atomic.LoadInt32(calls); n != 0 {
         t.Fatalf("scale-and-egress launcher ran during handleControl; want it deferred to reconcile (got %d calls)", n)
      }

      // Phase 2: converge and confirm the launcher fired exactly once.
      c.handleReconcile()
      awaitFire(t, fired)

      if n := atomic.LoadInt32(calls); n != 1 {
         t.Fatalf("scale-and-egress launcher called %d times; want 1", n)
      }
   })

   t.Run("prerequisites not satisfied", func(t *testing.T) {
      op, _, fired := recordingOp()

      paths := map[PathName]PathStatus{
         "normalized": Unknown,
      }

      ops := map[StageName]map[StageState]func(context.Context) error{
         "scale-and-egress": {
            Running: op,
         },
      }

      c := newTestController(t, paths, ops, nil, egressRoutes)

      // The prerequisite fails, so handleControl returns an error and leaves
      // scale-and-egress.Desired at its seeded "stopped" value.
      err := c.handleControl(ControlCommand{
         Component: "scale-and-egress",
         Action:    "start",
      })

      if err == nil {
         t.Fatal("handleControl - expected error, received nil")
      }

      if got := c.stages["scale-and-egress"].Status.Desired; got != Stopped {
         t.Fatalf("scale-and-egress Desired = %q after rejected control; want %q", got, Stopped)
      }

      // A reconcile here is a no-op guard: because Desired was never advanced to
      // running, Actual already matches Desired for every stage and no op runs.
      // This proves a rejected command leaves the system inert even across a
      // reconcile tick.
      c.handleReconcile()
      expectNoFire(t, fired, 100*time.Millisecond)
   })
}

// ---------------------------------------------------------------------------
// Egress timer state machine (design §5) and the Go test plan (§13 cases
// 1-15, 17-19). The clock is injected so elapsed time is deterministic.
// ---------------------------------------------------------------------------

type fakeClock struct {
   mu sync.Mutex
   t  time.Time
}

func (f *fakeClock) Now() time.Time {
   f.mu.Lock(); defer f.mu.Unlock()
   return f.t
}

func (f *fakeClock) Advance(d time.Duration) {
   f.mu.Lock(); defer f.mu.Unlock()
   f.t = f.t.Add(d)
}

type timerFixture struct {
   c          *Controller
   clock      *fakeClock
   startCalls *int32
   stopCalls  *int32
   startFired chan struct{}
   stopFired  chan struct{}
}

// newTimerFixture wires a controller with a valid {egress,start}/{egress,stop}
// pair over StageScaleAndEgress and recording ops, mirroring main.go.
func newTimerFixture(t *testing.T, defaultTarget time.Duration) *timerFixture {
   t.Helper()
   clock := &fakeClock{t: time.Unix(1_700_000_000, 0)}
   startOp, startCalls, startFired := recordingOp()
   stopOp, stopCalls, stopFired := recordingOp()

   stages := map[StageName]*Stage{
      StageMediaMTX: {
         Status: StageStatus{Desired: Running, Actual: Stopped},
         Ops:    map[StageState]func(context.Context) error{},
      },
      StageNormalize: {
         Status: StageStatus{Desired: Stopped, Actual: Stopped},
         Ops:    map[StageState]func(context.Context) error{},
      },
      StageScaleAndEgress: {
         Status: StageStatus{Desired: Stopped, Actual: Stopped},
         Ops: map[StageState]func(context.Context) error{
            Running: startOp, Stopped: stopOp,
         },
      },
   }
   commandRoutes := map[ControlCommand]StageTarget{
      {Component: ComponentEgress, Action: ActionStart}: {Stage: StageScaleAndEgress, State: Running},
      {Component: ComponentEgress, Action: ActionStop}:  {Stage: StageScaleAndEgress, State: Stopped},
   }

   c, err := NewController(
      context.Background(),
      map[PathName]PathStatus{PathIngress0: Ready, PathNormalized: Ready},
      stages,
      map[PathEvent]StageTarget{},
      commandRoutes,
      defaultTarget,
      clock.Now,
      testInFlightTimeout,
      16,
   )
   if err != nil { t.Fatalf("NewController returned unexpected error: %v", err) }

   return &timerFixture{
      c: c, clock: clock,
      startCalls: startCalls, stopCalls: stopCalls,
      startFired: startFired, stopFired: stopFired,
   }
}

func (f *timerFixture) status() TimerStatus { return f.c.handleStatus().Timer }

func (f *timerFixture) control(t *testing.T, cmd ControlCommand) {
   t.Helper()
   if err := f.c.handleControl(cmd); err != nil {
      t.Fatalf("handleControl(%+v) returned unexpected error: %v", cmd, err)
   }
}

func (f *timerFixture) stageEvent(t *testing.T, state StageState) {
   t.Helper()
   if err := f.c.handleStageEvent(StageEvent{Stage: StageScaleAndEgress, State: state}); err != nil {
      t.Fatalf("handleStageEvent(%q) returned unexpected error: %v", state, err)
   }
}

func (f *timerFixture) desired() StageState { return f.c.stages[StageScaleAndEgress].Status.Desired }

func assertTimer(t *testing.T, got TimerStatus, state TimerState, target, remaining int64) {
   t.Helper()
   if got.State != state || got.TargetSec != target || got.RemainingSec != remaining {
      t.Fatalf("timer = %+v; want {state:%q targetSec:%d remainingSec:%d}", got, state, target, remaining)
   }
}

func TestTimerArmBeforeStart(t *testing.T) {
   f := newTimerFixture(t, 0)

   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   assertTimer(t, f.status(), TimerArmed, 7200, 7200)

   f.stageEvent(t, Running)
   assertTimer(t, f.status(), TimerRunning, 7200, 7200)

   f.clock.Advance(10 * time.Second)
   assertTimer(t, f.status(), TimerRunning, 7200, 7190)
}

func TestTimerExpiryFiresStopOnce(t *testing.T) {
   f := newTimerFixture(t, 0)
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   f.stageEvent(t, Running)

   f.clock.Advance(7200 * time.Second)
   f.c.handleReconcile()
   awaitFire(t, f.stopFired)

   if n := atomic.LoadInt32(f.stopCalls); n != 1 {
      t.Fatalf("stop op fired %d times; want exactly 1", n)
   }
   assertTimer(t, f.status(), TimerExpired, 7200, 0)
   if got := f.desired(); got != Stopped {
      t.Fatalf("egress desired = %q after expiry; want %q", got, Stopped)
   }
}

func TestTimerStickyExpiry(t *testing.T) {
   f := newTimerFixture(t, 0)
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   f.stageEvent(t, Running)
   f.clock.Advance(7200 * time.Second)
   f.c.handleReconcile()
   awaitFire(t, f.stopFired)

   // A duplicate running event while expired keeps it expired.
   f.stageEvent(t, Running)
   assertTimer(t, f.status(), TimerExpired, 7200, 0)

   // A slipped-in start (desired running without an explicit egress start) is
   // re-stopped by the sticky-expiry branch on the next reconcile.
   f.c.stages[StageScaleAndEgress].Status.Desired = Running
   f.c.handleReconcile()
   awaitFire(t, f.stopFired)

   if got := f.desired(); got != Stopped {
      t.Fatalf("desired = %q after sticky reconcile; want %q", got, Stopped)
   }
   if n := atomic.LoadInt32(f.stopCalls); n != 2 {
      t.Fatalf("stop op fired %d times; want 2 (initial expiry + sticky re-stop)", n)
   }
}

func TestTimerArmDuringRunningRestartsFromNow(t *testing.T) {
   f := newTimerFixture(t, 0)
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   f.stageEvent(t, Running)
   f.clock.Advance(100 * time.Second)
   assertTimer(t, f.status(), TimerRunning, 7200, 7100)

   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 600})
   assertTimer(t, f.status(), TimerRunning, 600, 600)

   f.clock.Advance(50 * time.Second)
   assertTimer(t, f.status(), TimerRunning, 600, 550)
}

func TestTimerClear(t *testing.T) {
   t.Run("clear while armed goes idle without stopping egress", func(t *testing.T) {
      f := newTimerFixture(t, 0)
      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionClear})
      assertTimer(t, f.status(), TimerIdle, 0, 0)
      expectNoFire(t, f.stopFired, 50*time.Millisecond)
   })

   t.Run("clear while expired does not cancel a committed stop", func(t *testing.T) {
      f := newTimerFixture(t, 0)
      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 60})
      f.stageEvent(t, Running)
      f.clock.Advance(60 * time.Second)
      f.c.handleReconcile()
      awaitFire(t, f.stopFired)

      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionClear})
      assertTimer(t, f.status(), TimerIdle, 0, 0)
      if got := f.desired(); got != Stopped {
         t.Fatalf("desired = %q after clear-while-expired; want %q (committed stop preserved)", got, Stopped)
      }
   })
}

func TestTimerManualStopVsCrash(t *testing.T) {
   t.Run("manual stop clears", func(t *testing.T) {
      f := newTimerFixture(t, 0)
      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
      f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
      f.stageEvent(t, Running)
      f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStop})
      assertTimer(t, f.status(), TimerIdle, 0, 0)
      if got := f.desired(); got != Stopped {
         t.Fatalf("desired = %q after manual stop; want %q", got, Stopped)
      }
   })

   t.Run("TaskExit does not clear a running timer", func(t *testing.T) {
      f := newTimerFixture(t, 0)
      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
      f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
      f.stageEvent(t, Running)
      f.stageEvent(t, Stopped)
      assertTimer(t, f.status(), TimerRunning, 7200, 7200)
   })
}

func TestTimerCrashRestartBeforeDeadline(t *testing.T) {
   f := newTimerFixture(t, 0)
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   f.stageEvent(t, Running)
   f.clock.Advance(100 * time.Second)
   assertTimer(t, f.status(), TimerRunning, 7200, 7100)

   f.stageEvent(t, Stopped) // crash
   assertTimer(t, f.status(), TimerRunning, 7200, 7100)

   f.clock.Advance(10 * time.Second)
   f.stageEvent(t, Running) // restart
   assertTimer(t, f.status(), TimerRunning, 7200, 7090)
}

func TestTimerExpiredStoppedGoesIdleThenDefaultRearms(t *testing.T) {
   f := newTimerFixture(t, 600*time.Second)
   assertTimer(t, f.status(), TimerArmed, 600, 600)

   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   f.stageEvent(t, Running)
   assertTimer(t, f.status(), TimerRunning, 600, 600)

   f.clock.Advance(600 * time.Second)
   f.c.handleReconcile()
   awaitFire(t, f.stopFired)
   assertTimer(t, f.status(), TimerExpired, 600, 0)

   f.stageEvent(t, Stopped)
   assertTimer(t, f.status(), TimerIdle, 0, 0)

   f.stageEvent(t, Running) // next egress start re-arms the env default
   assertTimer(t, f.status(), TimerRunning, 600, 600)
}

func TestTimerRegressionStoppedBeforeDeadlineNotStuckExpired(t *testing.T) {
   f := newTimerFixture(t, 0)
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   f.stageEvent(t, Running)
   f.clock.Advance(10 * time.Second)
   f.stageEvent(t, Stopped) // egress stops before the deadline

   f.clock.Advance(8000 * time.Second)
   f.c.handleReconcile()

   assertTimer(t, f.status(), TimerIdle, 0, 0)
   expectNoFire(t, f.stopFired, 50*time.Millisecond) // actual already stopped: no extra op
}

func TestTimerGatingOnlyEgressStage(t *testing.T) {
   f := newTimerFixture(t, 0)
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})

   for _, ev := range []StageEvent{
      {Stage: StageMediaMTX, State: Running},
      {Stage: StageNormalize, State: Running},
      {Stage: StageNormalize, State: Stopped},
   } {
      if err := f.c.handleStageEvent(ev); err != nil {
         t.Fatalf("handleStageEvent(%+v): %v", ev, err)
      }
   }
   assertTimer(t, f.status(), TimerArmed, 7200, 7200)

   f.stageEvent(t, Running)
   assertTimer(t, f.status(), TimerRunning, 7200, 7200)
}

func TestTimerEnvDefault(t *testing.T) {
   f := newTimerFixture(t, 3600*time.Second)
   assertTimer(t, f.status(), TimerArmed, 3600, 3600)

   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   f.stageEvent(t, Running)
   assertTimer(t, f.status(), TimerRunning, 3600, 3600)

   f.clock.Advance(60 * time.Second)
   assertTimer(t, f.status(), TimerRunning, 3600, 3540)
}

func TestTimerStatusSnapshotAllStates(t *testing.T) {
   f := newTimerFixture(t, 0)
   assertTimer(t, f.status(), TimerIdle, 0, 0)

   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 100})
   assertTimer(t, f.status(), TimerArmed, 100, 100)

   f.stageEvent(t, Running)
   f.clock.Advance(40 * time.Second)
   assertTimer(t, f.status(), TimerRunning, 100, 60)

   f.clock.Advance(60 * time.Second)
   f.c.handleReconcile()
   assertTimer(t, f.status(), TimerExpired, 100, 0)
}

func TestTimerArmValidationBadRequest(t *testing.T) {
   f := newTimerFixture(t, 0)
   for _, d := range []int64{0, -1, -7200, 604801, 1 << 40} {
      err := f.c.handleControl(ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: d})
      if !errors.Is(err, errBadRequest) {
         t.Fatalf("arm durationSec=%d: error = %v; want errBadRequest", d, err)
      }
   }

   if err := f.c.handleControl(ControlCommand{Component: ComponentEgress, Action: ActionStart, DurationSec: -5}); !errors.Is(err, errBadRequest) {
      t.Fatalf("egress start durationSec=-5: error = %v; want errBadRequest", err)
   }
   if err := f.c.handleControl(ControlCommand{Component: ComponentEgress, Action: ActionStart, DurationSec: 604801}); !errors.Is(err, errBadRequest) {
      t.Fatalf("egress start durationSec=604801: error = %v; want errBadRequest", err)
   }
}

func TestTimerRouteKeyIgnoresDurationSec(t *testing.T) {
   f := newTimerFixture(t, 0)

   // Plain start (no duration) still routes.
   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   if got := f.desired(); got != Running {
      t.Fatalf("plain egress start: desired = %q; want %q", got, Running)
   }

   // Stop with an arbitrary durationSec still routes and clears the timer.
   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 300})
   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStop, DurationSec: 999})
   if got := f.desired(); got != Stopped {
      t.Fatalf("egress stop with durationSec: desired = %q; want %q", got, Stopped)
   }
   assertTimer(t, f.status(), TimerIdle, 0, 0)
}

func TestTimerStartWhileRunningAndArmWhileExpired(t *testing.T) {
   t.Run("idle + default + egress already running + start arms from now", func(t *testing.T) {
      f := newTimerFixture(t, 600*time.Second)
      // Reach idle with the default unsuppressed.
      f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
      f.stageEvent(t, Running)
      f.clock.Advance(600 * time.Second)
      f.c.handleReconcile()
      f.stageEvent(t, Stopped)
      assertTimer(t, f.status(), TimerIdle, 0, 0)

      // Egress is already running when the explicit start is processed.
      f.c.stages[StageScaleAndEgress].Status.Actual = Running
      f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
      assertTimer(t, f.status(), TimerRunning, 600, 600)
   })

   t.Run("arm while expired re-asserts desired running", func(t *testing.T) {
      f := newTimerFixture(t, 0)
      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 60})
      f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
      f.stageEvent(t, Running)
      f.clock.Advance(60 * time.Second)
      f.c.handleReconcile()
      awaitFire(t, f.stopFired)
      assertTimer(t, f.status(), TimerExpired, 60, 0)

      f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 300})
      if got := f.desired(); got != Running {
         t.Fatalf("desired = %q after arm-while-expired; want %q", got, Running)
      }
      assertTimer(t, f.status(), TimerRunning, 300, 300)
   })
}

func TestTimerClearSuppressesEnvDefault(t *testing.T) {
   f := newTimerFixture(t, 600*time.Second)
   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   f.stageEvent(t, Running)

   f.control(t, ControlCommand{Component: ComponentTimer, Action: ActionClear})
   assertTimer(t, f.status(), TimerIdle, 0, 0)

   // Crash/restart must not silently re-arm the suppressed default.
   f.stageEvent(t, Stopped)
   f.stageEvent(t, Running)
   assertTimer(t, f.status(), TimerIdle, 0, 0)

   // An explicit egress start re-enables the default and re-arms.
   f.control(t, ControlCommand{Component: ComponentEgress, Action: ActionStart})
   assertTimer(t, f.status(), TimerRunning, 600, 600)
}

func TestTimerPartialRoutePairDegrades(t *testing.T) {
   startOp, startCalls, _ := recordingOp()
   stages := map[StageName]*Stage{
      StageScaleAndEgress: {
         Status: StageStatus{Desired: Stopped, Actual: Stopped},
         Ops:    map[StageState]func(context.Context) error{Running: startOp},
      },
   }
   commandRoutes := map[ControlCommand]StageTarget{
      {Component: ComponentEgress, Action: ActionStart}: {Stage: StageScaleAndEgress, State: Running},
   }
   c, err := NewController(
      context.Background(), map[PathName]PathStatus{}, stages,
      map[PathEvent]StageTarget{}, commandRoutes, 0, time.Now, testInFlightTimeout, 16,
   )
   if err != nil { t.Fatalf("NewController: %v", err) }
   if c.haveEgress {
      t.Fatal("haveEgress = true with only a start route; want false")
   }

   // The lone route still works as an ordinary control route.
   if err := c.handleControl(ControlCommand{Component: ComponentEgress, Action: ActionStart}); err != nil {
      t.Fatalf("lone start route: %v", err)
   }
   if got := c.stages[StageScaleAndEgress].Status.Desired; got != Running {
      t.Fatalf("desired = %q; want %q", got, Running)
   }
   if n := atomic.LoadInt32(startCalls); n != 0 {
      t.Fatalf("start op ran during handleControl; want deferred (%d)", n)
   }

   // Timer commands are unavailable.
   if err := c.handleControl(ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 60}); err == nil {
      t.Fatal("timer arm with no valid egress pair: expected error, got nil")
   }
}

func TestTimerConstructionDefaultArmed(t *testing.T) {
   f := newTimerFixture(t, 7200*time.Second)
   assertTimer(t, f.status(), TimerArmed, 7200, 7200)
}

// TestEgressBackstopFileValues covers the effective-seconds written to the
// shared backstop file and its atomic-write/cleanup behavior. The controller
// loop runs so TimerRemainingSec's submit round-trip works.
func TestEgressBackstopFileValues(t *testing.T) {
   t.Cleanup(removeBackstopFiles)

   f := newTimerFixture(t, 0)
   go f.c.Run()
   defer f.c.Close()

   mustSubmit := func(fn func(*Controller) error) {
      t.Helper()
      if err := submit(f.c, fn); err != nil { t.Fatalf("submit: %v", err) }
   }
   readFile := func(want string) {
      t.Helper()
      data, err := os.ReadFile(ctrEgressTimeout)
      if err != nil { t.Fatalf("reading backstop: %v", err) }
      if string(data) != want { t.Fatalf("backstop = %q; want %q", data, want) }
      if info, err := os.Stat(ctrEgressTimeout); err != nil {
         t.Fatalf("stat backstop: %v", err)
      } else if perm := info.Mode().Perm(); perm != 0644 {
         t.Fatalf("backstop mode = %o; want 0644", perm)
      }
      if _, err := os.Stat(ctrEgressTimeout + ".tmp"); !os.IsNotExist(err) {
         t.Fatalf("stale .tmp sibling present after write")
      }
   }

   // armed -> targetSec
   mustSubmit(func(c *Controller) error {
      return c.handleControl(ControlCommand{Component: ComponentTimer, Action: ActionArm, DurationSec: 7200})
   })
   writeBackstopFromController(f.c)
   readFile("7200")

   // running -> ceil(remaining)
   mustSubmit(func(c *Controller) error {
      return c.handleControl(ControlCommand{Component: ComponentEgress, Action: ActionStart, DurationSec: 600})
   })
   mustSubmit(func(c *Controller) error {
      return c.handleStageEvent(StageEvent{Stage: StageScaleAndEgress, State: Running})
   })
   writeBackstopFromController(f.c)
   readFile("600")

   // idle, no default -> 0
   mustSubmit(func(c *Controller) error {
      return c.handleControl(ControlCommand{Component: ComponentTimer, Action: ActionClear})
   })
   writeBackstopFromController(f.c)
   readFile("0")

   // cleanup removes both files
   if err := writeBackstopSecs(123); err != nil { t.Fatalf("writeBackstopSecs: %v", err) }
   removeBackstopFiles()
   for _, p := range []string{ctrEgressTimeout, ctrEgressTimeout + ".tmp"} {
      if _, err := os.Stat(p); !os.IsNotExist(err) {
         t.Fatalf("%s still present after removeBackstopFiles", p)
      }
   }
}

func TestEgressBackstopSuppressedDefault(t *testing.T) {
   t.Cleanup(removeBackstopFiles)
   f := newTimerFixture(t, 600*time.Second)
   go f.c.Run()
   defer f.c.Close()

   if err := submit(f.c, func(c *Controller) error {
      return c.handleControl(ControlCommand{Component: ComponentTimer, Action: ActionClear})
   }); err != nil { t.Fatalf("submit: %v", err) }

   writeBackstopFromController(f.c)
   data, err := os.ReadFile(ctrEgressTimeout)
   if err != nil { t.Fatalf("reading backstop: %v", err) }
   if string(data) != "0" { t.Fatalf("backstop = %q; want \"0\" for suppressed default", data) }
}
