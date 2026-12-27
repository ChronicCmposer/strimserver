package deploytest

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
)

const (
	StateDirEnv      = "DEPLOYTEST_STATE_DIR"
	scenarioFileName = "scenario.json"
	callsFileName    = "calls.jsonl"
	stateLogFileName = "state.jsonl"
	stateFileName    = "state.json"
	lockFileName     = "lock"
	sequenceFileName = "sequence"
)

type CallRecord struct {
	Seq      int      `json:"seq"`
	Command  string   `json:"command"`
	Argv0    string   `json:"argv0"`
	Args     []string `json:"args"`
	Cwd      string   `json:"cwd"`
	Pid      int      `json:"pid"`
	ExitCode int      `json:"exit_code"`
}

type StateEvent struct {
	Seq     int    `json:"seq"`
	Kind    string `json:"kind"`
	Key     string `json:"key,omitempty"`
	Value   string `json:"value,omitempty"`
	Command string `json:"command,omitempty"`
}

type DriverState struct {
	DriverVersion         string   `json:"driver_version,omitempty"`
	RPMInstalled          bool     `json:"rpm_installed,omitempty"`
	RunManaged            bool     `json:"run_managed,omitempty"`
	Variant               string   `json:"variant,omitempty"`
	Modules               []string `json:"modules,omitempty"`
	KernelPrereqFlavor    string   `json:"kernel_prereq_flavor,omitempty"`
	KernelPrereqPrefix    string   `json:"kernel_prereq_prefix,omitempty"`
	KernelDevel           bool     `json:"kernel_devel,omitempty"`
	KernelHeaders         bool     `json:"kernel_headers,omitempty"`
	DKMSRegistered        []string `json:"dkms_registered,omitempty"`
	DKMSInstallRegistered string   `json:"dkms_install_registered,omitempty"`
	DKMSInstallIdentity   string   `json:"dkms_install_identity,omitempty"`
	DKMSToolPresent       bool     `json:"dkms_tool_present,omitempty"`
	UVMStale              bool     `json:"uvm_stale,omitempty"`
}

type State struct {
	SystemctlUnits    map[string]SystemctlUnit `json:"systemctl_units,omitempty"`
	Hostname          string                   `json:"hostname,omitempty"`
	CtrImages         []string                 `json:"ctr_images,omitempty"`
	CtrImportsStarted int                      `json:"ctr_imports_started,omitempty"`
	Driver            *DriverState             `json:"driver,omitempty"`
}

type Runtime struct {
	StateDir     string
	ScenarioPath string
	CallsPath    string
	StatePath    string
	StateLogPath string
	LockPath     string
	SequencePath string
	Scenario     Scenario
}

func OpenRuntime(stateDir string) (*Runtime, error) {
	if stateDir == "" {
		return nil, fmt.Errorf("%s is not set", StateDirEnv)
	}
	info, err := os.Stat(stateDir)
	if err != nil {
		return nil, fmt.Errorf("state directory %s: %w", stateDir, err)
	}
	if !info.IsDir() {
		return nil, fmt.Errorf("state directory %s is not a directory", stateDir)
	}
	runtime := &Runtime{
		StateDir:     stateDir,
		ScenarioPath: filepath.Join(stateDir, scenarioFileName),
		CallsPath:    filepath.Join(stateDir, callsFileName),
		StatePath:    filepath.Join(stateDir, stateFileName),
		StateLogPath: filepath.Join(stateDir, stateLogFileName),
		LockPath:     filepath.Join(stateDir, lockFileName),
		SequencePath: filepath.Join(stateDir, sequenceFileName),
	}
	scenario, err := ReadScenarioFile(runtime.ScenarioPath)
	if err != nil {
		return nil, err
	}
	runtime.Scenario = scenario
	return runtime, nil
}

func (runtime *Runtime) withLock(action func() error) error {
	lock, err := os.OpenFile(runtime.LockPath, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return fmt.Errorf("open state lock: %w", err)
	}
	defer lock.Close()
	if err := syscall.Flock(int(lock.Fd()), syscall.LOCK_EX); err != nil {
		return fmt.Errorf("lock state: %w", err)
	}
	defer syscall.Flock(int(lock.Fd()), syscall.LOCK_UN)
	return action()
}

func (runtime *Runtime) nextSequenceLocked() (int, error) {
	current := 0
	data, err := os.ReadFile(runtime.SequencePath)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return 0, fmt.Errorf("read sequence: %w", err)
	}
	if err == nil {
		text := strings.TrimSpace(string(data))
		if text != "" {
			value, parseErr := strconv.Atoi(text)
			if parseErr != nil {
				return 0, fmt.Errorf("parse sequence %q: %w", text, parseErr)
			}
			current = value
		}
	}
	current++
	if err := os.WriteFile(runtime.SequencePath, []byte(strconv.Itoa(current)), 0o600); err != nil {
		return 0, fmt.Errorf("write sequence: %w", err)
	}
	return current, nil
}

