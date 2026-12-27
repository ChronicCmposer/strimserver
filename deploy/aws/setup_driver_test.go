package setupdrivertest

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const floorDriver = "620.70.06"

type driverFixture struct {
	session  *deploytest.Session
	scenario deploytest.Scenario
	nvidiaSh string
	runRoot  string
	stageDir string
	fwRoot   string
	marker   string
	procFile string
	device   string
	dkmsSrc  string
	dkmsLib  string
	sysroot  string
	env      map[string]string
}

func writeDriverFile(t *testing.T, path string, content string, mode os.FileMode) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o777); err != nil {
		t.Fatalf("mkdir %s: %v", filepath.Dir(path), err)
	}
	if err := os.WriteFile(path, []byte(content), mode); err != nil {
		t.Fatalf("write %s: %v", path, err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatalf("chmod %s: %v", path, err)
	}
}

func driverDefaultScenario(scenario deploytest.Scenario) deploytest.Scenario {
	if scenario.Driver == nil {
		scenario.Driver = &deploytest.DriverScenario{DriverVersion: floorDriver}
	}
	if scenario.Driver.DriverVersion == "" {
		scenario.Driver.DriverVersion = floorDriver
	}
	if scenario.Systemctl == nil {
		scenario.Systemctl = &deploytest.SystemctlScenario{Units: map[string]deploytest.SystemctlUnit{}}
	}
	units := map[string]deploytest.SystemctlUnit{
		"containerd.service": {
			Exists: true, Active: true, Enabled: true,
			FragmentPath: "/usr/lib/systemd/system/containerd.service",
		},
		"strimserver.service": {
			Exists: true, Active: true, Enabled: true,
			FragmentPath: "/etc/systemd/system/strimserver.service",
		},
		"nvidia-persistenced.service": {
			Exists: true, Active: true, Enabled: true,
			FragmentPath: "/usr/lib/systemd/system/nvidia-persistenced.service",
		},
	}
	for name, unit := range scenario.Systemctl.Units {
		units[name] = unit
	}
	scenario.Systemctl.Units = units
	if scenario.Systemctl.Units["nvidia-persistenced.service"].Exists &&
		scenario.Systemctl.Units["nvidia-persistenced.service"].FragmentPath == "" {
		unit := scenario.Systemctl.Units["nvidia-persistenced.service"]
		unit.FragmentPath = "/usr/lib/systemd/system/nvidia-persistenced.service"
		scenario.Systemctl.Units["nvidia-persistenced.service"] = unit
	}
	if scenario.Driver.FabricmanagerUnit {
		unit := scenario.Systemctl.Units["nvidia-fabricmanager.service"]
		unit.Exists = true
		unit.Active = scenario.Driver.FabricmanagerActive
		unit.Enabled = true
		if unit.FragmentPath == "" {
			fragment := scenario.Driver.FabricmanagerFragment
			if fragment == "" {
				fragment = "/usr/lib/systemd/system/nvidia-fabricmanager.service"
			}
			unit.FragmentPath = fragment
		}
		unit.StartExitCode = scenario.Driver.FabricmanagerStartExitCode
		scenario.Systemctl.Units["nvidia-fabricmanager.service"] = unit
	}
	if scenario.Driver.PersistencedUnit != nil && !*scenario.Driver.PersistencedUnit {
		units["nvidia-persistenced.service"] = deploytest.SystemctlUnit{}
	} else {
		unit := units["nvidia-persistenced.service"]
		if scenario.Driver.PersistencedActive != nil {
			unit.Active = *scenario.Driver.PersistencedActive
		}
		unit.StartExitCode = scenario.Driver.PersistencedStartExitCode
		units["nvidia-persistenced.service"] = unit
	}
	if scenario.Driver.DCGMUnit {
		unit := deploytest.SystemctlUnit{Exists: true, Active: scenario.Driver.DCGMActive, Enabled: true, FragmentPath: "/usr/lib/systemd/system/nvidia-dcgm.service", StopStuck: scenario.Driver.DCGMStuck}
		scenario.Systemctl.Units["nvidia-dcgm.service"] = unit
	}
	if scenario.Driver.DCGMExporterUnit {
		unit := deploytest.SystemctlUnit{Exists: true, Active: scenario.Driver.DCGMExporterActive, Enabled: true, FragmentPath: "/usr/lib/systemd/system/nvidia-dcgm-exporter.service", StopStuck: scenario.Driver.DCGMExporterStuck}
		scenario.Systemctl.Units["nvidia-dcgm-exporter.service"] = unit
	}
	if scenario.Driver.StrimserverActive != nil && !*scenario.Driver.StrimserverActive {
		unit := units["strimserver.service"]
		unit.Active = false
		scenario.Systemctl.Units["strimserver.service"] = unit
	}
	if scenario.Driver.ContainerdActive != nil && !*scenario.Driver.ContainerdActive {
		unit := units["containerd.service"]
		unit.Active = false
		scenario.Systemctl.Units["containerd.service"] = unit
	}
	return scenario
}

func newDriverFixture(t *testing.T, scenario deploytest.Scenario) *driverFixture {
	t.Helper()
	scenario = driverDefaultScenario(scenario)
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	session, err := deploytest.NewSession(deploytest.SessionOptions{BaseDir: t.TempDir(), Scenario: scenario})
	if err != nil {
		t.Fatalf("NewSession: %v", err)
	}
	t.Cleanup(func() {
		if err := session.Close(); err != nil {
			t.Errorf("Session.Close: %v", err)
		}
	})
	runRoot := filepath.Join(session.Root, "case")
	stageDir := filepath.Join(runRoot, "stage")
	fwRoot := filepath.Join(runRoot, "fw")
	marker := filepath.Join(runRoot, "driver-upgrade.state")
	procFile := filepath.Join(runRoot, "proc-version")
	device := filepath.Join(runRoot, "nvidia0")
	dkmsSrc := filepath.Join(runRoot, "usr-src")
	dkmsLib := filepath.Join(runRoot, "lib-dkms")
	for _, dir := range []string{runRoot, dkmsSrc, dkmsLib} {
		if err := os.MkdirAll(dir, 0o777); err != nil {
			t.Fatalf("mkdir %s: %v", dir, err)
		}
		_ = os.Chmod(dir, 0o777)
	}
	if !scenario.Driver.FirmwareMissing {
		writeDriverFile(t, filepath.Join(fwRoot, "nvidia", floorDriver, "gsp_tu10x.bin"), "", 0o644)
	}
	version := scenario.Driver.DriverVersion
	if scenario.Driver.ProcVersion != nil {
		if *scenario.Driver.ProcVersion != "" {
			writeDriverFile(t, procFile, "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+*scenario.Driver.ProcVersion+"  Release Build\n", 0o644)
		}
	} else {
		writeDriverFile(t, procFile, "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+version+"  Release Build\n", 0o644)
	}
	writeDriverFile(t, device, "", 0o644)
	devel := !scenario.Driver.KernelDevelMissing && !scenario.Driver.KernelHeadersMissing
	if scenario.Driver.KernelPrereqPackageInstalled != nil && !*scenario.Driver.KernelPrereqPackageInstalled {
		devel = false
	}
	buildTree := devel && scenario.Driver.KernelBuildTreePresent == nil || (scenario.Driver.KernelBuildTreePresent != nil && *scenario.Driver.KernelBuildTreePresent)
	if buildTree {
		kernel := "5.10.240-217.935.amzn2.x86_64"
		if scenario.Uname != nil && scenario.Uname.Release != "" {
			kernel = scenario.Uname.Release
		}
		writeDriverFile(t, filepath.Join(session.SysrootDir, "usr", "src", "kernels", kernel, "Makefile"), "", 0o644)
		if err := os.MkdirAll(filepath.Join(session.SysrootDir, "lib", "modules", kernel, "build"), 0o755); err != nil {
			t.Fatalf("mkdir kernel build link: %v", err)
		}
	}
	fixture := &driverFixture{
		session:  session,
		scenario: scenario,
		nvidiaSh: filepath.Join(layout.WorkspaceDir, "deploy", "aws", "lib", "nvidia.sh"),
		runRoot:  runRoot,
		stageDir: stageDir,
		fwRoot:   fwRoot,
		marker:   marker,
		procFile: procFile,
		device:   device,
		dkmsSrc:  dkmsSrc,
		dkmsLib:  dkmsLib,
		sysroot:  session.SysrootDir,
		env: map[string]string{
			"NVIDIA_STAGE_DIR":         stageDir,
			"NVIDIA_FIRMWARE_ROOT":     fwRoot,
			"NVIDIA_MODULES_ROOT":      filepath.Join(runRoot, "modules"),
			"NVIDIA_RESUME_MARKER":     marker,
			"NVIDIA_PROC_VERSION_FILE": procFile,
			"NVIDIA_DEVICE_NODE":       device,
			"NVIDIA_DKMS_SRC_ROOT":     dkmsSrc,
			"NVIDIA_DKMS_LIB_ROOT":     dkmsLib,
			"SUDO":                     "sudo",
		},
	}
	fixture.allowAll()
	return fixture
}

func (fixture *driverFixture) allowAll() {
	_ = filepath.Walk(fixture.session.Root, func(path string, info os.FileInfo, err error) error {
		if err != nil || info.Mode()&os.ModeSymlink != 0 {
			return nil
		}
		if info.IsDir() {
			_ = os.Chmod(path, 0o777)
		} else {
			_ = os.Chmod(path, 0o666)
		}
		return nil
	})
}

func (fixture *driverFixture) run(t *testing.T, script string, credential *deploytest.Credential) deploytest.RunResult {
	t.Helper()
	path := filepath.Join(fixture.runRoot, "script.sh")
	content := "#!/usr/bin/env bash\nset -uo pipefail\nsource " + fixture.nvidiaSh + "\n" + script + "\n"
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatalf("write script: %v", err)
	}
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script:     path,
		Dir:        fixture.runRoot,
		Env:        fixture.env,
		Credential: credential,
	})
	if err != nil {
		t.Fatalf("run script: %v", err)
	}
	return result
}

func (fixture *driverFixture) runMain(t *testing.T) deploytest.RunResult {
	t.Helper()
	return fixture.run(t, "nvidia_ensure_driver_floor\n", nil)
}

func (fixture *driverFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func callLine(call deploytest.CallRecord) string {
	return call.Command + " " + strings.Join(call.Args, " ")
}

func (fixture *driverFixture) callIndex(t *testing.T, match func(string) bool) int {
	t.Helper()
	for index, call := range fixture.calls(t) {
		if match(callLine(call)) {
			return index
		}
	}
	return -1
}

func (fixture *driverFixture) lastCallIndex(t *testing.T, match func(string) bool) int {
	t.Helper()
	calls := fixture.calls(t)
	for index := len(calls) - 1; index >= 0; index-- {
		if match(callLine(calls[index])) {
			return index
		}
	}
	return -1
}

func (fixture *driverFixture) hasCall(t *testing.T, match func(string) bool) bool {
	return fixture.callIndex(t, match) >= 0
}

func (fixture *driverFixture) callCount(t *testing.T, match func(string) bool) int {
	count := 0
	for _, call := range fixture.calls(t) {
		if match(callLine(call)) {
			count++
		}
	}
	return count
}

func (fixture *driverFixture) before(t *testing.T, first, second func(string) bool) bool {
	left := fixture.callIndex(t, first)
	right := fixture.callIndex(t, second)
	return left >= 0 && right >= 0 && left < right
}

func containsText(line string, text string) bool {
	return strings.Contains(line, text)
}

func stageDownloadonly(line string) bool {
	return strings.HasPrefix(line, "dnf install ") && strings.Contains(line, "--downloadonly")
}

func stageToken(line string, token string) bool {
	return stageDownloadonly(line) && containsText(line, token)
}

func TestDriverNoopAtFloor(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: floorDriver, RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "nvidia-uninstall") }) {
		t.Fatalf("unexpected uninstall at floor")
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "dnf install") }) {
		t.Fatalf("unexpected dnf install at floor")
	}
}

func TestDriverUpgradeFromBelowFloor(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stdout=%s stderr=%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	if !fixture.hasCall(t, func(line string) bool { return stageToken(line, "nvidia-open-3:"+floorDriver+"-1.el9") }) {
		t.Fatalf("missing required staged nevra; calls=%v", fixture.callLines(t))
	}
	if fixture.callCount(t, func(line string) bool { return stageToken(line, "nvidia-open-3:"+floorDriver+"-1.el9") }) != 1 {
		t.Fatalf("required nevra staged more than once")
	}
	if !fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "dnf install ") && strings.Contains(line, "--allowerasing") }) {
		t.Fatalf("missing offline install")
	}
	if !fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "depmod") }) {
		t.Fatalf("missing depmod")
	}
}

func TestDriverPackageMissingFailsClosure(t *testing.T) {
	unavailable := false
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, PackageAvailable: &unavailable},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Fatalf("missing [closure]: %s", result.Stderr)
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "nvidia-uninstall") }) {
		t.Fatalf("unexpected uninstall after failed stage")
	}
}

func TestDriverUninstallFailureAborts(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: false, RunManaged: true, UninstallExitCode: 1},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "dnf install ") && strings.Contains(line, "--allowerasing") }) {
		t.Fatalf("unexpected offline install after uninstall failure")
	}
}

func TestDriverArm64Closure(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Uname:  &deploytest.UnameScenario{Machine: "aarch64", Release: "5.10.240-217.935.amzn2.aarch64"},
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, func(line string) bool { return stageToken(line, "nvidia-open-620.70.06-1.amzn2023.noarch") }) {
		t.Fatalf("missing arm64 token: %v", fixture.callLines(t))
	}
	if fixture.hasCall(t, func(line string) bool { return stageToken(line, "nvidia-open-3:") }) {
		t.Fatalf("arm64 staged amd64 token")
	}
}

func TestDriverClosureIncompleteFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFClosureIncomplete: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Fatalf("missing [closure]: %s", result.Stderr)
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "nvidia-uninstall") }) {
		t.Fatalf("unexpected uninstall")
	}
}

func TestDriverMissingKeyFailsRepo(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFKeyMissing: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[repo]") {
		t.Fatalf("missing [repo]: %s", result.Stderr)
	}
	if fixture.hasCall(t, func(line string) bool { return stageDownloadonly(line) }) {
		t.Fatalf("staged after key failure")
	}
}

func TestDriverEmptyStageFailsClosure(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFEmpty: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Fatalf("missing [closure]: %s", result.Stderr)
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "rpm -K") || strings.Contains(line, " -K ") }) {
		t.Fatalf("signature validation ran on empty stage")
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "nvidia-uninstall") }) {
		t.Fatalf("unexpected uninstall")
	}
}

func TestDriverChmodFailureRemovesTemp(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, ChmodExitCode: 1},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Fatalf("missing [closure]: %s", result.Stderr)
	}
	matches, _ := filepath.Glob(fixture.stageDir + ".tmp.*")
	if len(matches) != 0 {
		t.Fatalf("temp stage left behind: %v", matches)
	}
	if fixture.hasCall(t, func(line string) bool { return strings.HasPrefix(line, "nvidia-uninstall") }) {
		t.Fatalf("unexpected uninstall")
	}
}

func (fixture *driverFixture) callLines(t *testing.T) []string {
	t.Helper()
	calls := fixture.calls(t)
	lines := make([]string, 0, len(calls))
	for _, call := range calls {
		lines = append(lines, callLine(call))
	}
	return lines
}

func regexMatch(pattern string) func(string) bool {
	return func(line string) bool {
		matched, _ := regexp.MatchString(pattern, line)
		return matched
	}
}

func suffixMatch(suffix string) func(string) bool {
	return func(line string) bool {
		return strings.HasSuffix(strings.TrimSpace(line), suffix)
	}
}

func TestDriverUpgradeContract(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	checks := []struct {
		name string
		match func(string) bool
	}{
		{"stage downloadonly", regexMatch(`^dnf install .*--downloadonly`)},
		{"offline install", regexMatch(`^dnf install .*--allowerasing`)},
		{"depmod", regexMatch(`^depmod -a`)},
		{"stop strimserver", regexMatch(`^systemctl stop strimserver\.service`)},
		{"stop persistenced", regexMatch(`^systemctl stop nvidia-persistenced`)},
		{"stop containerd", regexMatch(`^systemctl stop containerd\.service`)},
		{"amd64 nevra", regexMatch(`dnf install .*nvidia-open-3:620\.70\.06-1\.el9`)},
		{"modinfo nvidia", regexMatch(`^modinfo -k .* -F version nvidia$`)},
		{"modinfo uvm", regexMatch(`^modinfo -k .* -F version nvidia-uvm$`)},
		{"start persistenced", regexMatch(`^systemctl start nvidia-persistenced`)},
	}
	for _, check := range checks {
		if !fixture.hasCall(t, check.match) {
			t.Errorf("missing %s; calls=%v", check.name, fixture.callLines(t))
		}
	}
	if fixture.hasCall(t, regexMatch(`nvidia-open-620\.70\.06-1\.amzn2023\.noarch`)) {
		t.Errorf("selected arm64 nevra on amd64")
	}
	if fixture.hasCall(t, regexMatch(`^systemctl restart containerd`)) {
		t.Errorf("restarted containerd")
	}
	order := []struct {
		name  string
		first func(string) bool
		next  func(string) bool
	}{
		{"drain before unload", regexMatch(`systemctl stop strimserver\.service`), regexMatch(`^modprobe -r nvidia$`)},
		{"stage before install", regexMatch(`^dnf install .*--downloadonly`), regexMatch(`^dnf install .*--allowerasing`)},
		{"drain before install", regexMatch(`systemctl stop strimserver\.service`), regexMatch(`^dnf install .*--allowerasing`)},
		{"containerd stop before install", regexMatch(`systemctl stop containerd\.service`), regexMatch(`^dnf install .*--allowerasing`)},
		{"holder before install", regexMatch(`^fuser -v /dev/nvidia`), regexMatch(`^dnf install .*--allowerasing`)},
		{"depmod before unload", regexMatch(`^depmod -a`), regexMatch(`^modprobe -r nvidia$`)},
		{"install before uvm check", regexMatch(`^dnf install .*--allowerasing`), regexMatch(`^modinfo -k .* -F version nvidia-uvm$`)},
		{"unload before load", regexMatch(`^modprobe -r nvidia$`), regexMatch(`^modprobe nvidia$`)},
	}
	for _, check := range order {
		if !fixture.before(t, check.first, check.next) {
			t.Errorf("ordering failed: %s", check.name)
		}
	}
	proc, err := os.ReadFile(fixture.procFile)
	if err != nil {
		t.Fatalf("read proc: %v", err)
	}
	if !strings.Contains(string(proc), floorDriver) {
		t.Errorf("proc version not updated to floor: %s", proc)
	}
}

func TestDriverNewerIsNotDowngraded(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "630.1.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--downloadonly`)) {
		t.Errorf("staged a newer host")
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("installed a newer host")
	}
}

func TestDriverRmmodBusyFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, RmmodBusy: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !regexMatch(`rmmod|in use|unload`)(result.Stderr) && !strings.Contains(strings.ToLower(result.Stderr), "rmmod") {
		t.Errorf("missing rmmod context: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^modprobe nvidia$`)) {
		t.Errorf("loaded module after busy rmmod")
	}
}

func TestDriverPartialRmmodContinues(t *testing.T) {
	modules := []string{"nvidia_uvm", "nvidia_fs", "gdrdrv", "efa_nv_peermem", "nvidia_drm", "nvidia_modeset", "nvidia"}
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:         "610.0.0",
			RPMInstalled:          true,
			Modules:               modules,
			ModprobeRemovePartial: "efa_nv_peermem",
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, suffixMatch("modprobe -r nvidia_modeset")) {
		t.Errorf("did not continue to nvidia_modeset")
	}
	if !fixture.hasCall(t, suffixMatch("modprobe -r nvidia")) {
		t.Errorf("did not continue to nvidia")
	}
	if !fixture.hasCall(t, suffixMatch("modprobe nvidia")) {
		t.Errorf("did not reload driver")
	}
	if strings.Contains(result.Stderr, "[rmmod]") || strings.Contains(strings.ToLower(result.Stderr), "still in use") {
		t.Errorf("reported rmmod failure: %s", result.Stderr)
	}
}

func TestDriverStillLoadedFailsClosed(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion: "610.0.0",
			RPMInstalled:  true,
			RmmodBusy:     true,
			Modules:       []string{"nvidia_modeset", "nvidia"},
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[rmmod]") || !strings.Contains(strings.ToLower(result.Stderr), "still in use") {
		t.Errorf("missing rmmod diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, suffixMatch("modprobe nvidia")) {
		t.Errorf("loaded module after failure")
	}
}

func TestDriverStillBelowFloorAfterInstallFails(t *testing.T) {
	upgrades := false
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFUpgradesDriver: &upgrades},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	lower := strings.ToLower(result.Stderr + result.Stdout)
	if !strings.Contains(lower, "still") && !strings.Contains(lower, "below") && !strings.Contains(lower, "floor") {
		t.Errorf("missing floor diagnostic: %s", result.Stderr)
	}
}

func TestDriverMissingSmiFailsVerification(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, SmiMissing: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install .*--downloadonly`)) {
		t.Errorf("did not stage closure")
	}
	lower := strings.ToLower(result.Stderr + result.Stdout)
	if !strings.Contains(lower, "verify") && !strings.Contains(lower, "nvidia-smi") && !strings.Contains(lower, "initial") {
		t.Errorf("missing verify diagnostic: %s", result.Stderr)
	}
}

func TestDriverSmiNonzeroFailsVerification(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, SmiExitCode: 1},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	lower := strings.ToLower(result.Stderr + result.Stdout)
	if !strings.Contains(lower, "verify") && !strings.Contains(lower, "nvidia-smi") && !strings.Contains(lower, "initial") {
		t.Errorf("missing verify diagnostic: %s", result.Stderr)
	}
}

func TestDriverRunManagedUpgradeOrder(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion: "610.0.0",
			RunManaged:    true,
			NEVRA:         "nvidia-open-3:" + floorDriver + "-1.el9.x86_64",
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	order := []struct {
		name  string
		first func(string) bool
		next  func(string) bool
	}{
		{"drain before uninstall", regexMatch(`systemctl stop strimserver\.service`), regexMatch(`^nvidia-uninstall`)},
		{"containerd before uninstall", regexMatch(`systemctl stop containerd\.service`), regexMatch(`^nvidia-uninstall`)},
		{"holder before uninstall", regexMatch(`^fuser -v /dev/nvidia`), regexMatch(`^nvidia-uninstall`)},
		{"drain before install", regexMatch(`systemctl stop strimserver\.service`), regexMatch(`^dnf install .*--allowerasing`)},
		{"uninstall before install", regexMatch(`^nvidia-uninstall`), regexMatch(`^dnf install .*--allowerasing`)},
	}
	for _, check := range order {
		if !fixture.before(t, check.first, check.next) {
			t.Errorf("ordering failed: %s", check.name)
		}
	}
}

func TestDriverDCGMDrain(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RunManaged:          true,
			NEVRA:               "nvidia-open-3:" + floorDriver + "-1.el9.x86_64",
			DCGMUnit:            true,
			DCGMExporterUnit:    true,
			DCGMActive:          true,
			DCGMExporterActive:  true,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	checks := []struct {
		name string
		match func(string) bool
	}{
		{"stop exporter", regexMatch(`^systemctl stop nvidia-dcgm-exporter\.service`)},
		{"stop dcgm", regexMatch(`^systemctl stop nvidia-dcgm\.service`)},
	}
	for _, check := range checks {
		if !fixture.hasCall(t, check.match) {
			t.Errorf("missing %s", check.name)
		}
	}
	if !fixture.before(t, regexMatch(`^systemctl stop nvidia-dcgm-exporter\.service`), regexMatch(`^systemctl stop nvidia-dcgm\.service`)) {
		t.Errorf("exporter stop did not precede dcgm stop")
	}
	if !fixture.before(t, regexMatch(`^systemctl stop nvidia-dcgm\.service`), regexMatch(`^fuser -v /dev/nvidia`)) {
		t.Errorf("dcgm stop did not precede fuser")
	}
	if fixture.hasCall(t, regexMatch(`^systemctl start nvidia-dcgm`)) {
		t.Errorf("restarted dcgm unit")
	}
}

func TestDriverRepoArm64(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Uname:  &deploytest.UnameScenario{Machine: "aarch64", Release: "5.10.240-217.935.amzn2.aarch64"},
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`dnf config-manager --add-repo .*amzn2023/sbsa/cuda-amzn2023`)) {
		t.Errorf("missing arm64 repo")
	}
	if !fixture.hasCall(t, regexMatch(`rpm --import .*amzn2023/sbsa/D42D0685`)) {
		t.Errorf("missing arm64 key")
	}
	if !fixture.before(t, regexMatch(`dnf config-manager --add-repo`), regexMatch(`^dnf install .*--downloadonly`)) {
		t.Errorf("repo not configured before staging")
	}
}

func TestDriverStageAndOfflineFlags(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	checks := []string{
		`^dnf install .*--downloadonly.*--disableexcludes=all`,
		`^dnf install .*--downloadonly.*--destdir`,
		`^dnf install .*--allowerasing.*--disableexcludes=all`,
		`^dnf install .*--allowerasing.*--disablerepo=\*`,
		`^dnf install .*--allowerasing.*stage.*\.rpm`,
	}
	for _, pattern := range checks {
		if !fixture.hasCall(t, regexMatch(pattern)) {
			t.Errorf("missing %s", pattern)
		}
	}
	if fixture.hasCall(t, regexMatch(`^dnf download`)) {
		t.Errorf("used legacy dnf download")
	}
	matches, _ := filepath.Glob(filepath.Join(fixture.stageDir, "nvidia-driver-cuda-*.rpm"))
	if len(matches) == 0 {
		t.Errorf("full closure not left in stage")
	}
}

func TestDriverLoadedVersionMismatchReloads(t *testing.T) {
	proc := "595.112.07"
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: floorDriver, RPMInstalled: true, ProcVersion: &proc},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	content, err := os.ReadFile(fixture.procFile)
	if err != nil {
		t.Fatalf("read proc: %v", err)
	}
	if !strings.Contains(string(content), floorDriver) {
		t.Errorf("proc not updated: %s", content)
	}
}

func TestDriverVerifyUsesProc(t *testing.T) {
	proc := "595.112.07"
	stuck := true
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:    floorDriver,
			RPMInstalled:     true,
			ProcVersion:      &proc,
			ProcVersionStuck: stuck,
			SmiExitCode:      1,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	lower := strings.ToLower(result.Stderr + result.Stdout)
	if !strings.Contains(lower, "verify") && !strings.Contains(lower, "below") && !strings.Contains(lower, "proc") {
		t.Errorf("missing verify diagnostic: %s", result.Stderr)
	}
	if strings.Contains(strings.ToLower(result.Stdout), "at or above") {
		t.Errorf("printed success line")
	}
}

func TestDriverDiskFloorProcAbsentReloadFails(t *testing.T) {
	version := ""
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:   floorDriver,
			RPMInstalled:    true,
			ProcVersion:     &version,
			SmiExitCode:     1,
			ModprobeExitCode: 1,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !fixture.hasCall(t, regexMatch(`^depmod -a`)) {
		t.Errorf("did not run depmod")
	}
	if !fixture.hasCall(t, regexMatch(`^modprobe nvidia$`)) {
		t.Errorf("did not attempt load")
	}
	lower := strings.ToLower(result.Stderr + result.Stdout)
	if !strings.Contains(lower, "verify") && !strings.Contains(lower, "load") {
		t.Errorf("missing verify/load diagnostic: %s", result.Stderr)
	}
	if strings.Contains(lower, "nothing to do") {
		t.Errorf("took no-op shortcut")
	}
}

func TestDriverFullRmmodOrder(t *testing.T) {
	modules := []string{"nvidia_uvm", "nvidia_fs", "gdrdrv", "efa_nv_peermem", "nvidia_drm", "nvidia_modeset", "nvidia"}
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, Modules: modules},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	order := []struct {
		name  string
		first func(string) bool
		next  func(string) bool
	}{
		{"uvm before nvidia", suffixMatch("modprobe -r nvidia_uvm"), suffixMatch("modprobe -r nvidia")},
		{"drm before modeset", suffixMatch("modprobe -r nvidia_drm"), suffixMatch("modprobe -r nvidia_modeset")},
		{"modeset before nvidia", suffixMatch("modprobe -r nvidia_modeset"), suffixMatch("modprobe -r nvidia")},
	}
	for _, check := range order {
		if !fixture.before(t, check.first, check.next) {
			t.Errorf("ordering failed: %s", check.name)
		}
	}
	for _, module := range []string{"nvidia_fs", "gdrdrv", "efa_nv_peermem"} {
		if !fixture.hasCall(t, suffixMatch("modprobe -r "+module)) {
			t.Errorf("did not unload %s", module)
		}
	}
	if !fixture.hasCall(t, suffixMatch("modprobe nvidia_uvm")) {
		t.Errorf("did not reload nvidia_uvm")
	}
}

func TestDriverDKMSStaleCleanup(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "595.112.07",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSStatus:          "nvidia-open/595.112.07, 5.10.240, x86_64: installed",
		},
	})
	if err := os.WriteFile(fixture.marker, []byte(""), 0o644); err == nil {
		_ = os.Remove(fixture.marker)
	}
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^dkms remove nvidia-open/595\.112\.07 --all`)) {
		t.Errorf("did not remove stale dkms build; calls=%v", fixture.callLines(t))
	}
	if fixture.hasCall(t, regexMatch(`^dkms remove nvidia-open/620`)) {
		t.Errorf("removed target 620 build")
	}
	if !fixture.before(t, regexMatch(`^dkms remove nvidia-open/595`), regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("dkms remove did not precede install")
	}
	if !fixture.before(t, regexMatch(`^dkms remove nvidia-open/595`), regexMatch(`^depmod -a`)) {
		t.Errorf("dkms remove did not precede depmod")
	}
}

