package main

import (
   "context"
   "errors"
   "fmt"
   "iter"
   "log"
   "maps"
   "sync"
   "time"
)

type PathName string
type StageName string

type PathStatus string
const (
   Unknown  PathStatus = "unknown"
   Ready    PathStatus = "ready"
   NotReady PathStatus = "not-ready"
)

type StageState string
const (
   Running  StageState = "running"
   Stopped  StageState = "stopped"
   NoTarget StageState = ""
)

type ControlComponent string
type ControlAction    string

type TimerState string
const (
   TimerIdle    TimerState = "idle"
   TimerArmed   TimerState = "armed"
   TimerRunning TimerState = "running"
   TimerExpired TimerState = "expired"
)

// errBadRequest marks a client error (invalid control parameters). postJSON
// maps it to HTTP 400; every other handler error stays HTTP 500.
var errBadRequest = errors.New("bad request")

type TimerStatus struct {
   State        TimerState `json:"state"`
   TargetSec    int64      `json:"targetSec"`
   RemainingSec int64      `json:"remainingSec"`
}

// timer is the internal (unserialized) timer model. target is always a whole
// number of seconds. startedAt is monotonic and zero unless state == running.
type timer struct {
   state     TimerState
   target    time.Duration
   startedAt time.Time
}


type StageStatus struct {
   Desired  StageState `json:"desired"`
   Actual   StageState `json:"actual"`
}

type Stage struct {
   Status         StageStatus
   Ops            map[StageState]func(context.Context) error
   InFlightSince  time.Time // zero value == not in flight
}

type ControllerStatus struct {
   Paths    map[PathName]PathStatus    `json:"paths"`
   Stages   map[StageName]StageStatus  `json:"stages"`
   Timer    TimerStatus                `json:"timer"`
}

type PathEvent struct {
   Path     PathName    `json:"path"`
   Status   PathStatus  `json:"status"`
}

type StageEvent struct {
   Stage    StageName   `json:"stage"`
   State    StageState  `json:"state"`
}

type ControlCommand struct {
   Component   ControlComponent `json:"component"`
   Action      ControlAction    `json:"action"`
   DurationSec int64            `json:"durationSec,omitempty"`
}

type StageTarget struct {
   Stage          StageName
   State          StageState
   Prerequisite   func(c *Controller) error
}

type ControllerListener func(*ControllerStatus)

func concat[V any](seqs ...iter.Seq[V]) iter.Seq[V] {
    return func(yield func(V) bool) {
        for _, s := range seqs { for v := range s { if !yield(v) { return } } }
    }
}

func (s *Stage) InFlight() bool { return !s.InFlightSince.IsZero() }

func (s PathStatus) Valid() bool {
   switch s { case Unknown, Ready, NotReady: return true }
   return false
}

func (s StageState) Valid() bool {
   switch s { case Running, Stopped: return true }
   return false
}

type Controller struct {
   ctx               context.Context
   paths             map[PathName]PathStatus
   stages            map[StageName]*Stage
   pathEventRoutes   map[PathEvent]StageTarget
   commandRoutes     map[ControlCommand]StageTarget
   listeners         []*ControllerListener
   now               func() time.Time
   inflightTimeout   time.Duration
   actions           chan func(*Controller)
   ops               sync.WaitGroup

   timer             timer
   defaultTarget     time.Duration // normalized whole seconds; 0 = none
   defaultSuppressed bool          // set by clear; skips env-default auto-arm
   egressStage       StageName     // resolved from the {egress, start/stop} routes
   haveEgress        bool          // false when no timer-capable egress route exists
   egressStop        StageTarget   // resolved stop target, used by expiry
}

