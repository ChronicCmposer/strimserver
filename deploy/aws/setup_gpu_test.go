package setupgputest

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const floorVersion = "620.70.06"

type gpuFixture struct {
	session  *deploytest.Session
	setupGpu string
	scenario deploytest.Scenario
	runRoot  string
	stageDir string
	fwRoot   string
	marker   string
	procFile string
	device   string
	sysroot  string
	env      map[string]string
}

func writeGPUFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func gpuDefaultScenario(scenario deploytest.Scenario) deploytest.Scenario {
	if scenario.Driver == nil {
		scenario.Driver = &deploytest.DriverScenario{DriverVersion: floorVersion}
	}
	if scenario.Driver.DriverVersion == "" {
		scenario.Driver.DriverVersion = floorVersion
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
	if scenario.Driver.DCGMUnit {
		units["nvidia-dcgm.service"] = deploytest.SystemctlUnit{
			Exists: true, Active: scenario.Driver.DCGMActive, Enabled: true,
			FragmentPath: "/usr/lib/systemd/system/nvidia-dcgm.service",
		}
	}
	if scenario.Driver.DCGMExporterUnit {
		units["nvidia-dcgm-exporter.service"] = deploytest.SystemctlUnit{
			Exists: true, Active: scenario.Driver.DCGMExporterActive, Enabled: true,
			FragmentPath: "/usr/lib/systemd/system/nvidia-dcgm-exporter.service",
		}
	}
	if scenario.Driver.PersistencedUnit != nil && !*scenario.Driver.PersistencedUnit {
		units["nvidia-persistenced.service"] = deploytest.SystemctlUnit{}
	}
	scenario.Systemctl.Units = units
	return scenario
}

func newGPUFix(t *testing.T, scenario deploytest.Scenario, prepare func(*gpuFixture)) *gpuFixture {
	t.Helper()
	scenario = gpuDefaultScenario(scenario)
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
	for _, dir := range []string{runRoot, filepath.Join(session.Root, "usr-src"), filepath.Join(session.Root, "lib-dkms")} {
		if err := os.MkdirAll(dir, 0o777); err != nil {
			t.Fatalf("mkdir %s: %v", dir, err)
		}
		if err := os.Chmod(dir, 0o777); err != nil {
			t.Fatalf("chmod %s: %v", dir, err)
		}
	}
	if !scenario.Driver.FirmwareMissing {
		writeGPUFile(t, filepath.Join(fwRoot, "nvidia", floorVersion, "gsp_tu10x.bin"), "", 0o644)
	}
	if scenario.Driver.ProcVersion != nil {
		if *scenario.Driver.ProcVersion != "" {
			writeGPUFile(t, procFile, "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+*scenario.Driver.ProcVersion+"  Release Build\n", 0o644)
		}
	} else {
		writeGPUFile(t, procFile, "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+scenario.Driver.DriverVersion+"  Release Build\n", 0o644)
	}
	writeGPUFile(t, device, "", 0o644)
	fixture := &gpuFixture{
		session:  session,
		setupGpu: filepath.Join(layout.WorkspaceDir, "deploy", "aws", "setup-gpu.sh"),
		scenario: scenario,
		runRoot:  runRoot,
		stageDir: stageDir,
		fwRoot:   fwRoot,
		marker:   marker,
		procFile: procFile,
		device:   device,
		sysroot:  session.SysrootDir,
		env: map[string]string{
			"NVIDIA_STAGE_DIR":         stageDir,
			"NVIDIA_FIRMWARE_ROOT":     fwRoot,
			"NVIDIA_MODULES_ROOT":      filepath.Join(runRoot, "modules"),
			"NVIDIA_RESUME_MARKER":     marker,
			"NVIDIA_PROC_VERSION_FILE": procFile,
			"NVIDIA_DEVICE_NODE":       device,
			"NVIDIA_DKMS_SRC_ROOT":     filepath.Join(session.Root, "usr-src"),
			"NVIDIA_DKMS_LIB_ROOT":     filepath.Join(session.Root, "lib-dkms"),
			"SUDO":                     "sudo",
		},
	}
	if prepare != nil {
		prepare(fixture)
	}
	return fixture
}

func (fixture *gpuFixture) run(t *testing.T, args ...string) deploytest.RunResult {
	t.Helper()
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: fixture.setupGpu,
		Args:   args,
		Dir:    fixture.runRoot,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("run setup-gpu.sh: %v", err)
	}
	return result
}

func (fixture *gpuFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func (fixture *gpuFixture) sysrootPath(hostPath string) string {
	return filepath.Join(fixture.sysroot, filepath.FromSlash(strings.TrimPrefix(hostPath, "/")))
}

func containsSequence(args []string, sequence ...string) bool {
	if len(sequence) == 0 {
		return true
	}
	for start := 0; start+len(sequence) <= len(args); start++ {
		matched := true
		for offset := range sequence {
			if args[start+offset] != sequence[offset] {
				matched = false
				break
			}
		}
		if matched {
			return true
		}
	}
	return false
}

func hasArg(args []string, value string) bool {
	for _, arg := range args {
		if arg == value {
			return true
		}
	}
	return false
}

func firstCallIndex(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) int {
	for index, call := range calls {
		if match(call) {
			return index
		}
	}
	return -1
}

func matchingCalls(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) []deploytest.CallRecord {
	var matched []deploytest.CallRecord
	for _, call := range calls {
		if match(call) {
			matched = append(matched, call)
		}
	}
	return matched
}

func isCDIGenerate(call deploytest.CallRecord) bool {
	return call.Command == "nvidia-ctk" && containsSequence(call.Args, "cdi", "generate")
}

func isCDIJSONGenerate(call deploytest.CallRecord, outputPath string) bool {
	if !isCDIGenerate(call) {
		return false
	}
	return hasArg(call.Args, "--format=json") && hasArg(call.Args, "--output="+outputPath)
}

func isModprobe(call deploytest.CallRecord, module string) bool {
	if call.Command != "modprobe" || len(call.Args) != 1 {
		return false
	}
	return call.Args[0] == module
}

func isModprobeRemove(call deploytest.CallRecord, module string) bool {
	return call.Command == "modprobe" && containsSequence(call.Args, "-r", module)
}

func isSystemctlAction(call deploytest.CallRecord, action string, unit string) bool {
	return call.Command == "systemctl" && containsSequence(call.Args, action, unit)
}

func hasDNFInstall(calls []deploytest.CallRecord, flag string) bool {
	for _, call := range calls {
		if call.Command == "dnf" && containsSequence(call.Args, "install") && hasArg(call.Args, flag) {
			return true
		}
	}
	return false
}

func requireFileContent(t *testing.T, path string, want string) {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	if string(data) != want {
		t.Fatalf("%s content = %q, want %q", path, data, want)
	}
}

func fileExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func TestSetupGPUAMD64UpgradeThenCDI(t *testing.T) {
	cdiOutput := "{\"cdiVersion\":\"0.7.0\",\"kind\":\"strimserver-setup-gpu\",\"devices\":[{\"name\":\"0\"}]}\n"
	fixture := newGPUFix(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
		Nvidia: &deploytest.NvidiaScenario{CDIOutput: cdiOutput},
	}, func(fixture *gpuFixture) {
		for _, stale := range []string{
			"/var/run/cdi/nvidia.yaml",
			"/var/run/cdi/nvidia.yml",
			"/etc/cdi/nvidia.yaml",
			"/etc/cdi/nvidia.yml",
		} {
			writeGPUFile(t, fixture.sysrootPath(stale), "stale\n", 0o644)
		}
	})
	result := fixture.run(t)
	if result.ExitCode != 0 {
		t.Fatalf("setup-gpu.sh exited %d\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	calls := fixture.calls(t)
	modprobeIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isModprobe(call, "nvidia")
	})
	if modprobeIndex < 0 {
		t.Fatalf("missing modprobe nvidia: %+v", calls)
	}
	removeIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isModprobeRemove(call, "nvidia")
	})
	if removeIndex < 0 || removeIndex >= modprobeIndex {
		t.Fatalf("modprobe -r nvidia/index=%d modprobe nvidia/index=%d, want unload before load", removeIndex, modprobeIndex)
	}
	uvmIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isModprobe(call, "nvidia_uvm")
	})
	if uvmIndex < 0 || uvmIndex <= modprobeIndex {
		t.Fatalf("modprobe nvidia/index=%d modprobe nvidia_uvm/index=%d, want uvm loaded after nvidia", modprobeIndex, uvmIndex)
	}
	outputPath := fixture.sysrootPath("/var/run/cdi/nvidia.json")
	cdiCalls := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isCDIGenerate(call)
	})
	if len(cdiCalls) != 1 {
		t.Fatalf("nvidia-ctk cdi generate calls = %d, want 1: %+v", len(cdiCalls), cdiCalls)
	}
	if !isCDIJSONGenerate(cdiCalls[0], outputPath) {
		t.Fatalf("CDI generation not JSON with expected output: %+v", cdiCalls[0])
	}
	for _, arg := range cdiCalls[0].Args {
		if strings.Contains(arg, "yaml") || strings.Contains(arg, "yml") {
			t.Fatalf("CDI generation requested YAML: %+v", cdiCalls[0])
		}
	}
	cdiIndex := firstCallIndex(calls, isCDIGenerate)
	if modprobeIndex >= cdiIndex {
		t.Fatalf("modprobe/index=%d cdi/index=%d, want modprobe before CDI", modprobeIndex, cdiIndex)
	}
	if uvmIndex >= cdiIndex {
		t.Fatalf("modprobe nvidia_uvm/index=%d cdi/index=%d, want uvm before CDI", uvmIndex, cdiIndex)
	}
	cleanupIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "sudo" && containsSequence(call.Args, "rm", "-f") && hasArg(call.Args, "/var/run/cdi/nvidia.yaml") && hasArg(call.Args, "/var/run/cdi/nvidia.yml")
	})
	if cleanupIndex < 0 || cleanupIndex >= cdiIndex {
		t.Fatalf("stale cleanup/index=%d cdi/index=%d, want cleanup before generation", cleanupIndex, cdiIndex)
	}
	for _, stale := range []string{
		"/var/run/cdi/nvidia.yaml",
		"/var/run/cdi/nvidia.yml",
		"/etc/cdi/nvidia.yaml",
		"/etc/cdi/nvidia.yml",
	} {
		if fileExists(fixture.sysrootPath(stale)) {
			t.Fatalf("stale CDI artifact %s survived", stale)
		}
	}
	requireFileContent(t, outputPath, cdiOutput)
	requireFileContent(t, fixture.sysrootPath("/etc/cdi/nvidia.json"), cdiOutput)
	proc, err := os.ReadFile(fixture.procFile)
	if err != nil {
		t.Fatalf("read proc: %v", err)
	}
	if !strings.Contains(string(proc), floorVersion) {
		t.Fatalf("proc version was not refreshed to floor: %s", proc)
	}
	dcgmStarts := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "systemctl" && hasArg(call.Args, "nvidia-dcgm.service") && (containsSequence(call.Args, "start", "nvidia-dcgm.service") || containsSequence(call.Args, "enable", "nvidia-dcgm.service"))
	})
	if len(dcgmStarts) != 0 {
		t.Fatalf("setup-gpu started DCGM after swap: %+v", dcgmStarts)
	}
}