func (runtime *Runtime) NextSequence() (int, error) {
	var sequence int
	err := runtime.withLock(func() error {
		value, err := runtime.nextSequenceLocked()
		if err != nil {
			return err
		}
		sequence = value
		return nil
	})
	return sequence, err
}

func appendJSONLine(path string, value any) error {
	encoded, err := json.Marshal(value)
	if err != nil {
		return fmt.Errorf("encode %s: %w", filepath.Base(path), err)
	}
	encoded = append(encoded, '\n')
	file, err := os.OpenFile(path, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return fmt.Errorf("open %s: %w", path, err)
	}
	defer file.Close()
	if _, err := file.Write(encoded); err != nil {
		return fmt.Errorf("append %s: %w", path, err)
	}
	return nil
}

func (runtime *Runtime) AppendCall(record CallRecord) error {
	return runtime.withLock(func() error {
		return appendJSONLine(runtime.CallsPath, record)
	})
}

func (runtime *Runtime) RecordStateEvent(event StateEvent) error {
	return runtime.withLock(func() error {
		sequence, err := runtime.nextSequenceLocked()
		if err != nil {
			return err
		}
		event.Seq = sequence
		return appendJSONLine(runtime.StateLogPath, event)
	})
}

func readJSONLines[T any](path string) ([]T, error) {
	file, err := os.Open(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, fmt.Errorf("open %s: %w", path, err)
	}
	defer file.Close()
	var values []T
	scanner := bufio.NewScanner(file)
	scanner.Buffer(make([]byte, 64*1024), 1024*1024)
	lineNumber := 0
	for scanner.Scan() {
		lineNumber++
		line := scanner.Bytes()
		if len(line) == 0 {
			continue
		}
		var value T
		if err := json.Unmarshal(line, &value); err != nil {
			return nil, fmt.Errorf("%s line %d: %w", filepath.Base(path), lineNumber, err)
		}
		values = append(values, value)
	}
	if err := scanner.Err(); err != nil {
		return nil, fmt.Errorf("read %s: %w", path, err)
	}
	return values, nil
}

func (runtime *Runtime) ReadCalls() ([]CallRecord, error) {
	records, err := readJSONLines[CallRecord](runtime.CallsPath)
	if err != nil {
		return nil, err
	}
	sort.SliceStable(records, func(left, right int) bool {
		return records[left].Seq < records[right].Seq
	})
	return records, nil
}

func (runtime *Runtime) ReadStateEvents() ([]StateEvent, error) {
	events, err := readJSONLines[StateEvent](runtime.StateLogPath)
	if err != nil {
		return nil, err
	}
	sort.SliceStable(events, func(left, right int) bool {
		return events[left].Seq < events[right].Seq
	})
	return events, nil
}

func initialState(scenario Scenario) State {
	state := State{SystemctlUnits: map[string]SystemctlUnit{}}
	if scenario.Systemctl != nil {
		names := make([]string, 0, len(scenario.Systemctl.Units))
		for name := range scenario.Systemctl.Units {
			names = append(names, name)
		}
		sort.Strings(names)
		for _, name := range names {
			state.SystemctlUnits[name] = scenario.Systemctl.Units[name]
		}
	}
	if scenario.Driver != nil {
		state.Driver = initialDriverState(scenario)
	}
	return state
}