func NewController(
   ctx               context.Context,
   paths             map[PathName]PathStatus,
   stages            map[StageName]*Stage,
   pathEventRoutes   map[PathEvent]StageTarget,
   commandRoutes     map[ControlCommand]StageTarget,
   defaultTarget     time.Duration,
   now               func() time.Time,
   inflightTimeout   time.Duration,
   actionsBufferSize uint8,
) (*Controller, error) {

   var errs []error

   if ctx == nil { errs = append(errs, fmt.Errorf("controller.ctx must not be nil")) }

   for name, status := range paths {
      if !status.Valid() {
          errs = append(errs, fmt.Errorf("path %q seeded with invalid status %q", name, status))
      }
   }

   for name, stage := range stages {
      if stage.InFlight() {
         errs = append(errs, fmt.Errorf("stage %q seeded as InFlight", name))
      }
      if !stage.Status.Desired.Valid() {
         errs = append(errs, fmt.Errorf("stage %q seeded with invalid desired state %q", name, stage.Status.Desired))
      }
      if !stage.Status.Actual.Valid() {
         errs = append(errs, fmt.Errorf("stage %q seeded with invalid actual state %q", name, stage.Status.Actual))
      }
   }

   for pathEvent := range pathEventRoutes {
      if _, ok := paths[pathEvent.Path]; !ok {
          errs = append(errs, fmt.Errorf("path event route references unknown path %q", pathEvent.Path))
      }
      if !pathEvent.Status.Valid() {
          errs = append(errs, fmt.Errorf("path event route has invalid status: %+v", pathEvent))
      }
   }

   for target := range concat(
      maps.Values(pathEventRoutes),
      maps.Values(commandRoutes),
   ) {
      if stages[target.Stage] == nil {
          errs = append(errs, fmt.Errorf("route targets unknown stage %q", target.Stage))
          continue
      }
      if stages[target.Stage].Ops[target.State] == nil {
          errs = append(errs, fmt.Errorf("no op for stage %q state %q", target.Stage, target.State))
      }
   }

   if now == nil { errs = append(errs, fmt.Errorf("controller.now must not be nil")) }

   if inflightTimeout <= 0 {
      errs = append(errs, fmt.Errorf("inflight timeout must be > 0, got %v", inflightTimeout))
   }

   if defaultTarget < 0 {
      errs = append(errs, fmt.Errorf("default timer target must not be negative, got %v", defaultTarget))
   }
   if defaultTarget > 0 && defaultTarget%time.Second != 0 {
      errs = append(errs, fmt.Errorf("default timer target must be a whole number of seconds, got %v", defaultTarget))
   }

   // Resolve the egress stage identity from the {egress,start}/{egress,stop}
   // routes. A valid pair (same stage, Running/Stopped) enables the timer; any
   // other shape degrades to haveEgress=false (a lone route still works as an
   // ordinary control route). A configured default without a valid pair is a
   // loud misconfiguration.
   var (
      egressStage StageName
      egressStop  StageTarget
      haveEgress  bool
   )
   startTarget, startOK := commandRoutes[ControlCommand{Component: ComponentEgress, Action: ActionStart}]
   stopTarget, stopOK := commandRoutes[ControlCommand{Component: ComponentEgress, Action: ActionStop}]
   if startOK && stopOK &&
      startTarget.Stage == stopTarget.Stage &&
      startTarget.State == Running && stopTarget.State == Stopped {
      egressStage = startTarget.Stage
      egressStop = stopTarget
      haveEgress = true
   }
   if defaultTarget > 0 && !haveEgress {
      errs = append(errs, fmt.Errorf("default stream target duration is set but no valid egress {start,stop} route pair exists"))
   }

   if len(errs) > 0 { return nil, errors.Join(errs...) }

   actions     := make(chan func(*Controller), actionsBufferSize)
   listeners   := make([]*ControllerListener, 0, 1)

   t := timer{state: TimerIdle}
   if defaultTarget > 0 { t.state, t.target = TimerArmed, defaultTarget }

   return &Controller{
      ctx: ctx, paths: paths, stages: stages, listeners: listeners,
      pathEventRoutes: pathEventRoutes, commandRoutes: commandRoutes,
      now: now, inflightTimeout: inflightTimeout, actions: actions,
      timer: t, defaultTarget: defaultTarget,
      egressStage: egressStage, haveEgress: haveEgress, egressStop: egressStop,
   }, nil
}

func (c *Controller) Run() {
   for act := range c.actions { act(c) }
}