func TestDriverDKMSStaleCleanupPreservesTarget(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           "595.112.07",
			RPMInstalled:            true,
			KernelModuleVariant:     "dkms",
			DKMSRPMPresent:          true,
			DKMSPayload:             true,
			DNFDKMSInstallRegisters: true,
			DKMSStatus:              "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed\nnvidia-open/620.70.06, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^dkms remove nvidia-open/595\.112\.07 --all`)) {
		t.Errorf("did not remove stale build")
	}
	if fixture.hasCall(t, regexMatch(`^dkms remove (nvidia|nvidia-open)/620`)) {
		t.Errorf("removed staged 620 build")
	}
}

func (fixture *driverFixture) writeMarker(t *testing.T, content string) {
	t.Helper()
	writeDriverFile(t, fixture.marker, content, 0o644)
}

func (fixture *driverFixture) markerPresent() bool {
	_, err := os.Stat(fixture.marker)
	return err == nil
}

func (fixture *driverFixture) setDNFExit(t *testing.T, code int) {
	t.Helper()
	scenario := fixture.scenario
	driver := *scenario.Driver
	driver.DNFExitCode = code
	scenario.Driver = &driver
	fixture.scenario = scenario
	if err := fixture.session.WriteScenario(scenario); err != nil {
		t.Fatalf("WriteScenario: %v", err)
	}
}

func TestDriverOnDiskUVMMismatchFailsClosed(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "595.112.07",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			UVMVersionOverride:  "595.112.07",
			DKMSStatus:          "nvidia-open/620.70.06, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	stderr := result.Stderr
	if !strings.Contains(stderr, "nvidia-uvm") || !strings.Contains(stderr, "595.112.07") || !strings.Contains(stderr, floorDriver) {
		t.Errorf("missing uvm/version details: %s", stderr)
	}
	if !strings.Contains(stderr, "[kernel-module]") {
		t.Errorf("missing [kernel-module]: %s", stderr)
	}
	if fixture.hasCall(t, suffixMatch("modprobe -r nvidia")) {
		t.Errorf("unloaded old driver")
	}
	if !fixture.markerPresent() {
		t.Errorf("marker not left for rerun")
	}
	if strings.Contains(result.Stdout, "at or above") {
		t.Errorf("printed success")
	}
}

func TestDriverLoadedFloorStaleUVMRepairs(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           floorDriver,
			RPMInstalled:            true,
			KernelModuleVariant:     "dkms",
			DKMSRPMPresent:          true,
			DKMSPayload:             true,
			DNFDKMSInstallRegisters: true,
			StaleUVMVersion:         "595.112.07",
			DKMSStatus:              "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:        boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if strings.Contains(strings.ToLower(result.Stdout), "nothing to do") {
		t.Errorf("short-circuited instead of repairing")
	}
	if !fixture.hasCall(t, regexMatch(`^dkms remove nvidia-open/595\.112\.07 --all`)) {
		t.Errorf("did not remove stale dkms build")
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("did not reinstall closure")
	}
	if fixture.hasCall(t, regexMatch(`^dkms remove (nvidia|nvidia-open)/620`)) {
		t.Errorf("removed 620 build")
	}
	if fixture.hasCall(t, suffixMatch("modprobe -r nvidia")) {
		t.Errorf("unloaded matching driver")
	}
	if !fixture.hasCall(t, suffixMatch("modprobe nvidia_uvm")) {
		t.Errorf("did not load nvidia_uvm")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left behind")
	}
}

func TestDriverLoadedFloorStaleUVMFailsLoud(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           floorDriver,
			RPMInstalled:            true,
			KernelModuleVariant:     "dkms",
			DKMSRPMPresent:          true,
			DKMSPayload:             true,
			DNFDKMSInstallRegisters: true,
			UVMVersionOverride:      "595.112.07",
			DKMSStatus:              "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:        boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if strings.Contains(strings.ToLower(result.Stdout), "nothing to do") {
		t.Errorf("short-circuited")
	}
	if !strings.Contains(result.Stderr, "nvidia-uvm") || !strings.Contains(result.Stderr, "595.112.07") || !strings.Contains(result.Stderr, floorDriver) {
		t.Errorf("missing uvm details: %s", result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("did not enter repair")
	}
	if fixture.hasCall(t, suffixMatch("modprobe -r nvidia")) {
		t.Errorf("unloaded old driver")
	}
	if !fixture.markerPresent() {
		t.Errorf("marker missing")
	}
	if strings.Contains(result.Stdout, "at or above") {
		t.Errorf("printed success")
	}
}

func TestDriverLoadedFloorConsistentNoop(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion: floorDriver,
			RPMInstalled:  true,
			Modules:       []string{"nvidia", "nvidia_uvm"},
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(strings.ToLower(result.Stdout), "nothing to do") {
		t.Errorf("missing nothing-to-do: %s", result.Stdout)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install`)) {
		t.Errorf("ran dnf on noop")
	}
	if fixture.hasCall(t, regexMatch(`^modprobe -r`)) {
		t.Errorf("unloaded on noop")
	}
}

func TestDriverResumeAtFloorLoadsMissingUVM(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: floorDriver, RPMInstalled: true, Modules: []string{"nvidia"}},
	})
	fixture.writeMarker(t, "driver upgrade in progress: test\nfabricmanager_was_active=0\nfabricmanager_pkg_staged=0\npersistenced_was_active=1\n")
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, suffixMatch("modprobe nvidia_uvm")) {
		t.Errorf("did not load nvidia_uvm")
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
	if fixture.markerPresent() {
		t.Errorf("marker not removed")
	}
}

func TestDriverKmodNeverInvokesDKMS(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "595.112.07", RPMInstalled: true, KernelModuleVariant: "kmod"},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dkms `)) {
		t.Errorf("kmod host invoked dkms")
	}
}

func TestDriverLoadsUVMAfterNvidia(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.before(t, suffixMatch("modprobe nvidia"), suffixMatch("modprobe nvidia_uvm")) {
		t.Errorf("nvidia_uvm not loaded after nvidia")
	}
}

func TestDriverResumeMarkerCompletesUpgrade(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	fixture.writeMarker(t, "")
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("did not complete upgrade")
	}
	if fixture.markerPresent() {
		t.Errorf("marker not removed")
	}
}

func TestDriverFabricmanagerAbsentDoesNotBlock(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: "",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-open-3:"+floorDriver+"-1.el9")) {
		t.Errorf("did not stage required nevra")
	}
	if fixture.hasCall(t, stageTokenMatch("nvidia-fabricmanager-620")) {
		t.Errorf("staged absent optional")
	}
	if !strings.Contains(strings.ToLower(result.Stderr), "fabricmanager") {
		t.Errorf("missing warning: %s", result.Stderr)
	}
	if !fixture.before(t, regexMatch(`^dnf install .*--downloadonly`), regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("stage not before install")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverFabricmanagerAvailableIncluded(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-fabricmanager-"+floorDriver)) {
		t.Errorf("did not stage resolved token")
	}
	if strings.Contains(strings.ToLower(result.Stderr), "omit") || strings.Contains(strings.ToLower(result.Stderr), "skip") {
		t.Errorf("unexpected omission warning: %s", result.Stderr)
	}
}

func stageTokenMatch(token string) func(string) bool {
	return func(line string) bool {
		return stageDownloadonly(line) && strings.Contains(line, token)
	}
}

func TestDriverPersistencedRepoqueryAvailable(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			UnitOwnerPersistenced:  "",
			RepoqueryPersistenced:  floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(true),
			PersistencedActive:     boolPtr(true),
			FabricmanagerUnit:      false,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-persistenced-"+floorDriver)) {
		t.Errorf("persistenced not staged")
	}
	if !fixture.hasCall(t, regexMatch(`^dnf .*repoquery .*nvidia-persistenced-`+regexp.QuoteMeta(floorDriver))) {
		t.Errorf("persistenced not repoqueried")
	}
}

func TestDriverPersistencedRepoqueryAbsentWarns(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:         "610.0.0",
			RPMInstalled:          true,
			UnitOwnerPersistenced: "",
			RepoqueryPersistenced: "",
			PersistencedUnit:      boolPtr(true),
			PersistencedActive:    boolPtr(true),
			FabricmanagerUnit:     false,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(strings.ToLower(result.Stderr), "persistenced") {
		t.Errorf("missing warning: %s", result.Stderr)
	}
	if fixture.hasCall(t, stageTokenMatch("nvidia-persistenced-620")) {
		t.Errorf("fabricated persistenced package")
	}
}

func TestDriverRepoqueryFailureOmitsOptional(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			RepoqueryExitCode:      1,
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-open-3:"+floorDriver+"-1.el9")) {
		t.Errorf("required nevra not staged")
	}
	if fixture.hasCall(t, stageTokenMatch("nvidia-fabricmanager-620")) {
		t.Errorf("optional staged despite repoquery failure")
	}
	if result.Stderr == "" {
		t.Errorf("missing omission warning")
	}
}

func TestDriverNoOptionalUnitsNoQueries(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:     "610.0.0",
			RPMInstalled:      true,
			PersistencedUnit:  boolPtr(false),
			FabricmanagerUnit: false,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^rpm -qf`)) {
		t.Errorf("queried rpm -qf")
	}
	if fixture.hasCall(t, regexMatch(`repoquery`)) {
		t.Errorf("ran repoquery")
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--downloadonly.*(fabricmanager|persistenced)`)) {
		t.Errorf("staged optional package")
	}
}