func TestSetupGPUFailedUpgradeProducesNoCDI(t *testing.T) {
	fixture := newGPUFix(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, DNFExitCode: 1},
	}, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "nvidia: ERROR [install]") {
		t.Fatalf("missing install diagnostic: %s", result.Stderr)
	}
	calls := fixture.calls(t)
	if len(matchingCalls(calls, isCDIGenerate)) != 0 {
		t.Fatalf("generated CDI after failed upgrade: %+v", calls)
	}
	if fileExists(fixture.sysrootPath("/var/run/cdi/nvidia.json")) || fileExists(fixture.sysrootPath("/etc/cdi/nvidia.json")) {
		t.Fatalf("CDI JSON created after failed upgrade")
	}
}

func TestSetupGPUGPUInitFailureProducesNoCDI(t *testing.T) {
	fixture := newGPUFix(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, SmiExitCode: 1},
	}, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure")
	}
	if !strings.Contains(result.Stderr, "nvidia: ERROR [verify]") {
		t.Fatalf("missing verify diagnostic: %s", result.Stderr)
	}
	calls := fixture.calls(t)
	if len(matchingCalls(calls, isCDIGenerate)) != 0 {
		t.Fatalf("generated CDI after GPU init failure: %+v", calls)
	}
	if fileExists(fixture.sysrootPath("/var/run/cdi/nvidia.json")) || fileExists(fixture.sysrootPath("/etc/cdi/nvidia.json")) {
		t.Fatalf("CDI JSON created after GPU init failure")
	}
}