func submit[T any](c *Controller, fn func(*Controller) T) T {
   reply := make(chan T, 1)
   c.actions <- func(c *Controller) { reply <- fn(c) }
   return <-reply
}

func (c *Controller) SubmitPathEvent(e PathEvent) error {
   return submit(c, func(c *Controller) error { return c.handlePathEvent(e) })
}

func (c *Controller) SubmitStageEvent(e StageEvent) error {
   return submit(c, func(c *Controller) error { return c.handleStageEvent(e) })
}

func (c *Controller) SubmitControl(cmd ControlCommand) error {
   return submit(c, func(c *Controller) error { return c.handleControl(cmd) })
}

func (c *Controller) SubmitAddListener(l *ControllerListener) error {
   return submit(c, func(c *Controller) error { return c.handleAddListener(l) })
}

func (c *Controller) SubmitRemoveListener(l *ControllerListener) error {
   return submit(c, func(c *Controller) error { return c.handleRemoveListener(l) })
}

func (c *Controller) Status() *ControllerStatus {
   return submit(c, (*Controller).handleStatus)
}

func (c *Controller) RequestReconcile() {
   c.actions <- func(c *Controller) { c.handleReconcile() }
}

func (c *Controller) handleControl(cmd ControlCommand) error {
   log.Printf("controlCommand %+v", cmd)

   // The timer is handled before the stage-route lookup and consumes no stage
   // route. Route lookup in general is keyed on (component, action) only:
   // durationSec never participates in the key.
   if cmd.Component == ComponentTimer {
      switch cmd.Action {
      case ActionArm:
         return c.handleTimerArm(cmd.DurationSec)
      case ActionClear:
         return c.handleTimerClear()
      default:
         return fmt.Errorf("control not implemented: %+v", cmd)
      }
   }

   key := ControlCommand{Component: cmd.Component, Action: cmd.Action}
   target, ok := c.commandRoutes[key]
   if !ok { return fmt.Errorf("control not implemented: %+v", cmd) }

   if cmd.Component == ComponentEgress && cmd.Action == ActionStart {
      if cmd.DurationSec < 0 {
         return fmt.Errorf("%w: durationSec must not be negative, got %d", errBadRequest, cmd.DurationSec)
      }
      return c.handleEgressStart(cmd.DurationSec, target)
   }

   if cmd.Component == ComponentEgress && cmd.Action == ActionStop {
      err := c.applyDesiredStageTarget(target)
      if err == nil && c.haveEgress { c.clearTimer() }
      return err
   }

   // durationSec on any other non-arm command is parsed/routed but has no
   // semantic effect.
   return c.applyDesiredStageTarget(target)
}

// handleTimerArm validates and applies an explicit timer arm.
func (c *Controller) handleTimerArm(durationSec int64) error {
   if !c.haveEgress {
      return fmt.Errorf("timer unavailable: no valid egress {start,stop} route pair")
   }
   if err := validateTimerDuration(durationSec); err != nil { return err }
   return c.armTimer(durationSec)
}

// handleTimerClear clears the timer and suppresses the env default for this run.
func (c *Controller) handleTimerClear() error {
   if !c.haveEgress {
      return fmt.Errorf("timer unavailable: no valid egress {start,stop} route pair")
   }
   changed := c.timer.state != TimerIdle || c.timer.target != 0
   c.timer = timer{state: TimerIdle}
   c.defaultSuppressed = true
   if changed { c.notifyListeners() }
   return nil
}