func TestDriverFabricmanagerUnitAbsentShortCircuits(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      false,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^systemctl show .*fabricmanager`)) {
		t.Errorf("showed absent unit fragment")
	}
	if fixture.hasCall(t, regexMatch(`^rpm -qf`)) || fixture.hasCall(t, regexMatch(`repoquery`)) {
		t.Errorf("queried optional packages for absent unit")
	}
	if fixture.hasCall(t, stageTokenMatch("nvidia-fabricmanager")) {
		t.Errorf("staged fabricmanager")
	}
}

func TestDriverRepoqueryAmbiguousOmitsOptional(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: "595.112.07-1.el9\n" + floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, stageTokenMatch("nvidia-fabricmanager-620")) {
		t.Errorf("staged ambiguous optional")
	}
	if !strings.Contains(strings.ToLower(result.Stderr), "warn") && !strings.Contains(strings.ToLower(result.Stderr), "omit") {
		t.Errorf("missing warning: %s", result.Stderr)
	}
}

func TestDriverRepoqueryFlagShape(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.run(t, "nvidia__optional_unit_packages sudo\n", nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	expected := "dnf -q --disableexcludes=all repoquery --available --qf %{name} %{version}-%{release} %{arch}\\n nvidia-fabricmanager-" + floorDriver
	found := false
	for _, line := range fixture.callLines(t) {
		if strings.Contains(line, expected) {
			found = true
			break
		}
	}
	if !found {
		t.Errorf("missing exact repoquery call; calls=%v", fixture.callLines(t))
	}
}

func boolPtr(value bool) *bool {
	return &value
}

func TestDriverOptionalStdoutStderrSeparation(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: "",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.run(t, "nvidia__optional_unit_packages sudo\n", nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if strings.TrimSpace(result.Stdout) != "" {
		t.Errorf("stdout not empty: %q", result.Stdout)
	}
	lower := strings.ToLower(result.Stderr)
	if !strings.Contains(lower, "warn") && !strings.Contains(lower, "omit") && !strings.Contains(lower, "skip") {
		t.Errorf("stderr missing warning: %q", result.Stderr)
	}
}

func stringPtr(value string) *string {
	return &value
}

func (fixture *driverFixture) driverState(t *testing.T) deploytest.DriverState {
	t.Helper()
	state, err := fixture.session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if state.Driver == nil {
		t.Fatalf("missing driver state")
	}
	return *state.Driver
}

func TestDriverDKMSOnlyClosureSucceeds(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:            "610.0.0",
			RPMInstalled:             true,
			KernelModuleVariant:      "dkms",
			DKMSRPMPresent:           true,
			DKMSPayload:              true,
			DKMSStatus:               "nvidia-open/" + floorDriver + ", 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			FabricmanagerUnit:        false,
			PersistencedUnit:         boolPtr(true),
			PersistencedActive:       boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	for _, pattern := range []string{`^dnf install .*--downloadonly`, `^dnf install .*--allowerasing`, `^depmod -a`, `^modprobe nvidia$`} {
		if !fixture.hasCall(t, regexMatch(pattern)) {
			t.Errorf("missing %s", pattern)
		}
	}
	if !strings.Contains(result.Stdout, floorDriver) {
		t.Errorf("proc output missing floor: %s", result.Stdout)
	}
}

func TestDriverDKMSConfMissingFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSConfMissing:     true,
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") || !strings.Contains(result.Stderr, "dkms.conf") {
		t.Errorf("missing dkms.conf diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverDKMSToolMissingFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSToolMissing:     true,
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") || !strings.Contains(strings.ToLower(result.Stderr), "dkms") {
		t.Errorf("missing dkms diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
}

func TestDriverDKMSStagedToolAccepted(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			StageIncludeDKMS:    true,
			DKMSStatus:          "nvidia-open/" + floorDriver + ", 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:    boolPtr(true),
			PersistencedActive:  boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	matches, _ := filepath.Glob(filepath.Join(fixture.stageDir, "dkms-*.rpm"))
	if len(matches) == 0 {
		t.Errorf("dkms rpm not staged")
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("offline install did not run")
	}
	status := fixture.lastCallIndex(t, regexMatch(`^dkms status$`))
	install := fixture.callIndex(t, regexMatch(`^dnf install .*--allowerasing`))
	if status < 0 || install < 0 || status < install {
		t.Errorf("dkms status not after install: status=%d install=%d", status, install)
	}
}

func TestDriverKernelHeadersMissingFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			KernelHeadersMissing: true,
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") || !regexMatch(`kernel-(headers|devel)`)(result.Stderr) {
		t.Errorf("missing kernel headers diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowing`)) || fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
}

func TestDriverKernelPrereqInstalledPasses(t *testing.T) {
	for _, flavor := range []string{"al2023", "legacy"} {
		t.Run(flavor, func(t *testing.T) {
			fixture := newDriverFixture(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{
					DriverVersion:                "610.0.0",
					RPMInstalled:                 true,
					KernelModuleVariant:          "dkms",
					DKMSRPMPresent:               true,
					DKMSPayload:                  true,
					KernelPrereqFlavor:           flavor,
					KernelPrereqPackageInstalled: boolPtr(true),
					KernelBuildTreePresent:       boolPtr(true),
					DKMSStatus:                   "nvidia-open/" + floorDriver + ", 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
					PersistencedUnit:             boolPtr(true),
					PersistencedActive:           boolPtr(true),
				},
			})
			result := fixture.runMain(t)
			if result.ExitCode != 0 {
				t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
			}
			if fixture.hasCall(t, regexMatch(`^dnf install .*kernel[^ ]*-(devel|headers)-`)) {
				t.Errorf("installed kernel prerequisites")
			}
		})
	}
}

func TestDriverKernelPrereqBuildTreeOnlyPasses(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:                "610.0.0",
			RPMInstalled:                 true,
			KernelModuleVariant:          "dkms",
			DKMSRPMPresent:               true,
			DKMSPayload:                  true,
			KernelPrereqFlavor:           "legacy",
			KernelPrereqPackageInstalled: boolPtr(false),
			KernelBuildTreePresent:       boolPtr(true),
			DKMSStatus:                   "nvidia-open/" + floorDriver + ", 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:             boolPtr(true),
			PersistencedActive:           boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*kernel[^ ]*-(devel|headers)-`)) {
		t.Errorf("installed kernel prerequisites")
	}
}

func TestDriverKernelPrereqStagedAL2023Installs(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:                "610.0.0",
			RPMInstalled:                 true,
			KernelModuleVariant:          "dkms",
			DKMSRPMPresent:               true,
			DKMSPayload:                  true,
			KernelPrereqFlavor:           "al2023",
			KernelPrereqPackageInstalled: boolPtr(false),
			KernelBuildTreePresent:       boolPtr(false),
			StageIncludeKernelPrereqs:    true,
			DKMSStatus:                   "nvidia-open/" + floorDriver + ", 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:             boolPtr(true),
			PersistencedActive:           boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install -y --disableexcludes=all .*kernel6\.12-devel-`)) {
		t.Errorf("did not install devel rpm")
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install -y --disableexcludes=all .*kernel6\.12-headers-`)) {
		t.Errorf("did not install headers rpm")
	}
	state := fixture.driverState(t)
	if !state.KernelDevel || !state.KernelHeaders {
		t.Errorf("kernel prereqs not installed: %+v", state)
	}
	if !fixture.before(t, regexMatch(`^dnf install -y --disableexcludes=all .*kernel6\.12-devel-`), regexMatch(`^dkms (build|install)`)) {
		t.Errorf("prereq install did not precede build")
	}
}

func TestDriverKernelPrereqMissingFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:                "610.0.0",
			RPMInstalled:                 true,
			KernelModuleVariant:          "dkms",
			DKMSRPMPresent:               true,
			DKMSPayload:                  true,
			KernelPrereqFlavor:           "al2023",
			KernelPrereqPackageInstalled: boolPtr(false),
			KernelBuildTreePresent:       boolPtr(false),
			PersistencedUnit:             boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 1 {
		t.Fatalf("expected exit 1, got %d stderr=%s", result.ExitCode, result.Stderr)
	}
	for _, token := range []string{"[kernel-module]", "kernel-devel-", "kernel6.12-devel-", "kernel-headers-", "kernel6.12-headers-"} {
		if !strings.Contains(result.Stderr, token) {
			t.Errorf("missing %s in stderr: %s", token, result.Stderr)
		}
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverKernelPrereqStageClosureIncludesSpecs(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:                "610.0.0",
			RPMInstalled:                 true,
			KernelModuleVariant:          "dkms",
			DKMSRPMPresent:               true,
			DKMSPayload:                  true,
			KernelPrereqFlavor:           "al2023",
			KernelPrereqPackageInstalled: boolPtr(false),
			KernelBuildTreePresent:       boolPtr(false),
			StageIncludeKernelPrereqs:    true,
			RepoqueryKernel612Devel:      "6.12.0-1.amzn2023",
			RepoqueryKernel612Headers:    "6.12.0-1.amzn2023",
		},
	})
	fixture.env["NVIDIA_STAGE_ONLY"] = "1"
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	for _, token := range []string{"kernel6.12-devel-6.12.0-1.amzn2023", "kernel6.12-headers-6.12.0-1.amzn2023"} {
		if fixture.callCount(t, stageTokenMatch(token)) != 1 {
			t.Errorf("token %s staged %d times", token, fixture.callCount(t, stageTokenMatch(token)))
		}
	}
	for _, pattern := range []string{"kernel6.12-devel-*.rpm", "kernel6.12-headers-*.rpm"} {
		matches, _ := filepath.Glob(filepath.Join(fixture.stageDir, pattern))
		if len(matches) != 1 {
			t.Errorf("expected one %s, got %v", pattern, matches)
		}
	}
}

func TestDriverDKMSBuildProofFailureIncludesOutput(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSBuildExitCode:   1,
			DKMSBuildStdout:     "make: *** [Makefile:42: modules] Error 2",
			DKMSBuildStderr:     "Error! Bad return status for module build on kernel",
			DKMSMakeLog:         "cc1: fatal error: nvidia-uvm.o: No such file or directory",
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !fixture.hasCall(t, regexMatch(`^dkms (build|install)`)) {
		t.Errorf("build not attempted")
	}
	for _, fragment := range []string{
		"[kernel-module]",
		"make: *** [Makefile:42: modules] Error 2",
		"Error! Bad return status for module build",
		"cc1: fatal error: nvidia-uvm.o",
	} {
		if !strings.Contains(result.Stderr, fragment) {
			t.Errorf("missing %q in stderr: %s", fragment, result.Stderr)
		}
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
}

func TestDriverDKMSAddOutputTokenClean(t *testing.T) {
	for _, layout := range []string{"nvidia", "nvidia-open"} {
		t.Run(layout, func(t *testing.T) {
			fixture := newDriverFixture(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{
					DKMSPayload:         true,
					DKMSSourceLayout:    layout,
					PersistencedUnit:    boolPtr(false),
				},
			})
			dir := filepath.Join(fixture.runRoot, "dkmssrc")
			writeDriverFile(t, filepath.Join(dir, "kmod-nvidia-open-dkms-"+floorDriver+".x86_64.rpm"), "", 0o644)
			result := fixture.run(t, "token=\"$(nvidia__register_dkms_source sudo \""+dir+"\" 2>\""+filepath.Join(fixture.runRoot, "err")+"\")\"\nprintf 'TOKEN=%s\\n' \"$token\"\nnvidia__prove_dkms_build sudo \"$token\"\n", nil)
			if result.ExitCode != 0 {
				t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
			}
			want := "TOKEN=" + layout + "/" + floorDriver
			if !strings.Contains(result.Stdout, want) {
				t.Errorf("token mismatch: %q, want %q", result.Stdout, want)
			}
			if !fixture.hasCall(t, regexMatch(`^dkms build `+regexp.QuoteMeta(layout)+`/`+regexp.QuoteMeta(floorDriver)+` `)) {
				t.Errorf("missing dkms build call; calls=%v", fixture.callLines(t))
			}
		})
	}
}

func TestDriverDKMSMalformedTokenFailsClosed(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
	})
	result := fixture.run(t, "nvidia__prove_dkms_build sudo $'nvidia/"+floorDriver+"\\nCreating symlink /var/lib/dkms/nvidia/source'\n", nil)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") || !strings.Contains(result.Stderr, "malformed DKMS token") {
		t.Errorf("missing malformed token diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dkms (add|build) `)) {
		t.Errorf("ran dkms on malformed token")
	}
}

func TestDriverDKMSSourceRegistrationBeforeBuild(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           "610.0.0",
			RPMInstalled:            true,
			KernelModuleVariant:     "dkms",
			DKMSRPMPresent:          true,
			DKMSPayload:             true,
			DKMSToolMissing:         true,
			StageIncludeBuildPrereqs: true,
			KernelDevelMissing:      true,
			KernelHeadersMissing:    true,
			DNFDKMSInstallRegisters: true,
			DKMSStatus:              "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:        boolPtr(true),
			PersistencedActive:      boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	state := fixture.driverState(t)
	if !state.DKMSToolPresent || !state.KernelDevel || !state.KernelHeaders {
		t.Errorf("prerequisites not installed: %+v", state)
	}
	for _, pair := range []struct{ first, next string }{
		{`^dnf install .*dkms-`, `^dkms build `},
		{`^dnf install .*kernel-devel-`, `^dkms build `},
		{`^dnf install .*kernel-headers-`, `^dkms build `},
		{`^dnf install .*kernel-devel-`, `^rpm2cpio `},
	} {
		if !fixture.before(t, regexMatch(pair.first), regexMatch(pair.next)) {
			t.Errorf("ordering failed: %s before %s", pair.first, pair.next)
		}
	}
	if !fixture.hasCall(t, regexMatch(`^dkms add nvidia-open/`+regexp.QuoteMeta(floorDriver)+`$`)) {
		t.Errorf("did not register dkms source; calls=%v", fixture.callLines(t))
	}
	if !fixture.before(t, regexMatch(`^dkms add nvidia-open/`+regexp.QuoteMeta(floorDriver)+`$`), regexMatch(`^dkms build nvidia-open/`+regexp.QuoteMeta(floorDriver))) {
		t.Errorf("build did not follow add")
	}
	srcDir := filepath.Join(fixture.dkmsSrc, "nvidia-open-"+floorDriver)
	if _, err := os.Stat(filepath.Join(srcDir, "dkms.conf")); err != nil {
		t.Errorf("source tree missing: %v", err)
	}
}