func TestSetupGPUDCGMDrainedNotRestarted(t *testing.T) {
	fixture := newGPUFix(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{
			DriverVersion:      "610.0.0",
			RPMInstalled:       true,
			DCGMUnit:           true,
			DCGMExporterUnit:   true,
			DCGMActive:         true,
			DCGMExporterActive: true,
		},
	}, nil)
	result := fixture.run(t)
	if result.ExitCode != 0 {
		t.Fatalf("setup-gpu.sh exited %d\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	calls := fixture.calls(t)
	exporterStop := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSystemctlAction(call, "stop", "nvidia-dcgm-exporter.service")
	})
	dcgmStop := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSystemctlAction(call, "stop", "nvidia-dcgm.service")
	})
	if exporterStop < 0 || dcgmStop < 0 || exporterStop >= dcgmStop {
		t.Fatalf("exporter stop/index=%d dcgm stop/index=%d, want exporter before dcgm", exporterStop, dcgmStop)
	}
	for _, call := range calls {
		if call.Command != "systemctl" {
			continue
		}
		if (containsSequence(call.Args, "start", "nvidia-dcgm.service") ||
			containsSequence(call.Args, "enable", "nvidia-dcgm.service") ||
			containsSequence(call.Args, "start", "nvidia-dcgm-exporter.service") ||
			containsSequence(call.Args, "enable", "nvidia-dcgm-exporter.service")) {
			t.Fatalf("DCGM unit restarted or enabled: %+v", call)
		}
	}
	state, err := fixture.session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	for _, unit := range []string{"nvidia-dcgm.service", "nvidia-dcgm-exporter.service"} {
		entry := state.SystemctlUnits[unit]
		if !entry.Exists || entry.Active {
			t.Fatalf("%s state = %+v, want exists and inactive", unit, entry)
		}
	}
}