// handleEgressStart applies the start route, arming the timer first when the
// command carries a positive durationSec. An arm/validation failure aborts
// before the route is applied.
func (c *Controller) handleEgressStart(durationSec int64, target StageTarget) error {
   if durationSec > 0 {
      if !c.haveEgress {
         return fmt.Errorf("timer unavailable: no valid egress {start,stop} route pair")
      }
      if err := validateTimerDuration(durationSec); err != nil { return err }
      if err := c.armTimer(durationSec); err != nil { return err }
   }

   if c.haveEgress {
      // An explicit start is a new run intent: leave a committed expiry and
      // re-enable the env default for later automatic arms.
      if c.timer.state == TimerExpired {
         c.timer = timer{state: TimerIdle}
      }
      c.defaultSuppressed = false
   }

   if err := c.applyDesiredStageTarget(target); err != nil { return err }

   // If egress is already running when the command is processed, resolve an
   // armed/idle timer to running now (fixes "start while running never re-arms").
   if c.haveEgress && c.stages[c.egressStage].Status.Actual == Running {
      switch c.timer.state {
      case TimerArmed:
         c.timer.state = TimerRunning
         c.timer.startedAt = c.now()
         c.notifyListeners()
      case TimerIdle:
         if c.defaultTarget > 0 && !c.defaultSuppressed {
            c.timer.state = TimerRunning
            c.timer.target = c.defaultTarget
            c.timer.startedAt = c.now()
            c.notifyListeners()
         }
      }
   }
   return nil
}

func validateTimerDuration(durationSec int64) error {
   if durationSec <= 0 || durationSec > 604800 {
      return fmt.Errorf("%w: durationSec must be in [1,604800], got %d", errBadRequest, durationSec)
   }
   return nil
}

// armTimer applies the arm state machine. Callers have already validated the
// duration and haveEgress. On an expired-timer override failure it leaves the
// timer and defaultSuppressed unchanged.
func (c *Controller) armTimer(durationSec int64) error {
   stage := c.stages[c.egressStage]

   if c.timer.state == TimerExpired {
      if stage.Status.Actual == Running {
         // Re-assert the start route to cancel the committed stop.
         startTarget := c.commandRoutes[ControlCommand{Component: ComponentEgress, Action: ActionStart}]
         if err := c.applyDesiredStageTarget(startTarget); err != nil { return err }
      } else {
         // Never start a stopped container from arm; go idle and let the next
         // explicit egress start (or TaskStart) arm the new target.
         c.timer = timer{state: TimerIdle}
      }
   }

   // Explicit arm re-enables the env default for later auto-arms, but only
   // after every validation/override step above has succeeded.
   c.defaultSuppressed = false
   c.timer.target = time.Duration(durationSec) * time.Second
   if stage.Status.Actual == Running {
      c.timer.state = TimerRunning
      c.timer.startedAt = c.now()
   } else {
      c.timer.state = TimerArmed
      c.timer.startedAt = time.Time{}
   }
   c.notifyListeners()
   return nil
}

// clearTimer resets the timer to idle and re-enables the env default (manual
// egress stop / expiry close).
func (c *Controller) clearTimer() {
   changed := c.timer.state != TimerIdle || c.timer.target != 0
   c.timer = timer{state: TimerIdle}
   c.defaultSuppressed = false
   if changed { c.notifyListeners() }
}

func (c *Controller) handlePathEvent(e PathEvent) error {
   _, ok := c.paths[e.Path]
   if !ok { return fmt.Errorf("invalid path name: %+v", e) }
   if !e.Status.Valid() { return fmt.Errorf("invalid path status: %+v", e) }

   log.Printf("path event %+v", e)

   c.paths[e.Path] = e.Status
   target, ok := c.pathEventRoutes[e]
   if !ok { return nil }
   return c.applyDesiredStageTarget(target)
}

func (c *Controller) handleStageEvent(e StageEvent) error {
   stage, ok := c.stages[e.Stage]
   if !ok { return fmt.Errorf("invalid stage name: %+v", e) }
   if !e.State.Valid() { return fmt.Errorf("invalid stage state: %+v", e) }

   log.Printf("stage event %+v", e)

   changed := stage.Status.Actual != e.State
   stage.Status.Actual = e.State
   stage.InFlightSince = time.Time{}
   timerChanged := false
   if c.haveEgress && e.Stage == c.egressStage {
      timerChanged = c.onEgressActual(e.State)
   }
   if changed || timerChanged { c.notifyListeners() }
   return nil
}