func TestDriverDKMSSourceLayoutIdentity(t *testing.T) {
	cases := []struct {
		name          string
		layout        string
		packageName   *string
		statusPrefix  string
		wantIdentity  string
		wantSourceDir string
	}{
		{name: "nvidia", layout: "nvidia", statusPrefix: "nvidia/", wantIdentity: "nvidia/" + floorDriver, wantSourceDir: "nvidia-" + floorDriver},
		{name: "legacy", layout: "nvidia-open", statusPrefix: "nvidia-open/", wantIdentity: "nvidia-open/" + floorDriver, wantSourceDir: "nvidia-open-" + floorDriver},
		{name: "conf override", layout: "nvidia", packageName: stringPtr("nvidia-open"), statusPrefix: "nvidia-open/", wantIdentity: "nvidia-open/" + floorDriver, wantSourceDir: "nvidia-open-" + floorDriver},
	}
	for _, testCase := range cases {
		t.Run(testCase.name, func(t *testing.T) {
			fixture := newDriverFixture(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{
					DriverVersion:           "610.0.0",
					RPMInstalled:            true,
					KernelModuleVariant:     "dkms",
					DKMSRPMPresent:          true,
					DKMSPayload:             true,
					DKMSSourceLayout:        testCase.layout,
					DKMSPackageName:         testCase.packageName,
					DNFDKMSInstallRegisters: true,
					DKMSStatus:              testCase.statusPrefix + "595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
					PersistencedUnit:        boolPtr(true),
					PersistencedActive:      boolPtr(true),
				},
			})
			result := fixture.runMain(t)
			if result.ExitCode != 0 {
				t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
			}
			identity := regexp.QuoteMeta(testCase.wantIdentity)
			if !fixture.hasCall(t, regexMatch(`^dkms add `+identity+`$`)) {
				t.Errorf("did not register %s; calls=%v", testCase.wantIdentity, fixture.callLines(t))
			}
			if !fixture.hasCall(t, regexMatch(`^dkms build `+identity+`( |$)`)) {
				t.Errorf("did not build %s", testCase.wantIdentity)
			}
			srcDir := filepath.Join(fixture.dkmsSrc, testCase.wantSourceDir)
			content, err := os.ReadFile(filepath.Join(srcDir, "dkms.conf"))
			if err != nil {
				t.Fatalf("read dkms.conf: %v", err)
			}
			pkgName := testCase.layout
			if testCase.packageName != nil {
				pkgName = *testCase.packageName
			}
			if !strings.Contains(string(content), `PACKAGE_NAME="`+pkgName+`"`) {
				t.Errorf("dkms.conf missing package name %s: %s", pkgName, content)
			}
		})
	}
}

func TestDriverDKMSCleanupExtractFailureUsesSudoCleanup(t *testing.T) {
	empty := ""
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSSourceLayout:    "nvidia",
			DKMSPackageName:     &empty,
			DKMSCleanupExitCode: 13,
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") {
		t.Errorf("missing [kernel-module]: %s", result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^sudo rm -rf `)) {
		t.Errorf("no sudo rm -rf")
	}
	if strings.Contains(result.Stderr, "Permission denied") {
		t.Errorf("unexpected permission error: %s", result.Stderr)
	}
}

func TestDriverDKMSExtractPermissionsNormalized(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           "610.0.0",
			RPMInstalled:            true,
			KernelModuleVariant:     "dkms",
			DKMSRPMPresent:          true,
			DKMSPayload:             true,
			DKMSSourceLayout:        "nvidia",
			DKMSExtractMode:         "000",
			DNFDKMSInstallRegisters: true,
			DKMSStatus:              "nvidia/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:        boolPtr(true),
			PersistencedActive:      boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^sudo chmod -R a\+rX `)) {
		t.Errorf("normalization not attempted")
	}
}

func TestDriverDKMSExtractChmodFailureCleansUp(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSSourceLayout:    "nvidia",
			DKMSExtractMode:     "000",
			DKMSChmodExitCode:   17,
			PersistencedUnit:    boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") || !strings.Contains(result.Stderr, "could not make the extracted DKMS source readable") {
		t.Errorf("missing normalization diagnostic: %s", result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^sudo chmod -R a\+rX `)) {
		t.Errorf("normalization not attempted")
	}
	if fixture.hasCall(t, regexMatch(`^dkms (add|build) `)) {
		t.Errorf("ran dkms after chmod failure")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverDKMSVariantDetection(t *testing.T) {
	for _, layout := range []string{"nvidia", "nvidia-open"} {
		t.Run(layout, func(t *testing.T) {
			fixture := newDriverFixture(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{
					DriverVersion:       "610.0.0",
					RPMInstalled:        true,
					KernelModuleVariant: "kmod",
					DKMSStatus:          layout + "/" + floorDriver + ", 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
					PersistencedUnit:    boolPtr(false),
				},
			})
			dir := filepath.Join(fixture.dkmsSrc, layout+"-"+floorDriver)
			writeDriverFile(t, filepath.Join(dir, "dkms.conf"), "PACKAGE_NAME=\""+layout+"\"\nPACKAGE_VERSION=\""+floorDriver+"\"\n", 0o644)
			result := fixture.run(t, "nvidia__kernel_module_variant sudo\n", nil)
			if result.ExitCode != 0 || strings.TrimSpace(result.Stdout) != "dkms" {
				t.Fatalf("variant=%q exit=%d stderr=%s", result.Stdout, result.ExitCode, result.Stderr)
			}
		})
	}
}

func TestDriverPostInstallStatusAcceptsLayouts(t *testing.T) {
	for _, layout := range []string{"nvidia", "nvidia-open"} {
		t.Run(layout, func(t *testing.T) {
			fixture := newDriverFixture(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{
					DriverVersion:           "610.0.0",
					RPMInstalled:            true,
					KernelModuleVariant:     "dkms",
					DKMSRPMPresent:          true,
					DKMSPayload:             true,
					DKMSSourceLayout:        layout,
					DNFDKMSInstallRegisters: true,
					DKMSStatus:              layout + "/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
					PersistencedUnit:        boolPtr(true),
					PersistencedActive:      boolPtr(true),
				},
			})
			result := fixture.runMain(t)
			if result.ExitCode != 0 {
				t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
			}
			status := fixture.lastCallIndex(t, regexMatch(`^dkms status$`))
			install := fixture.callIndex(t, regexMatch(`^dnf install .*--allowerasing`))
			if status < 0 || install < 0 || status < install {
				t.Errorf("dkms status not after install")
			}
		})
	}
}

func TestDriverRunManagedDKMSRemoveFailure(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "595.112.07",
			RunManaged:          true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSRemoveExitCode:  1,
			DKMSStatus:          "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed\nnvidia-open/620.70.06, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:    boolPtr(true),
			PersistencedActive:  boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[dkms]") {
		t.Errorf("missing [dkms]: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^depmod -a`)) {
		t.Errorf("ran depmod")
	}
	if fixture.hasCall(t, regexMatch(`^modprobe -r`)) {
		t.Errorf("unloaded module")
	}
}

func TestDriverGSPMissingFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			FirmwareMissing:     true,
			PersistencedUnit:    boolPtr(true),
			PersistencedActive:  boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") {
		t.Errorf("missing [kernel-module]: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) {
		t.Errorf("ran uninstall")
	}
}

func TestDriverStaleDKMSRemovedBeforeModinfoGate(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "595.112.07",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSStatus:          "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed\nnvidia-open/620.70.06, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:    boolPtr(true),
			PersistencedActive:  boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.before(t, regexMatch(`^dkms remove nvidia-open/595`), regexMatch(`^modinfo -k`)) {
		t.Errorf("dkms remove not before modinfo")
	}
	if !fixture.before(t, regexMatch(`^depmod -a`), regexMatch(`^modinfo -k`)) {
		t.Errorf("depmod not before modinfo")
	}
}

func TestDriverModinfoVersionUsesPrivilegedCommand(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       floorDriver,
			RPMInstalled:        true,
			ModinfoRequiresRoot: true,
		},
	})
	result := fixture.run(t, "nvidia__modinfo_version\n", nil)
	if result.ExitCode != 0 || strings.TrimSpace(result.Stdout) != floorDriver {
		t.Fatalf("version=%q exit=%d stderr=%s", result.Stdout, result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^sudo modinfo -F version nvidia$`)) {
		t.Errorf("no sudo modinfo call; calls=%v", fixture.callLines(t))
	}
}

func TestDriverPreUnloadPrivilegedModinfo(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "595.112.07",
			RPMInstalled:        true,
			ModinfoRequiresRoot: true,
			PersistencedUnit:    boolPtr(true),
			PersistencedActive:  boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^modprobe -r nvidia$`)) {
		t.Errorf("did not unload old modules")
	}
	if !fixture.before(t, regexMatch(`^sudo modinfo -k .* -F version nvidia`), regexMatch(`^modprobe -r nvidia$`)) {
		t.Errorf("version probe did not precede unload")
	}
	if !fixture.hasCall(t, regexMatch(`^sudo modinfo -k .* -n nvidia`)) {
		t.Errorf("missing privileged modinfo -n")
	}
}

func TestDriverModuleIndexNormalized(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      "595.112.07",
			RPMInstalled:       true,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(true),
		},
	})
	indexDir := filepath.Join(fixture.runRoot, "modules", "5.10.240-217.935.amzn2.x86_64")
	writeDriverFile(t, filepath.Join(indexDir, "modules.dep"), "", 0o600)
	writeDriverFile(t, filepath.Join(indexDir, "modules.dep.bin"), "", 0o600)
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.before(t, regexMatch(`^depmod -a`), regexMatch(`chmod 0644 .*modules\.dep$`)) {
		t.Errorf("modules.dep chmod not after depmod")
	}
	for _, name := range []string{"modules.dep", "modules.dep.bin"} {
		info, err := os.Stat(filepath.Join(indexDir, name))
		if err != nil {
			t.Fatalf("stat %s: %v", name, err)
		}
		if info.Mode().Perm() != 0o644 {
			t.Errorf("%s mode %o, want 644", name, info.Mode().Perm())
		}
	}
}

func TestDriverMissingModuleFailsClosed(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      "595.112.07",
			RPMInstalled:       true,
			ModinfoMissing:     true,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") {
		t.Errorf("missing [kernel-module]: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^modprobe -r nvidia$`)) {
		t.Errorf("unloaded old graph")
	}
}

func TestDriverPostInstallModuleMissing(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "595.112.07",
			RPMInstalled:        true,
			KernelModuleVariant: "dkms",
			DKMSRPMPresent:      true,
			DKMSPayload:         true,
			DKMSStatus:          "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:    boolPtr(true),
			PersistencedActive:  boolPtr(true),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[kernel-module]") {
		t.Errorf("missing [kernel-module]: %s", result.Stderr)
	}
	if !fixture.markerPresent() {
		t.Errorf("marker missing")
	}
	if !fixture.before(t, regexMatch(`^dkms remove nvidia-open/595`), regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("stale dkms not removed before install")
	}
}

func TestDriverStageDirModeAndReadable(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.run(t, "umask 077; nvidia_ensure_driver_floor\n", nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	info, err := os.Stat(fixture.stageDir)
	if err != nil {
		t.Fatalf("stat stage: %v", err)
	}
	if info.Mode().Perm() != 0o755 {
		t.Errorf("stage mode %o want 755", info.Mode().Perm())
	}
	parent := filepath.Dir(fixture.stageDir)
	parentInfo, err := os.Stat(parent)
	if err != nil || parentInfo.Mode().Perm()&0o111 == 0 {
		t.Errorf("parent not traversable: %v %v", parentInfo, err)
	}
}

func TestDriverStageMakeReadableHelper(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
	})
	dir := filepath.Join(fixture.runRoot, "leaf")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	if err := os.Chmod(dir, 0o700); err != nil {
		t.Fatalf("chmod: %v", err)
	}
	result := fixture.run(t, "nvidia__stage_make_readable sudo \""+dir+"\"\n", nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	info, err := os.Stat(dir)
	if err != nil {
		t.Fatalf("stat: %v", err)
	}
	if info.Mode().Perm() != 0o755 {
		t.Errorf("leaf mode %o want 755", info.Mode().Perm())
	}
	if !fixture.hasCall(t, regexMatch(`^sudo chmod -R a\+rX`)) {
		t.Errorf("did not forward sudo chmod")
	}
}

func TestDriverAtomicSwapPreservesMode(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	writeDriverFile(t, filepath.Join(fixture.stageDir, "sentinel"), "", 0o644)
	if err := os.Chmod(fixture.stageDir, 0o700); err != nil {
		t.Fatalf("chmod: %v", err)
	}
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	info, err := os.Stat(fixture.stageDir)
	if err != nil {
		t.Fatalf("stat: %v", err)
	}
	if info.Mode().Perm() != 0o755 {
		t.Errorf("stage mode %o want 755", info.Mode().Perm())
	}
	if _, err := os.Stat(filepath.Join(fixture.stageDir, "sentinel")); !os.IsNotExist(err) {
		t.Errorf("sentinel survived")
	}
	if _, err := os.Stat(fixture.stageDir + ".bak"); !os.IsNotExist(err) {
		t.Errorf(".bak survived")
	}
	if matches, _ := filepath.Glob(fixture.stageDir + ".tmp.*"); len(matches) != 0 {
		t.Errorf("temp dirs survived: %v", matches)
	}
}