func TestSetupGPUArm64RuntimeRequirement(t *testing.T) {
	cdiOutput := "{\"cdiVersion\":\"0.7.0\",\"arch\":\"arm64\",\"devices\":[]}\n"
	t.Run("missing runtime refuses", func(t *testing.T) {
		runtimePath := ""
		fixture := newGPUFix(t, deploytest.Scenario{
			Uname: &deploytest.UnameScenario{Machine: "aarch64"},
			Driver: &deploytest.DriverScenario{
				DriverVersion: floorVersion,
				RPMInstalled:  true,
				Modules:       []string{"nvidia", "nvidia_uvm"},
			},
			Nvidia: &deploytest.NvidiaScenario{CDIOutput: cdiOutput},
		}, func(fixture *gpuFixture) {
			runtimePath = filepath.Join(fixture.runRoot, "missing-nvidia-container-runtime")
			fixture.env["NVIDIA_CONTAINER_RUNTIME"] = runtimePath
		})
		result := fixture.run(t)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
		combined := result.Stdout + result.Stderr
		if !strings.Contains(combined, "nvidia-container-runtime") || !strings.Contains(combined, "not found") {
			t.Fatalf("missing runtime refusal: %s", combined)
		}
		calls := fixture.calls(t)
		if len(matchingCalls(calls, isCDIGenerate)) != 0 {
			t.Fatalf("generated CDI without arm64 runtime: %+v", calls)
		}
		if fileExists(fixture.sysrootPath("/var/run/cdi/nvidia.json")) {
			t.Fatalf("CDI JSON created without arm64 runtime")
		}
	})
	t.Run("present runtime generates JSON CDI", func(t *testing.T) {
		fixture := newGPUFix(t, deploytest.Scenario{
			Uname: &deploytest.UnameScenario{Machine: "aarch64"},
			Driver: &deploytest.DriverScenario{
				DriverVersion: floorVersion,
				RPMInstalled:  true,
				Modules:       []string{"nvidia", "nvidia_uvm"},
			},
			Nvidia: &deploytest.NvidiaScenario{CDIOutput: cdiOutput},
		}, func(fixture *gpuFixture) {
			runtimePath := filepath.Join(fixture.runRoot, "nvidia-container-runtime")
			writeGPUFile(t, runtimePath, "#!/bin/sh\n", 0o755)
			fixture.env["NVIDIA_CONTAINER_RUNTIME"] = runtimePath
		})
		result := fixture.run(t)
		if result.ExitCode != 0 {
			t.Fatalf("setup-gpu.sh exited %d\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
		}
		calls := fixture.calls(t)
		cdiCalls := matchingCalls(calls, isCDIGenerate)
		if len(cdiCalls) != 1 {
			t.Fatalf("nvidia-ctk cdi generate calls = %d, want 1: %+v", len(cdiCalls), cdiCalls)
		}
		if !isCDIJSONGenerate(cdiCalls[0], fixture.sysrootPath("/var/run/cdi/nvidia.json")) {
			t.Fatalf("CDI generation not JSON with expected output: %+v", cdiCalls[0])
		}
		requireFileContent(t, fixture.sysrootPath("/var/run/cdi/nvidia.json"), cdiOutput)
		requireFileContent(t, fixture.sysrootPath("/etc/cdi/nvidia.json"), cdiOutput)
	})
}

func TestSetupGPUStageOnlyTakesNoDriverAction(t *testing.T) {
	for _, form := range []string{"argument", "environment"} {
		t.Run(form, func(t *testing.T) {
			fixture := newGPUFix(t, deploytest.Scenario{
				Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true},
			}, func(fixture *gpuFixture) {
				if form == "environment" {
					fixture.env["NVIDIA_STAGE_ONLY"] = "1"
				}
			})
			var result deploytest.RunResult
			if form == "argument" {
				result = fixture.run(t, "--stage-only")
			} else {
				result = fixture.run(t)
			}
			if result.ExitCode != 0 {
				t.Fatalf("stage-only exited %d\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
			}
			if !strings.Contains(result.Stdout, "stage-only") {
				t.Fatalf("missing stage-only announcement: %s", result.Stdout)
			}
			calls := fixture.calls(t)
			if !hasDNFInstall(calls, "--downloadonly") {
				t.Fatalf("stage-only did not stage the closure: %+v", calls)
			}
			if hasDNFInstall(calls, "--allowerasing") {
				t.Fatalf("stage-only ran the offline install: %+v", calls)
			}
			if fileExists(fixture.marker) {
				t.Fatalf("stage-only wrote the resume marker")
			}
			if fileExists(fixture.sysrootPath("/var/run/cdi/nvidia.json")) || fileExists(fixture.sysrootPath("/etc/cdi/nvidia.json")) {
				t.Fatalf("stage-only wrote a CDI spec")
			}
			for _, call := range calls {
				switch call.Command {
				case "nvidia-uninstall":
					t.Fatalf("stage-only ran nvidia-uninstall: %+v", call)
				case "modprobe", "rmmod":
					t.Fatalf("stage-only touched modules: %+v", call)
				case "systemctl":
					if hasArg(call.Args, "strimserver.service") && (containsSequence(call.Args, "stop", "strimserver.service") || containsSequence(call.Args, "start", "strimserver.service")) {
						t.Fatalf("stage-only touched strimserver unit: %+v", call)
					}
				case "nvidia-ctk":
					t.Fatalf("stage-only generated CDI: %+v", call)
				}
			}
		})
	}
}

func TestSetupGPUDriverRecoveryRunsBeforeSmiGuard(t *testing.T) {
	fixture := newGPUFix(t, deploytest.Scenario{
		Driver: &deploytest.DriverScenario{DriverVersion: "610.0.0", RPMInstalled: true, SmiMissing: true},
	}, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("expected failure with missing nvidia-smi")
	}
	combined := result.Stdout + result.Stderr
	if strings.Contains(combined, "NVIDIA driver not found") {
		t.Fatalf("nvidia-smi guard ran before driver recovery: %s", combined)
	}
	if !strings.Contains(combined, "could not be upgraded/recovered") {
		t.Fatalf("missing floor recovery diagnostic: %s", combined)
	}
	calls := fixture.calls(t)
	if !hasDNFInstall(calls, "--downloadonly") {
		t.Fatalf("driver recovery did not attempt staging before the guard: %+v", calls)
	}
	if len(matchingCalls(calls, isCDIGenerate)) != 0 {
		t.Fatalf("generated CDI after missing nvidia-smi: %+v", calls)
	}
}