// onEgressActual applies the egress-actual -> running/stopped timer
// transitions. It is only called for the resolved egress stage; mediamtx,
// normalize and the inactive egress variant never move the timer.
func (c *Controller) onEgressActual(state StageState) (changed bool) {
   switch state {
   case Running:
      switch c.timer.state {
      case TimerArmed:
         c.timer.state = TimerRunning
         c.timer.startedAt = c.now()
         return true
      case TimerIdle:
         if c.defaultTarget > 0 && !c.defaultSuppressed {
            c.timer.state = TimerRunning
            c.timer.target = c.defaultTarget
            c.timer.startedAt = c.now()
            return true
         }
      }
   case Stopped:
      if c.timer.state == TimerExpired {
         // The enforced stop landed; the timer cannot stick expired.
         c.timer = timer{state: TimerIdle}
         c.defaultSuppressed = false
         return true
      }
   }
   return false
}

func (c *Controller) handleAddListener(l *ControllerListener) error {
   if l == nil { return fmt.Errorf("listener must not be nil") }
   c.listeners = append(c.listeners, l)
   f := *l; f(c.handleStatus()); return nil
}

func (c *Controller) handleRemoveListener(l *ControllerListener) error {
   for i, existing := range c.listeners {
      if existing == l { c.listeners = append(c.listeners[:i], c.listeners[i+1:]...); return nil }
   }
   return fmt.Errorf("listener not registered")
}

func (c *Controller) notifyListeners() {
   if len(c.listeners) == 0 { return }
   controllerStatus := c.handleStatus()
   for _, l := range c.listeners { f := *l; f(controllerStatus) }
}

func (c *Controller) applyDesiredStageTarget(target StageTarget) error {
   stage := c.stages[target.Stage]
   if stage.Status.Desired == target.State {
      log.Printf("stage %q already desired %q", target.Stage, target.State)
      return nil
   }

   var err error
   if target.Prerequisite != nil { err = target.Prerequisite(c) }
   if err != nil {
      return fmt.Errorf("cannot set stage %q desired state to %q, prerequisite not satisfied: %w", target.Stage, target.State, err)
   }

   stage.Status.Desired = target.State
   c.notifyListeners()
   return nil
}

func (c *Controller) handleReconcile() {

   // Timer expiry runs at the top of the pass, before the stage loop, so the
   // stop intent set here is converged by the same pass.
   c.reconcileTimer()

   for name, stage := range c.stages {

      converged := stage.Status.Desired == stage.Status.Actual
      if converged { stage.InFlightSince = time.Time{}; continue }

      target, timedOut := c.planReconcile(stage)
      if target == NoTarget { continue }
      if timedOut { log.Printf("reconcile %q -> %q timed out", name, stage.Status.Desired) }

      operation, ok := stage.Ops[target]
      if !ok { log.Printf("reconcile %q: no op registered for %q", name, target); continue }

      operationCtx, cancel := context.WithTimeout(context.WithoutCancel(c.ctx), c.inflightTimeout)
      stage.InFlightSince = c.now()
      c.ops.Add(1)
      go func() {
         defer c.ops.Done()
         defer cancel()
         err := operation(operationCtx)
         if err != nil {
            log.Printf("reconcile %q -> %q failed: %v", name, target, err)
            c.actions <- func(c *Controller) { c.stages[name].InFlightSince = time.Time{} }
         }
      }()
   }
}

func (c *Controller) planReconcile(stage *Stage) (target StageState, timedOut bool) {
   if !stage.InFlight() { return stage.Status.Desired, false }
   if c.now().Sub(stage.InFlightSince) < c.inflightTimeout { return NoTarget, false }
   return stage.Status.Desired, true
}