func TestDriverDNFEmptyFailsClosure(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFEmpty: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	stderr := result.Stderr
	if !strings.Contains(stderr, "[closure]") || !strings.Contains(stderr, fixture.stageDir) {
		t.Errorf("missing closure diagnostic: %s", stderr)
	}
	if fixture.hasCall(t, regexMatch(`^rpm -K`)) {
		t.Errorf("validated signatures on empty stage")
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverStageChmodFailureRemovesTemp(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, ChmodExitCode: 1},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Errorf("missing [closure]: %s", result.Stderr)
	}
	if matches, _ := filepath.Glob(fixture.stageDir + ".tmp.*"); len(matches) != 0 {
		t.Errorf("temp dirs survived: %v", matches)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
}

func TestDriverOptionalDownloadFailureWarnsByName(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:            "610.0.0",
			RPMInstalled:             true,
			FabricmanagerUnit:        false,
			PersistencedUnit:         boolPtr(true),
			PersistencedActive:       boolPtr(true),
			UnitOwnerPersistenced:    "",
			RepoqueryPersistenced:    floorDriver + "-1.el9",
			OptionalDownloadExitCode: 1,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(strings.ToLower(result.Stderr), "persistenced") {
		t.Errorf("missing persistenced warning: %s", result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-open-3:"+floorDriver+"-1.el9")) {
		t.Errorf("required closure missing")
	}
	info, err := os.Stat(fixture.stageDir)
	if err != nil || info.Mode().Perm() != 0o755 {
		t.Errorf("stage mode not 755: %v %v", info, err)
	}
}

func TestDriverFabricmanagerInactiveNotRestarted(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			FabricmanagerActive:    false,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.callCount(t, regexMatch(`^systemctl start nvidia-fabricmanager\.service`)) != 0 {
		t.Errorf("restarted inactive fabricmanager")
	}
}

func TestDriverFabricmanagerActiveRestoredOnce(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			FabricmanagerActive:    true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	count := fixture.callCount(t, regexMatch(`^systemctl start nvidia-fabricmanager\.service`))
	if count != 1 {
		t.Errorf("start count %d want 1", count)
	}
}

func TestDriverFabricmanagerStartFailureNonfatal(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:              "610.0.0",
			RPMInstalled:               true,
			FabricmanagerUnit:          true,
			FabricmanagerActive:        true,
			FabricmanagerStartExitCode: 1,
			UnitOwnerFabricmanager:     "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager:     floorDriver + "-1.el9",
			PersistencedUnit:           boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	lower := strings.ToLower(result.Stderr)
	if !strings.Contains(lower, "warn") || !strings.Contains(lower, "fabricmanager") {
		t.Errorf("missing warning: %s", result.Stderr)
	}
	if !strings.Contains(strings.ToLower(result.Stdout), "at or above") {
		t.Errorf("missing success line: %s", result.Stdout)
	}
}

func TestDriverFabricmanagerActiveButPkgNotStaged(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			FabricmanagerActive:    true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: "",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.callCount(t, regexMatch(`^systemctl start nvidia-fabricmanager\.service`)) != 0 {
		t.Errorf("restarted fabricmanager without staged package")
	}
	lower := strings.ToLower(result.Stderr)
	if !strings.Contains(lower, "warn") || !strings.Contains(lower, "fabricmanager") {
		t.Errorf("missing warning: %s", result.Stderr)
	}
}

func TestDriverPersistencedStartRestoration(t *testing.T) {
	cases := []struct {
		name        string
		active      bool
		startRC     int
		wantStart   int
		wantFailure bool
	}{
		{name: "active restored", active: true, wantStart: 1},
		{name: "inactive untouched", active: false, wantStart: 0},
		{name: "start failure fatal", active: true, startRC: 1, wantStart: 1, wantFailure: true},
	}
	for _, testCase := range cases {
		t.Run(testCase.name, func(t *testing.T) {
			fixture := newDriverFixture(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{
					DriverVersion:             "610.0.0",
					RPMInstalled:              true,
					FabricmanagerUnit:         false,
					PersistencedUnit:          boolPtr(true),
					PersistencedActive:        boolPtr(testCase.active),
					PersistencedStartExitCode: testCase.startRC,
				},
			})
			result := fixture.runMain(t)
			count := fixture.callCount(t, regexMatch(`^systemctl start nvidia-persistenced\.service`))
			if count != testCase.wantStart {
				t.Errorf("start count %d want %d", count, testCase.wantStart)
			}
			if testCase.wantFailure {
				if result.ExitCode == 0 {
					t.Errorf("expected failure")
				}
				if !strings.Contains(result.Stderr, "[verify]") {
					t.Errorf("missing [verify]: %s", result.Stderr)
				}
				if strings.Contains(strings.ToLower(result.Stdout), "at or above") {
					t.Errorf("printed success line")
				}
			} else if result.ExitCode != 0 {
				t.Errorf("exit %d stderr=%s", result.ExitCode, result.Stderr)
			}
		})
	}
}

func TestDriverResumePreservesActiveState(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "610.0.0",
			RPMInstalled:           true,
			FabricmanagerUnit:      true,
			FabricmanagerActive:    true,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: floorDriver + "-1.el9",
			PersistencedUnit:       boolPtr(true),
			PersistencedActive:     boolPtr(false),
		},
	})
	fixture.setDNFExit(t, 1)
	first := fixture.runMain(t)
	if first.ExitCode == 0 {
		t.Fatalf("first run expected failure")
	}
	marker, err := os.ReadFile(fixture.marker)
	if err != nil {
		t.Fatalf("read marker: %v", err)
	}
	text := string(marker)
	if !strings.Contains(strings.ToLower(text), "fabricmanager") || !strings.Contains(strings.ToLower(text), "persistenced") {
		t.Fatalf("marker missing unit state: %s", text)
	}
	fixture.setDNFExit(t, 0)
	second := fixture.runMain(t)
	if second.ExitCode != 0 {
		t.Fatalf("second exit %d stderr=%s", second.ExitCode, second.Stderr)
	}
	if fixture.callCount(t, regexMatch(`^systemctl start nvidia-fabricmanager\.service`)) != 1 {
		t.Errorf("fabricmanager not restored")
	}
	if fixture.callCount(t, regexMatch(`^systemctl start nvidia-persistenced\.service`)) != 0 {
		t.Errorf("inactive persistenced restarted")
	}
}

func TestDriverMarkerWriteFailureAborts(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      "610.0.0",
			RPMInstalled:       true,
			FabricmanagerUnit:  false,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(true),
		},
	})
	blocked := filepath.Join(fixture.runRoot, "blocked")
	writeDriverFile(t, blocked, "", 0o644)
	fixture.env["NVIDIA_RESUME_MARKER"] = filepath.Join(blocked, "state")
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if fixture.hasCall(t, regexMatch(`^systemctl stop`)) {
		t.Errorf("stopped a unit before marker write")
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran offline install")
	}
}