func initialDriverState(scenario Scenario) *DriverState {
	driver := scenario.Driver
	version := scenarioDriverVersionFromScenario(scenario)
	variant := driver.KernelModuleVariant
	if variant == "" {
		variant = "kmod"
	}
	modules := append([]string(nil), driver.Modules...)
	if len(modules) == 0 {
		modules = []string{"nvidia"}
	}
	flavor := driver.KernelPrereqFlavor
	if flavor == "" {
		flavor = "legacy"
	}
	prefix := driver.KernelPrereqPrefix
	if prefix == "" {
		if flavor == "al2023" {
			prefix = "kernel6.12"
		} else {
			prefix = "kernel"
		}
	}
	devel := true
	headers := true
	if driver.KernelDevelMissing {
		devel = false
	}
	if driver.KernelHeadersMissing {
		headers = false
	}
	if driver.KernelPrereqPackageInstalled != nil && !*driver.KernelPrereqPackageInstalled {
		devel = false
		headers = false
	}
	layout := driver.DKMSSourceLayout
	if layout == "" {
		layout = "nvidia-open"
	}
	pkgName := layout
	if driver.DKMSPackageName != nil {
		pkgName = *driver.DKMSPackageName
	}
	pkgVersion := "620.70.06"
	if driver.DKMSPackageVersion != nil {
		pkgVersion = *driver.DKMSPackageVersion
	}
	identityName := layout
	if pkgName != "" {
		identityName = pkgName
	}
	return &DriverState{
		DriverVersion:       version,
		RPMInstalled:        driver.RPMInstalled,
		RunManaged:          driver.RunManaged,
		Variant:             variant,
		Modules:             modules,
		KernelPrereqFlavor:  flavor,
		KernelPrereqPrefix:  prefix,
		KernelDevel:         devel,
		KernelHeaders:       headers,
		DKMSInstallIdentity: identityName + "/" + pkgVersion,
		DKMSToolPresent:     !driver.DKMSToolMissing,
		UVMStale:            driver.StaleUVMVersion != "" || driver.UVMVersionOverride != "",
	}
}

func (runtime *Runtime) loadStateLocked() (State, error) {
	data, err := os.ReadFile(runtime.StatePath)
	if errors.Is(err, os.ErrNotExist) {
		return initialState(runtime.Scenario), nil
	}
	if err != nil {
		return State{}, fmt.Errorf("read state: %w", err)
	}
	var state State
	if err := json.Unmarshal(data, &state); err != nil {
		return State{}, fmt.Errorf("decode state: %w", err)
	}
	if state.SystemctlUnits == nil {
		state.SystemctlUnits = map[string]SystemctlUnit{}
	}
	return state, nil
}

func (runtime *Runtime) writeStateLocked(state State) error {
	encoded, err := json.MarshalIndent(state, "", "  ")
	if err != nil {
		return fmt.Errorf("encode state: %w", err)
	}
	encoded = append(encoded, '\n')
	temp, err := os.CreateTemp(runtime.StateDir, ".state-*.tmp")
	if err != nil {
		return fmt.Errorf("create state temp: %w", err)
	}
	tempName := temp.Name()
	defer os.Remove(tempName)
	if _, err := temp.Write(encoded); err != nil {
		temp.Close()
		return fmt.Errorf("write state temp: %w", err)
	}
	if err := temp.Close(); err != nil {
		return fmt.Errorf("close state temp: %w", err)
	}
	if err := os.Rename(tempName, runtime.StatePath); err != nil {
		return fmt.Errorf("install state: %w", err)
	}
	return nil
}

func (runtime *Runtime) ReadState() (State, error) {
	var state State
	err := runtime.withLock(func() error {
		loaded, err := runtime.loadStateLocked()
		if err != nil {
			return err
		}
		state = loaded
		return nil
	})
	return state, err
}

func (runtime *Runtime) UpdateState(apply func(*State) error, event StateEvent) error {
	return runtime.withLock(func() error {
		state, err := runtime.loadStateLocked()
		if err != nil {
			return err
		}
		if err := apply(&state); err != nil {
			return err
		}
		if err := runtime.writeStateLocked(state); err != nil {
			return err
		}
		if event.Kind == "" {
			return nil
		}
		sequence, err := runtime.nextSequenceLocked()
		if err != nil {
			return err
		}
		event.Seq = sequence
		return appendJSONLine(runtime.StateLogPath, event)
	})
}

type SessionOptions struct {
	BaseDir  string
	Scenario Scenario
	Env      map[string]string
}

type Session struct {
	Layout       Layout
	Root         string
	HomeDir      string
	TempDir      string
	StateDir     string
	FakeBinDir   string
	WorkDir      string
	SysrootDir   string
	ScenarioPath string
	CallsPath    string
	StateLogPath string
	extraEnv     map[string]string
	runtime      *Runtime
	closed       bool
	hidden       map[string]bool
}

var reservedEnvironmentKeys = map[string]bool{
	"PATH":            true,
	"HOME":            true,
	"TMPDIR":          true,
	"TMP":             true,
	"TEMP":            true,
	"LANG":            true,
	"LC_ALL":          true,
	"TZ":              true,
	StateDirEnv:       true,
	"BASH_ENV":        true,
	"ENV":             true,
	"CDPATH":          true,
	"LD_PRELOAD":      true,
	"LD_LIBRARY_PATH": true,
	"BASHOPTS":        true,
	"SHELLOPTS":       true,
	"PS4":             true,
	"BASH_XTRACEFD":   true,
	"GLOBIGNORE":      true,
	"IFS":             true,
}