// reconcileTimer advances/expires the timer and enforces a committed stop.
func (c *Controller) reconcileTimer() {
   if !c.haveEgress { return }
   stage := c.stages[c.egressStage]

   switch c.timer.state {
   case TimerRunning:
      elapsedMs := c.now().Sub(c.timer.startedAt).Milliseconds()
      if elapsedMs < c.timer.target.Milliseconds() { return }
      c.timer.state = TimerExpired
      c.notifyListeners()
      _ = c.applyDesiredStageTarget(c.egressStop)
      // If egress is already stopped, close straight to idle instead of
      // sticking in expired.
      if stage.Status.Actual == Stopped {
         c.timer = timer{state: TimerIdle}
         c.defaultSuppressed = false
         c.notifyListeners()
      }
   case TimerExpired:
      // Sticky enforcement: re-apply the stop if a superseded stop or a
      // slipped-in start moved desired away from stopped.
      if stage.Status.Desired != Stopped {
         _ = c.applyDesiredStageTarget(c.egressStop)
      }
      if stage.Status.Actual == Stopped {
         c.timer = timer{state: TimerIdle}
         c.defaultSuppressed = false
         c.notifyListeners()
      }
   }
}

func (c *Controller) handleStatus() *ControllerStatus {
   outPaths := maps.Clone(c.paths)
   outStages := make(map[StageName]StageStatus, len(c.stages))
   for name, stage := range c.stages { outStages[name] = stage.Status }
   return &ControllerStatus{ Paths: outPaths, Stages: outStages, Timer: c.timerStatus() }
}

// timerStatus builds the wire snapshot. remainingSec is integer-truncated from
// integer milliseconds at snapshot time; it is 0 when idle/expired.
func (c *Controller) timerStatus() TimerStatus {
   switch c.timer.state {
   case TimerArmed:
      target := int64(c.timer.target / time.Second)
      return TimerStatus{State: TimerArmed, TargetSec: target, RemainingSec: target}
   case TimerRunning:
      remainingMs := c.timer.target.Milliseconds() - c.now().Sub(c.timer.startedAt).Milliseconds()
      if remainingMs < 0 { remainingMs = 0 }
      return TimerStatus{
         State:     TimerRunning,
         TargetSec: int64(c.timer.target / time.Second),
         RemainingSec: remainingMs / 1000,
      }
   case TimerExpired:
      return TimerStatus{State: TimerExpired, TargetSec: int64(c.timer.target / time.Second), RemainingSec: 0}
   default:
      return TimerStatus{State: TimerIdle}
   }
}

// timerRemainingSec is the effective whole-second target used by the
// in-container backstop at egress start: running -> ceil(remaining), armed ->
// target, idle + unsuppressed default -> default, otherwise 0.
func (c *Controller) timerRemainingSec() int64 {
   switch c.timer.state {
   case TimerRunning:
      remainingMs := c.timer.target.Milliseconds() - c.now().Sub(c.timer.startedAt).Milliseconds()
      if remainingMs <= 0 { return 0 }
      return (remainingMs + 999) / 1000
   case TimerArmed:
      return int64(c.timer.target / time.Second)
   case TimerIdle:
      if c.defaultTarget > 0 && !c.defaultSuppressed {
         return int64(c.defaultTarget / time.Second)
      }
      return 0
   default: // TimerExpired
      return 0
   }
}

// TimerRemainingSec synchronously reads the effective whole-second target on
// the controller's single-writer goroutine. It is safe to call from op
// goroutines (used by the egress beforeStart backstop hook).
func (c *Controller) TimerRemainingSec() int64 {
   return submit(c, (*Controller).timerRemainingSec)
}

func (c *Controller) WaitForOps() { c.ops.Wait() }

func (c *Controller) Teardown() {
   submit(c, func(c *Controller) struct{} {
      base := context.WithoutCancel(c.ctx) // survives the signal
      for name, stage := range c.stages {
         if stage.Status.Actual != Running { continue }
         stop, ok := stage.Ops[Stopped]
         if !ok { continue }
         opCtx, cancel := context.WithTimeout(base, c.inflightTimeout)
         err := stop(opCtx)
         if err != nil { log.Printf("shutdown: stopping %q failed: %v", name, err) }
         cancel()
         stage.Status.Desired, stage.Status.Actual = Stopped, Stopped
         stage.InFlightSince = time.Time{}
      }
      // The backstop must not survive a controller shutdown: a stale target
      // could cut the next stream short. Remove after stages were stopped.
      removeBackstopFiles()
      c.notifyListeners()
      return struct{}{}
   })
}

func (c *Controller) Close() { close(c.actions) }