func TestDriverResumeAtFloorShortCircuit(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      floorDriver,
			RPMInstalled:       true,
			FabricmanagerUnit:  false,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(true),
		},
	})
	fixture.writeMarker(t, "")
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install`)) {
		t.Errorf("ran dnf at floor")
	}
	if fixture.callCount(t, regexMatch(`^systemctl start nvidia-persistenced\.service`)) != 1 {
		t.Errorf("did not restore persistenced")
	}
	if fixture.markerPresent() {
		t.Errorf("marker not removed")
	}
}

func TestDriverResumeMarkerAtomicWrite(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      "610.0.0",
			RPMInstalled:       true,
			FabricmanagerUnit:  false,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(true),
		},
	})
	fixture.setDNFExit(t, 1)
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !fixture.hasCall(t, regexMatch(`mktemp .*driver-upgrade\.state\.tmp\.`)) {
		t.Errorf("marker not written via temp file")
	}
	if !fixture.hasCall(t, regexMatch(`^sudo mv -f .*driver-upgrade\.state\.tmp\..* .*driver-upgrade\.state$`)) {
		t.Errorf("marker not atomically renamed; calls=%v", fixture.callLines(t))
	}
	data, err := os.ReadFile(fixture.marker)
	if err != nil {
		t.Fatalf("read marker: %v", err)
	}
	for _, field := range []string{"fabricmanager_was_active=", "fabricmanager_pkg_staged=", "persistenced_was_active="} {
		if !strings.Contains(string(data), field) {
			t.Errorf("marker missing %s: %s", field, data)
		}
	}
}

func TestDriverTruncatedMarkerRestoresPersistenced(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      "610.0.0",
			RPMInstalled:       true,
			FabricmanagerUnit:  false,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(false),
		},
	})
	fixture.writeMarker(t, "driver upgrade in progress: partial\nfabricmanager_was_active=0\n")
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	lower := strings.ToLower(result.Stderr)
	if !strings.Contains(lower, "truncated") && !strings.Contains(lower, "missing fields") {
		t.Errorf("missing truncated marker warning: %s", result.Stderr)
	}
	if fixture.callCount(t, regexMatch(`^systemctl start nvidia-persistenced\.service`)) != 1 {
		t.Errorf("did not conservatively start persistenced")
	}
	if fixture.markerPresent() {
		t.Errorf("marker not removed")
	}
}

func TestDriverResumeOnDiskFloorReloads(t *testing.T) {
	proc := "595.112.07"
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      floorDriver,
			RPMInstalled:       true,
			ProcVersion:        &proc,
			FabricmanagerUnit:  false,
			PersistencedUnit:   boolPtr(true),
			PersistencedActive: boolPtr(false),
		},
	})
	fixture.writeMarker(t, "driver upgrade in progress: test\nfabricmanager_was_active=0\nfabricmanager_pkg_staged=0\npersistenced_was_active=0\n")
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^depmod -a`)) || !fixture.hasCall(t, regexMatch(`^modprobe nvidia$`)) {
		t.Errorf("did not reload module")
	}
	content, err := os.ReadFile(fixture.procFile)
	if err != nil || !strings.Contains(string(content), floorDriver) {
		t.Errorf("proc not updated: %s %v", content, err)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install`)) || fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) {
		t.Errorf("ran destructive driver action on resume")
	}
	if fixture.markerPresent() {
		t.Errorf("marker not removed")
	}
}

func TestDriverVersionlockFailuresAndRestore(t *testing.T) {
	t.Run("backup failure aborts", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{
				VersionlockCopyExitCode: 1,
				PersistencedUnit:        boolPtr(false),
			},
		})
		vl := filepath.Join(fixture.runRoot, "versionlock.list")
		writeDriverFile(t, vl, "nvidia-fabricmanager-595.112.07-1.el9.x86_64\nkeep-this-package\n", 0o644)
		fixture.env["NVIDIA_VERSIONLOCK_FILE"] = vl
		result := fixture.run(t, "nvidia__versionlock_clear sudo\n", nil)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
		if !strings.Contains(result.Stderr, "[closure]") || !strings.Contains(strings.ToLower(result.Stderr), "backup") && !strings.Contains(strings.ToLower(result.Stderr), "back up") {
			t.Errorf("missing backup diagnostic: %s", result.Stderr)
		}
		if matches, _ := filepath.Glob(vl + ".nvidia-upgrade.*"); len(matches) != 0 {
			t.Errorf("backup survived: %v", matches)
		}
	})
	t.Run("write failure restores backup", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{
				VersionlockTeeExitCode: 1,
				PersistencedUnit:       boolPtr(false),
			},
		})
		vl := filepath.Join(fixture.runRoot, "versionlock.list")
		writeDriverFile(t, vl, "nvidia-fabricmanager-595.112.07-1.el9.x86_64\nkeep-this-package\n", 0o644)
		fixture.env["NVIDIA_VERSIONLOCK_FILE"] = vl
		result := fixture.run(t, "nvidia__versionlock_clear sudo\n", nil)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
		if !strings.Contains(result.Stderr, "[closure]") || !regexMatch(`filter|write`)(strings.ToLower(result.Stderr)) {
			t.Errorf("missing write diagnostic: %s", result.Stderr)
		}
		data, err := os.ReadFile(vl)
		if err != nil || !strings.Contains(string(data), "nvidia-fabricmanager-595") {
			t.Errorf("lock not restored: %s %v", data, err)
		}
		if matches, _ := filepath.Glob(vl + ".nvidia-upgrade.*"); len(matches) != 0 {
			t.Errorf("backup survived: %v", matches)
		}
	})
	t.Run("restore semantics", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
		})
		vl := filepath.Join(fixture.runRoot, "versionlock.list")
		writeDriverFile(t, vl, "nvidia-fabricmanager-595.112.07-1.el9.x86_64\nkeep-this-package\n", 0o644)
		fixture.env["NVIDIA_VERSIONLOCK_FILE"] = vl
		result := fixture.run(t, "nvidia__versionlock_clear sudo\nnvidia__versionlock_clear sudo\nnvidia__versionlock_restore\n", nil)
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if matches, _ := filepath.Glob(vl + ".nvidia-upgrade.*"); len(matches) != 0 {
			t.Errorf("backup survived: %v", matches)
		}
		if !fixture.hasCall(t, regexMatch(`^sudo cp -p .*\.nvidia-upgrade\.`)) {
			t.Errorf("restore did not use sudo cp")
		}
		data, err := os.ReadFile(vl)
		if err != nil || !strings.Contains(string(data), "nvidia-fabricmanager-595") {
			t.Errorf("lock not restored: %s %v", data, err)
		}
	})
	t.Run("success leaves no backup", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{
				DriverVersion:          "610.0.0",
				RPMInstalled:           true,
				FabricmanagerUnit:      true,
				FabricmanagerActive:    true,
				UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
				RepoqueryFabricmanager: floorDriver + "-1.el9",
				PersistencedUnit:       boolPtr(false),
			},
		})
		vl := filepath.Join(fixture.runRoot, "versionlock.list")
		writeDriverFile(t, vl, "nvidia-fabricmanager-595.112.07-1.el9.x86_64\nkeep-this-package\n", 0o644)
		fixture.env["NVIDIA_VERSIONLOCK_FILE"] = vl
		result := fixture.runMain(t)
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if matches, _ := filepath.Glob(vl + ".nvidia-upgrade.*"); len(matches) != 0 {
			t.Errorf("backup survived: %v", matches)
		}
		data, err := os.ReadFile(vl)
		if err != nil || !strings.Contains(string(data), "nvidia-fabricmanager-595") {
			t.Errorf("lock not restored: %s %v", data, err)
		}
	})
}

func TestDriverVersionlockRestoredOnValidatorFailure(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           "610.0.0",
			RPMInstalled:            true,
			StageIncludeSelinux:     true,
			SelinuxPayloadHasDriver: true,
			PersistencedUnit:        boolPtr(false),
		},
	})
	vl := filepath.Join(fixture.runRoot, "versionlock.list")
	writeDriverFile(t, vl, "nvidia-fabricmanager-595.112.07-1.el9.x86_64\nkeep-this-package\n", 0o644)
	fixture.env["NVIDIA_VERSIONLOCK_FILE"] = vl
	result := fixture.run(t, "nvidia__stage_closure sudo\n", nil)
	if result.ExitCode != 1 {
		t.Fatalf("expected exit 1, got %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Errorf("missing [closure]: %s", result.Stderr)
	}
	data, err := os.ReadFile(vl)
	if err != nil || !strings.Contains(string(data), "nvidia-fabricmanager-595") || !strings.Contains(string(data), "keep-this-package") {
		t.Errorf("lock not restored: %s %v", data, err)
	}
	if matches, _ := filepath.Glob(vl + ".nvidia-upgrade.*"); len(matches) != 0 {
		t.Errorf("backup survived: %v", matches)
	}
	if fixture.markerPresent() {
		t.Errorf("marker created")
	}
}

func TestDriverDNFLockMetadataDiagnostic(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           "610.0.0",
			RPMInstalled:            true,
			DNFDownloadOnlyExitCode: 1,
			DNFStageStderr:          "Error: failed to synchronize cache for repo: /var/cache/dnf/x86_64.lock is held by another process",
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	stderr := result.Stderr
	if !strings.Contains(stderr, "[closure]") || !strings.Contains(stderr, "failed to synchronize cache") {
		t.Errorf("missing dnf stderr: %s", stderr)
	}
	if !regexMatch(`(?i)lock|metadata`)(stderr) || !regexMatch(`dnf clean metadata|/var/cache/dnf`)(stderr) {
		t.Errorf("missing recovery guidance: %s", stderr)
	}
	if !fixture.hasCall(t, regexMatch(`^dnf install .*--downloadonly.*--setopt=metadata_expire=0`)) {
		t.Errorf("missing metadata_expire flag")
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) || fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) {
		t.Errorf("ran destructive driver action")
	}
}

func TestDriverStageOnlyNoDriverAction(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	fixture.env["NVIDIA_STAGE_ONLY"] = "1"
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(strings.ToLower(result.Stdout), "stage-only") {
		t.Errorf("missing stage-only announcement: %s", result.Stdout)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-open-3:"+floorDriver+"-1.el9")) {
		t.Errorf("did not stage required closure")
	}
	if fixture.hasCall(t, regexMatch(`^systemctl stop`)) || fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) || fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran driver action in stage-only mode")
	}
	if fixture.markerPresent() {
		t.Errorf("marker created")
	}
}

func TestDriverStageLineHasNoEmptyArg(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:     "610.0.0",
			RPMInstalled:      true,
			FabricmanagerUnit: false,
			PersistencedUnit:  boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	lines := fixture.callLines(t)
	stageLine := ""
	for _, line := range lines {
		if stageDownloadonly(line) {
			stageLine = line
			break
		}
	}
	if stageLine == "" {
		t.Fatalf("missing stage line")
	}
	fields := strings.Split(stageLine, " ")
	for _, field := range fields {
		if field == "" {
			t.Errorf("stage line contains empty token: %q", stageLine)
		}
	}
	token := "nvidia-open-3:" + floorDriver + "-1.el9"
	if strings.Count(stageLine, token) != 1 {
		t.Errorf("required token count %d in %q", strings.Count(stageLine, token), stageLine)
	}
	if regexMatch(`fabricmanager|persistenced`)(stageLine) {
		t.Errorf("optional package in stage line: %q", stageLine)
	}
}

func TestDriverFailedStagePreservesState(t *testing.T) {
	t.Run("no previous", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFEmpty: true},
		})
		result := fixture.runMain(t)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
		if !strings.Contains(result.Stderr, "[closure]") {
			t.Errorf("missing [closure]: %s", result.Stderr)
		}
		if _, err := os.Stat(fixture.stageDir); !os.IsNotExist(err) {
			t.Errorf("stage dir left behind")
		}
		if matches, _ := filepath.Glob(fixture.stageDir + ".tmp.*"); len(matches) != 0 {
			t.Errorf("temp dirs left: %v", matches)
		}
	})
	t.Run("previous preserved", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFEmpty: true},
		})
		sentinel := filepath.Join(fixture.stageDir, "previous-rpm.txt")
		writeDriverFile(t, sentinel, "keep", 0o644)
		result := fixture.runMain(t)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
		if !strings.Contains(result.Stderr, "[closure]") {
			t.Errorf("missing [closure]")
		}
		if _, err := os.Stat(sentinel); err != nil {
			t.Errorf("previous stage lost: %v", err)
		}
		if matches, _ := filepath.Glob(fixture.stageDir + ".tmp.*"); len(matches) != 0 {
			t.Errorf("temp dirs left: %v", matches)
		}
		if _, err := os.Stat(fixture.stageDir + ".bak"); !os.IsNotExist(err) {
			t.Errorf(".bak left behind")
		}
	})
}

func TestDriverStageRequiredTokenOnce(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	stageLine := ""
	for _, line := range fixture.callLines(t) {
		if stageDownloadonly(line) {
			stageLine = line
			break
		}
	}
	if stageLine == "" {
		t.Fatalf("missing stage")
	}
	if !strings.Contains(stageLine, "--destdir") || !strings.Contains(stageLine, "--downloadonly") {
		t.Errorf("missing stage flags: %q", stageLine)
	}
	token := "nvidia-open-3:" + floorDriver + "-1.el9"
	if strings.Count(stageLine, token) != 1 {
		t.Errorf("required token appeared %d times", strings.Count(stageLine, token))
	}
	if fixture.hasCall(t, regexMatch(`^dnf download`)) {
		t.Errorf("used legacy dnf download")
	}
}

func stageValidatorFixture(t *testing.T, rpms map[string]deploytest.RPMHeaderOverride) (*driverFixture, string) {
	t.Helper()
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			RPMHeaderOverrides: rpms,
			PersistencedUnit:   boolPtr(false),
		},
	})
	return fixture, fixture.stageDir
}

func writeStageRPM(t *testing.T, dir string, name string) string {
	t.Helper()
	path := filepath.Join(dir, name)
	writeDriverFile(t, path, "", 0o644)
	return path
}

func runStagedValidator(t *testing.T, fixture *driverFixture, machine string) deploytest.RunResult {
	t.Helper()
	if machine == "" {
		return fixture.run(t, "nvidia__assert_staged_versions sudo \"$NVIDIA_STAGE_DIR\"\n", nil)
	}
	return fixture.run(t, "nvidia__assert_staged_versions sudo \"$NVIDIA_STAGE_DIR\" "+machine+"\n", nil)
}

func TestDriverStagedVersionsAllowsSELinuxPolicy(t *testing.T) {
	sel := "nvidia-driver-selinux-0.1-3.el9.noarch.rpm"
	driver := "nvidia-driver-620.70.06-1.el9.x86_64.rpm"
	fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
		sel:    {Name: stringPtr("nvidia-driver-selinux"), Version: stringPtr("0.1")},
		driver: {Name: stringPtr("nvidia-driver"), Version: stringPtr("620.70.06")},
	})
	writeStageRPM(t, dir, sel)
	writeStageRPM(t, dir, driver)
	result := runStagedValidator(t, fixture, "")
	if result.ExitCode != 0 || strings.Contains(result.Stderr, "[closure]") {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.callCount(t, regexMatch(`^rpm -qp --qf %\{NAME\} `+regexp.QuoteMeta(filepath.Join(dir, driver))+`$`)) != 1 {
		t.Errorf("NAME not queried once")
	}
	if fixture.callCount(t, regexMatch(`^rpm -qp --qf %\{VERSION\} `+regexp.QuoteMeta(filepath.Join(dir, driver))+`$`)) != 1 {
		t.Errorf("VERSION not queried once")
	}
}

func TestDriverStagedVersionsRejections(t *testing.T) {
	cases := []struct {
		name     string
		filename string
		override deploytest.RPMHeaderOverride
		machine  string
		pattern  string
	}{
		{
			name:     "non floor driver",
			filename: "nvidia-driver-619.99.99-1.el9.x86_64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver"), Version: stringPtr("619.99.99")},
			pattern:  `619\.99\.99`,
		},
		{
			name:     "non floor kmod",
			filename: "kmod-nvidia-open-619.99.99-1.el9.x86_64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("kmod-nvidia-open"), Version: stringPtr("619.99.99")},
			pattern:  `619\.99\.99`,
		},
		{
			name:     "empty name",
			filename: "nvidia-driver-badname-0.1-3.el9.noarch.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr(""), Version: stringPtr("620.70.06")},
			pattern:  `name|empty|\(none\)`,
		},
		{
			name:     "empty version",
			filename: "nvidia-driver-620.70.06-1.el9.x86_64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver"), Version: stringPtr("")},
			pattern:  `version|empty`,
		},
		{
			name:     "garbage version",
			filename: "nvidia-driver-620.70.06-1.el9.x86_64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver"), Version: stringPtr("notaversion")},
			pattern:  `unrecognized version`,
		},
		{
			name:     "nonzero rpm rc",
			filename: "nvidia-driver-620.70.06-1.el9.x86_64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver"), Version: stringPtr("620.70.06"), ExitCode: 2},
			pattern:  `rc[^0-9]*2|status[^0-9]*2|exit[^0-9]*2`,
		},
		{
			name:     "selinux filename driver header",
			filename: "nvidia-driver-selinux-0.1-3.el9.noarch.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver"), Version: stringPtr("619.99.99")},
			pattern:  `619\.99\.99`,
		},
		{
			name:     "exempt name wrong arch",
			filename: "nvidia-driver-selinux-0.1-3.el9.x86_64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver-selinux"), Version: stringPtr("0.1")},
			machine:  "x86_64",
			pattern:  `noarch|not noarch`,
		},
		{
			name:     "wrong arch",
			filename: "nvidia-driver-620.70.06-1.el9.aarch64.rpm",
			override: deploytest.RPMHeaderOverride{Name: stringPtr("nvidia-driver"), Version: stringPtr("620.70.06")},
			machine:  "x86_64",
			pattern:  `arch|aarch64|x86_64`,
		},
	}
	for _, testCase := range cases {
		t.Run(testCase.name, func(t *testing.T) {
			fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
				testCase.filename: testCase.override,
			})
			good := "nvidia-driver-620.70.06-1.el9.x86_64.rpm"
			if testCase.filename != good {
				writeStageRPM(t, dir, good)
			}
			bad := writeStageRPM(t, dir, testCase.filename)
			result := runStagedValidator(t, fixture, testCase.machine)
			if result.ExitCode != 1 {
				t.Fatalf("expected exit 1, got %d stderr=%s", result.ExitCode, result.Stderr)
			}
			if !strings.Contains(result.Stderr, "[closure]") && !strings.Contains(result.Stderr, "[kernel-module]") {
				t.Errorf("missing diagnostic tag: %s", result.Stderr)
			}
			if !strings.Contains(result.Stderr, bad) {
				t.Errorf("missing path %s: %s", bad, result.Stderr)
			}
			if !regexMatch(`(?i)` + testCase.pattern)(result.Stderr) {
				t.Errorf("missing pattern %s: %s", testCase.pattern, result.Stderr)
			}
			if fixture.markerPresent() {
				t.Errorf("marker created")
			}
		})
	}
}

func TestDriverStagedVersionsAcceptsAllowedVariants(t *testing.T) {
	t.Run("same version different release", func(t *testing.T) {
		name := "nvidia-driver-620.70.06-2.el9.x86_64.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			name: {Name: stringPtr("nvidia-driver"), Version: stringPtr("620.70.06")},
		})
		writeStageRPM(t, dir, name)
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
	})
	t.Run("noarch allowed", func(t *testing.T) {
		name := "nvidia-kmod-common-620.70.06-1.el9.noarch.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			name: {Name: stringPtr("nvidia-kmod-common"), Version: stringPtr("620.70.06")},
		})
		writeStageRPM(t, dir, name)
		result := runStagedValidator(t, fixture, "x86_64")
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
	})
	t.Run("i686 compat allowed", func(t *testing.T) {
		name := "libnvidia-ml-620.70.06-1.el9.i686.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			name: {Name: stringPtr("libnvidia-ml"), Version: stringPtr("620.70.06")},
		})
		writeStageRPM(t, dir, name)
		result := runStagedValidator(t, fixture, "x86_64")
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
	})
}

func TestDriverStagedVersionsNearMissAndNonRegular(t *testing.T) {
	t.Run("near miss name", func(t *testing.T) {
		name := "nvidia-driver-selinux-0.1-3.el9.noarch.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			name: {Name: stringPtr("nvidia-driver-selinux-extra"), Version: stringPtr("0.1")},
		})
		writeStageRPM(t, dir, name)
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 1 || !strings.Contains(result.Stderr, "[closure]") {
			t.Fatalf("expected closure failure, exit=%d stderr=%s", result.ExitCode, result.Stderr)
		}
	})
	t.Run("dangling symlink", func(t *testing.T) {
		fixture, dir := stageValidatorFixture(t, nil)
		writeStageRPM(t, dir, "nvidia-driver-620.70.06-1.el9.x86_64.rpm")
		bad := filepath.Join(dir, "nvidia-driver-777.77.77-1.el9.x86_64.rpm")
		if err := os.Symlink(filepath.Join(dir, "missing.rpm"), bad); err != nil {
			t.Fatalf("symlink: %v", err)
		}
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 1 || !strings.Contains(result.Stderr, bad) {
			t.Fatalf("expected failure naming %s, exit=%d stderr=%s", bad, result.ExitCode, result.Stderr)
		}
	})
	t.Run("directory named rpm", func(t *testing.T) {
		fixture, dir := stageValidatorFixture(t, nil)
		writeStageRPM(t, dir, "nvidia-driver-620.70.06-1.el9.x86_64.rpm")
		bad := filepath.Join(dir, "nvidia-driver-888.88.88-1.el9.x86_64.rpm")
		if err := os.MkdirAll(bad, 0o755); err != nil {
			t.Fatalf("mkdir: %v", err)
		}
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 1 || !strings.Contains(result.Stderr, bad) {
			t.Fatalf("expected failure naming %s, exit=%d stderr=%s", bad, result.ExitCode, result.Stderr)
		}
	})
	t.Run("empty stage", func(t *testing.T) {
		fixture := newDriverFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
		})
		dir := filepath.Join(fixture.runRoot, "empty")
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatalf("mkdir: %v", err)
		}
		fixture.env["NVIDIA_STAGE_DIR"] = dir
		result := fixture.run(t, "nvidia__assert_staged_versions sudo \"$NVIDIA_STAGE_DIR\"\n", nil)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
		if fixture.hasCall(t, regexMatch(`^rpm -qp`)) {
			t.Errorf("ran rpm -qp on empty stage")
		}
	})
	t.Run("selinux only", func(t *testing.T) {
		name := "nvidia-driver-selinux-0.1-3.el9.noarch.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			name: {Name: stringPtr("nvidia-driver-selinux"), Version: stringPtr("0.1")},
		})
		writeStageRPM(t, dir, name)
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 1 || !regexMatch(`(?i)no .*driver|at least one|zero|assert`)(result.Stderr) {
			t.Fatalf("expected closure failure, exit=%d stderr=%s", result.ExitCode, result.Stderr)
		}
	})
}

func TestDriverSELinuxClosureUpgradeSucceeds(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:       "610.0.0",
			RPMInstalled:        true,
			StageIncludeSelinux: true,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 || strings.Contains(result.Stderr, "[closure]") {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	matches, _ := filepath.Glob(filepath.Join(fixture.stageDir, "nvidia-driver-selinux-*.rpm"))
	if len(matches) == 0 {
		t.Errorf("selinux package not staged")
	}
	if fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) {
		t.Errorf("unexpected uninstall")
	}
}

func TestDriverValidatorFailuresOnEmptyStages(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
	})
	empty := filepath.Join(fixture.runRoot, "empty")
	if err := os.MkdirAll(empty, 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	fixture.env["NVIDIA_STAGE_DIR"] = empty
	result := fixture.run(t, `
nvidia__validate_closure "$NVIDIA_STAGE_DIR"
validate_rc=$?
nvidia__validate_signatures sudo "$NVIDIA_STAGE_DIR"
signature_rc=$?
nvidia__assert_staged_versions sudo "$NVIDIA_STAGE_DIR"
version_rc=$?
printf 'RC=%d,%d,%d\n' "$validate_rc" "$signature_rc" "$version_rc"
`, nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(result.Stdout, "RC=1,1,1") {
		t.Errorf("unexpected exit codes: %s", result.Stdout)
	}
	if fixture.hasCall(t, regexMatch(`^rpm -K`)) || fixture.hasCall(t, regexMatch(`^rpm -qp`)) {
		t.Errorf("queried signatures/headers on empty stage")
	}
}

func TestDriverPayloadRunningModuleEmptyFails(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
	})
	dir := filepath.Join(fixture.runRoot, "mod")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	result := fixture.run(t, "nvidia__staged_payload_has_running_module sudo \""+dir+"\"\n", nil)
	if result.ExitCode == 0 || !strings.Contains(result.Stderr, "[kernel-module]") {
		t.Fatalf("exit=%d stderr=%s", result.ExitCode, result.Stderr)
	}
}

func TestDriverPayloadGSPHostShortCircuit(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
	})
	dir := filepath.Join(fixture.runRoot, "gsp")
	writeDriverFile(t, filepath.Join(dir, "nvidia-open-3:"+floorDriver+"-1.el9.x86_64.rpm"), "", 0o644)
	result := fixture.run(t, "nvidia__staged_payload_has_gsp sudo \""+dir+"\"\n", nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^rpm -qlp`)) {
		t.Errorf("queried stage despite host firmware")
	}
}