func validateExtraEnv(env map[string]string) error {
	keys := make([]string, 0, len(env))
	for key := range env {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	for _, key := range keys {
		if key == "" || strings.ContainsAny(key, "=\x00") {
			return fmt.Errorf("invalid environment key %q", key)
		}
		if reservedEnvironmentKeys[key] {
			return fmt.Errorf("environment key %q is reserved by the hermetic runner", key)
		}
	}
	return nil
}

func hiddenCommands(scenario Scenario) map[string]bool {
	hidden := map[string]bool{}
	if scenario.Driver != nil {
		if scenario.Driver.DKMSToolMissing {
			hidden["dkms"] = true
		}
		if scenario.Driver.SmiMissing {
			hidden["nvidia-smi"] = true
		}
	}
	return hidden
}

func NewSession(options SessionOptions) (*Session, error) {
	if err := validateExtraEnv(options.Env); err != nil {
		return nil, err
	}
	layout, err := DiscoverLayout()
	if err != nil {
		return nil, err
	}
	root, err := os.MkdirTemp(options.BaseDir, "deploytest-")
	if err != nil {
		return nil, fmt.Errorf("create session root: %w", err)
	}
	root, err = filepath.Abs(root)
	if err != nil {
		os.RemoveAll(root)
		return nil, fmt.Errorf("resolve session root: %w", err)
	}
	session := &Session{
		Layout:       layout,
		Root:         root,
		HomeDir:      filepath.Join(root, "home"),
		TempDir:      filepath.Join(root, "tmp"),
		StateDir:     filepath.Join(root, "state"),
		FakeBinDir:   filepath.Join(root, "fakebin"),
		WorkDir:      filepath.Join(root, "work"),
		SysrootDir:   filepath.Join(root, "sysroot"),
		ScenarioPath: filepath.Join(root, "state", scenarioFileName),
		CallsPath:    filepath.Join(root, "state", callsFileName),
		StateLogPath: filepath.Join(root, "state", stateLogFileName),
		extraEnv:     copyStringMap(options.Env),
		hidden:       hiddenCommands(options.Scenario),
	}
	for _, dir := range []string{session.HomeDir, session.TempDir, session.StateDir, session.FakeBinDir, session.WorkDir, session.SysrootDir} {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			os.RemoveAll(root)
			return nil, fmt.Errorf("create session directory %s: %w", dir, err)
		}
	}
	scenario := NormalizeScenario(options.Scenario)
	if scenario.Sysroot == "" {
		scenario.Sysroot = session.SysrootDir
	}
	if err := WriteScenarioFile(session.ScenarioPath, scenario); err != nil {
		os.RemoveAll(root)
		return nil, err
	}
	runtime, err := OpenRuntime(session.StateDir)
	if err != nil {
		os.RemoveAll(root)
		return nil, err
	}
	session.runtime = runtime
	names := FakeCommandNames()
	for _, name := range names {
		if session.hidden[name] {
			continue
		}
		link := filepath.Join(session.FakeBinDir, name)
		if err := os.Symlink(layout.FakeBinary, link); err != nil {
			os.RemoveAll(root)
			return nil, fmt.Errorf("link fake command %s: %w", name, err)
		}
	}
	if err := session.Validate(); err != nil {
		os.RemoveAll(root)
		return nil, err
	}
	return session, nil
}

func (session *Session) WriteScenario(scenario Scenario) error {
	normalized := NormalizeScenario(scenario)
	if err := WriteScenarioFile(session.ScenarioPath, normalized); err != nil {
		return err
	}
	session.runtime.Scenario = normalized
	return nil
}

func (session *Session) Calls() ([]CallRecord, error) {
	return session.runtime.ReadCalls()
}

func (session *Session) StateEvents() ([]StateEvent, error) {
	return session.runtime.ReadStateEvents()
}

func (session *Session) State() (State, error) {
	return session.runtime.ReadState()
}

func blockReleasePath(stateDir string, scope string, key string) string {
	sanitized := strings.NewReplacer("/", "_", "\\", "_").Replace(key)
	return filepath.Join(stateDir, "release-"+scope+"-"+sanitized)
}

func (session *Session) ReleaseBlock(scope string, key string) error {
	return os.WriteFile(blockReleasePath(session.StateDir, scope, key), []byte("1\n"), 0o644)
}

func (session *Session) Close() error {
	if session.closed {
		return nil
	}
	session.closed = true
	return os.RemoveAll(session.Root)
}

func copyStringMap(source map[string]string) map[string]string {
	if len(source) == 0 {
		return map[string]string{}
	}
	clone := make(map[string]string, len(source))
	for key, value := range source {
		clone[key] = value
	}
	return clone
}