func TestDriverRepoReadyChecksAMD64(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, regexMatch(`dnf config-manager --add-repo .*rhel9/x86_64/cuda-rhel9`)) {
		t.Errorf("missing amd64 cuda repo")
	}
	if !fixture.hasCall(t, regexMatch(`rpm --import .*D42D0685`)) {
		t.Errorf("missing cuda key import")
	}
	if !fixture.before(t, regexMatch(`dnf config-manager --add-repo`), regexMatch(`^dnf install .*--downloadonly`)) {
		t.Errorf("repo not configured before staging")
	}
	if !fixture.before(t, regexMatch(`rpm --import`), regexMatch(`^dnf install .*--downloadonly`)) {
		t.Errorf("key not imported before staging")
	}
}

func TestDriverRepoMissingKeyFailsBeforeStage(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion: "610.0.0",
			RunManaged:    true,
			DNFKeyMissing: true,
			PersistencedUnit: boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	lower := strings.ToLower(result.Stderr)
	if !strings.Contains(lower, "repo") && !strings.Contains(lower, "key") {
		t.Errorf("missing repo/key diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install .*--downloadonly`)) || fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) {
		t.Errorf("ran stage/uninstall after key failure")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverClosureIncompleteFailsBeforeSwap(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:        "610.0.0",
			RPMInstalled:         true,
			DNFClosureIncomplete: true,
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") || !strings.Contains(strings.ToLower(result.Stderr), "closure") {
		t.Errorf("missing closure diagnostic: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) || fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran destructive action on incomplete closure")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverRequiredStageFailure(t *testing.T) {
	unavailable := false
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:     "610.0.0",
			RPMInstalled:      true,
			PackageAvailable:  &unavailable,
			FabricmanagerUnit: false,
			PersistencedUnit:  boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "[closure]") {
		t.Errorf("missing [closure]: %s", result.Stderr)
	}
	if fixture.hasCall(t, regexMatch(`^nvidia-uninstall`)) || fixture.hasCall(t, regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("ran destructive action")
	}
	if fixture.markerPresent() {
		t.Errorf("marker left")
	}
}

func TestDriverFailedHostReproduction(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:          "595.112.07",
			RunManaged:             true,
			KernelModuleVariant:    "dkms",
			DKMSRPMPresent:         true,
			DKMSPayload:            true,
			FabricmanagerUnit:      true,
			FabricmanagerActive:    false,
			UnitOwnerFabricmanager: "nvidia-fabricmanager-595.112.07-1.el9.x86_64",
			RepoqueryFabricmanager: "",
			DKMSStatus:             "nvidia-open/595.112.07, 5.10.240-217.935.amzn2.x86_64, x86_64: installed\nnvidia-open/620.70.06, 5.10.240-217.935.amzn2.x86_64, x86_64: installed",
			PersistencedUnit:       boolPtr(false),
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-open-3:"+floorDriver+"-1.el9")) {
		t.Errorf("did not stage required nevra")
	}
	if fixture.hasCall(t, stageTokenMatch("nvidia-fabricmanager-620")) {
		t.Errorf("staged absent optional")
	}
	if !strings.Contains(strings.ToLower(result.Stderr), "fabricmanager") {
		t.Errorf("missing fabricmanager warning: %s", result.Stderr)
	}
	if !fixture.before(t, regexMatch(`^dnf install .*--downloadonly`), regexMatch(`^nvidia-uninstall`)) {
		t.Errorf("stage not before uninstall")
	}
	if !fixture.before(t, regexMatch(`^dnf install .*--downloadonly`), regexMatch(`^dnf install .*--allowerasing`)) {
		t.Errorf("stage not before offline install")
	}
}

func TestDriverOptionalStageKeepsReadable(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:           "610.0.0",
			RPMInstalled:            true,
			FabricmanagerUnit:       false,
			PersistencedUnit:        boolPtr(true),
			PersistencedActive:      boolPtr(true),
			UnitOwnerPersistenced:   "",
			RepoqueryPersistenced:   floorDriver + "-1.el9",
			DNFDownloadOnlyChmod:    "700",
		},
	})
	result := fixture.runMain(t)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !fixture.hasCall(t, stageTokenMatch("nvidia-persistenced-"+floorDriver)) {
		t.Errorf("optional token not staged")
	}
	info, err := os.Stat(fixture.stageDir)
	if err != nil || info.Mode().Perm() != 0o755 {
		t.Errorf("stage mode not 755 after optional transaction: %v %v", info, err)
	}
}

func TestDriverMissingStageValidatorsFailClosed(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{PersistencedUnit: boolPtr(false)},
	})
	missing := filepath.Join(fixture.runRoot, "does-not-exist")
	fixture.env["NVIDIA_STAGE_DIR"] = missing
	result := fixture.run(t, `
nvidia__validate_closure "$NVIDIA_STAGE_DIR"
closure_rc=$?
nvidia__staged_payload_has_running_module sudo "$NVIDIA_STAGE_DIR"
module_rc=$?
nvidia__ensure_dkms_prereqs sudo "$NVIDIA_STAGE_DIR"
prereq_rc=$?
printf 'RC=%d,%d,%d\n' "$closure_rc" "$module_rc" "$prereq_rc"
`, nil)
	if result.ExitCode != 0 {
		t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
	}
	if !strings.Contains(result.Stdout, "RC=1,1,1") {
		t.Errorf("unexpected codes: %s", result.Stdout)
	}
	if fixture.hasCall(t, regexMatch(`^dnf install`)) {
		t.Errorf("installed packages for missing stage")
	}
}

func TestDriverStageFailureUnderErrexit(t *testing.T) {
	fixture := newDriverFixture(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFEmpty: true},
	})
	script := "bash -euo pipefail -c 'source \"" + fixture.nvidiaSh + "\"; nvidia__stage_closure sudo'\n"
	result := fixture.run(t, script, nil)
	if result.ExitCode == 0 {
		t.Fatalf("expected nonzero")
	}
	if !strings.Contains(result.Stderr, "[closure]") || !regexMatch(`(?i)staged closure|empty or inaccessible|no staged`)(result.Stderr) {
		t.Errorf("missing intended diagnostic: %s", result.Stderr)
	}
	if matches, _ := filepath.Glob(fixture.stageDir + ".tmp.*"); len(matches) != 0 {
		t.Errorf("temp dirs left: %v", matches)
	}
}

func TestDriverStagedRPMQueryShapeAndStrictness(t *testing.T) {
	t.Run("selinux only name spoof accepted only for policy payload", func(t *testing.T) {
		good := "nvidia-driver-620.70.06-1.el9.x86_64.rpm"
		sel := "nvidia-driver-0.1-3.el9.x86_64.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			good: {Name: stringPtr("nvidia-driver"), Version: stringPtr("620.70.06")},
			sel:  {Name: stringPtr("nvidia-driver-selinux"), Version: stringPtr("0.1"), Arch: stringPtr("noarch")},
		})
		writeStageRPM(t, dir, good)
		writeStageRPM(t, dir, sel)
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 0 || strings.Contains(result.Stderr, "[closure]") {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
	})
	t.Run("policy header with driver payload fails", func(t *testing.T) {
		good := "nvidia-driver-620.70.06-1.el9.x86_64.rpm"
		sel := "nvidia-driver-0.1-3.el9.x86_64.rpm"
		fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
			good: {Name: stringPtr("nvidia-driver"), Version: stringPtr("620.70.06")},
			sel:  {Name: stringPtr("nvidia-driver-selinux"), Version: stringPtr("0.1"), Arch: stringPtr("noarch")},
		})
		fixture.scenario.Driver.SelinuxPayloadHasDriver = true
		if err := fixture.session.WriteScenario(fixture.scenario); err != nil {
			t.Fatalf("WriteScenario: %v", err)
		}
		writeStageRPM(t, dir, good)
		writeStageRPM(t, dir, sel)
		result := runStagedValidator(t, fixture, "")
		if result.ExitCode != 1 {
			t.Fatalf("expected failure, exit=%d stderr=%s", result.ExitCode, result.Stderr)
		}
		if !regexMatch(`(?i)payload|driver|\.ko|libnvidia|exempt`)(result.Stderr) {
			t.Errorf("missing payload exemption diagnostic: %s", result.Stderr)
		}
	})
}

func TestDriverStagedFamiliesRejected(t *testing.T) {
	families := []string{"nvidia-open", "nvidia-driver-cuda", "kmod-nvidia-open-dkms", "libnvidia-ml", "nvidia-persistenced"}
	for _, name := range families {
		t.Run(name, func(t *testing.T) {
			filename := name + "-619.99.99-1.el9.x86_64.rpm"
			fixture, dir := stageValidatorFixture(t, map[string]deploytest.RPMHeaderOverride{
				filename: {Name: stringPtr(name), Version: stringPtr("619.99.99")},
			})
			writeStageRPM(t, dir, filename)
			result := runStagedValidator(t, fixture, "")
			if result.ExitCode != 1 || !strings.Contains(result.Stderr, "619.99.99") {
				t.Fatalf("exit=%d stderr=%s", result.ExitCode, result.Stderr)
			}
		})
	}
}
