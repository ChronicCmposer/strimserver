package deployfloorcheck

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const (
	floorVersion          = "620.70.06"
	belowFloorVersion     = "610.0.0"
	containerdDropinHost  = "/etc/systemd/system/containerd.service.d/10-strimserver-nvme.conf"
	canonicalContainerd   = "/etc/containerd/config.toml"
	nvidiaCdiSpecHostPath = "/var/run/cdi/nvidia.json"
	etcCdiSpecHostPath    = "/etc/cdi/nvidia.json"
)

type floorFixture struct {
	session    *deploytest.Session
	deploySh   string
	deployRoot string
	sysroot    string
	env        map[string]string
	canonical  []byte
	dropin     []byte
}

func writeFloorFile(t *testing.T, path string, content string, mode os.FileMode) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", filepath.Dir(path), err)
	}
	if err := os.WriteFile(path, []byte(content), mode); err != nil {
		t.Fatalf("write %s: %v", path, err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatalf("chmod %s: %v", path, err)
	}
}

func newFloorFixture(t *testing.T, scenario deploytest.Scenario, driverVersion string, prepare func(*floorFixture)) floorFixture {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	if scenario.Systemctl == nil {
		scenario.Systemctl = &deploytest.SystemctlScenario{Units: map[string]deploytest.SystemctlUnit{}}
	}
	if _, ok := scenario.Systemctl.Units["containerd"]; !ok {
		scenario.Systemctl.Units["containerd"] = deploytest.SystemctlUnit{Exists: true, Active: true, Enabled: true}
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
	awsDir := filepath.Join(layout.WorkspaceDir, "deploy", "aws")
	canonical, err := os.ReadFile(filepath.Join(awsDir, "containerd-config.toml"))
	if err != nil {
		t.Fatalf("read canonical containerd config: %v", err)
	}
	dropin, err := os.ReadFile(filepath.Join(awsDir, "containerd-nvme.conf"))
	if err != nil {
		t.Fatalf("read canonical containerd drop-in: %v", err)
	}
	deployRoot := filepath.Join(session.Root, "deploy-root")
	sysroot := session.SysrootDir
	for _, dir := range []string{
		filepath.Join(deployRoot, "config"),
		filepath.Join(sysroot, "run"),
		filepath.Join(sysroot, "etc", "containerd"),
		filepath.Join(sysroot, "etc", "systemd", "system"),
		filepath.Join(sysroot, "etc", "cdi"),
		filepath.Join(sysroot, "var", "run", "cdi"),
	} {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatalf("mkdir %s: %v", dir, err)
		}
	}
	writeFloorFile(t, filepath.Join(deployRoot, "imdslib.sh"),
		"get_public_ip() { printf '%s\\n' \"203.0.113.10\"; }\nget_instance_type() { printf '%s\\n' \"g4dn.xlarge\"; }\n", 0o644)
	writeFloorFile(t, filepath.Join(deployRoot, "fish-deploy.sh"), "", 0o644)
	writeFloorFile(t, filepath.Join(deployRoot, "strimserver.service"), "", 0o644)
	writeFloorFile(t, filepath.Join(deployRoot, "strimserver-container.tar"), "", 0o644)
	writeFloorFile(t, filepath.Join(deployRoot, "containerd-nvme.conf"), string(dropin), 0o644)
	writeFloorFile(t, filepath.Join(deployRoot, "config", "strimserver.env"),
		"ENABLE_DDNS=false\nDDNS_HOST=strim\nDDNS_DOMAIN=\n", 0o644)
	writeFloorFile(t, filepath.Join(sysroot, "etc", "containerd", "config.toml"), string(canonical), 0o644)
	writeFloorFile(t, filepath.Join(sysroot, "etc", "resolv.conf"), "", 0o644)
	writeFloorFile(t, filepath.Join(sysroot, "etc", "hosts"), "", 0o644)
	procVersion := filepath.Join(session.Root, "proc-version")
	writeFloorFile(t, procVersion,
		"NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+driverVersion+"  Release Build\n", 0o644)
	deviceNode := filepath.Join(session.Root, "nvidia0")
	writeFloorFile(t, deviceNode, "", 0o644)
	fixture := floorFixture{
		session:    session,
		deploySh:   filepath.Join(awsDir, "deploy.sh"),
		deployRoot: deployRoot,
		sysroot:    sysroot,
		env: map[string]string{
			"DEPLOY_ROOT":              deployRoot,
			"DEPLOY_LOGS_ROOT":         filepath.Join(deployRoot, "logs"),
			"DEPLOY_LOCK_FILE":         filepath.Join(sysroot, "run", "strimserver-deploy.lock"),
			"NVIDIA_PROC_VERSION_FILE": procVersion,
			"NVIDIA_DEVICE_NODE":       deviceNode,
		},
		canonical: canonical,
		dropin:    dropin,
	}
	if prepare != nil {
		prepare(&fixture)
	}
	return fixture
}

func (fixture floorFixture) run(t *testing.T) deploytest.RunResult {
	t.Helper()
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: fixture.deploySh,
		Dir:    fixture.deployRoot,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("run deploy.sh: %v", err)
	}
	return result
}

func (fixture floorFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func (fixture floorFixture) sysrootPath(hostPath string) string {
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

func hasArgSuffix(args []string, suffix string) bool {
	for _, arg := range args {
		if strings.HasSuffix(arg, suffix) {
			return true
		}
	}
	return false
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

func firstCallIndex(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) int {
	for index, call := range calls {
		if match(call) {
			return index
		}
	}
	return -1
}

func isSystemctlDaemonReload(call deploytest.CallRecord) bool {
	return call.Command == "systemctl" && len(call.Args) > 0 && call.Args[0] == "daemon-reload"
}

func isContainerdRestart(call deploytest.CallRecord) bool {
	return call.Command == "systemctl" && containsSequence(call.Args, "restart", "containerd.service")
}

func isCtrImport(call deploytest.CallRecord, archive string) bool {
	return call.Command == "ctr" && containsSequence(call.Args, "i", "import", archive)
}

func isNvidiaCtkGenerate(call deploytest.CallRecord, outputPath string) bool {
	if call.Command != "nvidia-ctk" || !containsSequence(call.Args, "cdi", "generate", "--format=json") {
		return false
	}
	return hasArg(call.Args, "--output="+outputPath)
}

func isSudoInstallTarget(call deploytest.CallRecord, target string) bool {
	return call.Command == "sudo" && hasArg(call.Args, "install") && hasArg(call.Args, target)
}

func requireFloorSuccess(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func TestDeployFloorBelowFloorRefusesWithRemediation(t *testing.T) {
	scenario := deploytest.Scenario{Nvidia: &deploytest.NvidiaScenario{DriverVersion: belowFloorVersion}}
	fixture := newFloorFixture(t, scenario, belowFloorVersion, nil)
	result := fixture.run(t)
	if result.ExitCode != 1 {
		t.Fatalf("below-floor deploy exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"the NVIDIA driver is not consistent at the required " + floorVersion + " floor",
		"loaded=" + belowFloorVersion,
		"on-disk nvidia=" + belowFloorVersion,
		"nvidia-uvm=" + belowFloorVersion,
		"baked AMI",
		"/strimserver/ami/baked/latest",
		"setup-gpu.sh",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("below-floor output missing %q:\n%s", want, combined)
		}
	}
	calls := fixture.calls(t)
	if ctkCalls := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "nvidia-ctk"
	}); len(ctkCalls) != 0 {
		t.Fatalf("below-floor deploy generated CDI: %+v", ctkCalls)
	}
	if cdiSpec := fixture.sysrootPath(nvidiaCdiSpecHostPath); fileExists(cdiSpec) {
		t.Fatalf("below-floor deploy created %s", cdiSpec)
	}
	if imports := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImport(call, "strimserver-container.tar")
	}); len(imports) != 0 {
		t.Fatalf("below-floor deploy imported images: %+v", imports)
	}
	if restarts := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isContainerdRestart(call)
	}); len(restarts) != 0 {
		t.Fatalf("below-floor deploy restarted containerd: %+v", restarts)
	}
	if persistenced := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "systemctl" && containsSequence(call.Args, "enable", "--now", "nvidia-persistenced")
	}); len(persistenced) != 0 {
		t.Fatalf("below-floor deploy enabled nvidia-persistenced: %+v", persistenced)
	}
	for _, call := range calls {
		if call.Command == "dnf" || call.Command == "dnf5" || call.Command == "rpm" {
			t.Fatalf("below-floor deploy invoked driver package tool: %+v", call)
		}
		for _, arg := range call.Args {
			if strings.Contains(arg, "setup-gpu") {
				t.Fatalf("below-floor deploy invoked setup-gpu: %+v", call)
			}
		}
	}
}

func fileExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func TestDeployFloorCDIGenerationDropinAndStaleCleanup(t *testing.T) {
	cdiOutput := "{\"cdiVersion\":\"0.7.0\",\"kind\":\"strimserver-floor-test\",\"devices\":[{\"name\":\"0\"}]}\n"
	scenario := deploytest.Scenario{Nvidia: &deploytest.NvidiaScenario{
		DriverVersion: floorVersion,
		ComputeCap:    "7.5",
		CDIOutput:     cdiOutput,
	}}
	fixture := newFloorFixture(t, scenario, floorVersion, func(fixture *floorFixture) {
		writeFloorFile(t, fixture.sysrootPath("/var/run/cdi/nvidia.yaml"), "stale-run-yaml\n", 0o644)
		writeFloorFile(t, fixture.sysrootPath("/var/run/cdi/nvidia.yml"), "stale-run-yml\n", 0o644)
		writeFloorFile(t, fixture.sysrootPath(nvidiaCdiSpecHostPath), "stale-run-json\n", 0o644)
		writeFloorFile(t, fixture.sysrootPath("/etc/cdi/nvidia.yaml"), "stale-etc-yaml\n", 0o644)
		writeFloorFile(t, fixture.sysrootPath("/etc/cdi/nvidia.yml"), "stale-etc-yml\n", 0o644)
		writeFloorFile(t, fixture.sysrootPath(etcCdiSpecHostPath), "stale-etc-json\n", 0o644)
	})
	result := fixture.run(t)
	requireFloorSuccess(t, result, "floor met deploy")
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"NVIDIA driver floor satisfied (" + floorVersion + ")",
		"generating the CDI device spec (amd64)",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("floor met output missing %q:\n%s", want, combined)
		}
	}
	for _, stale := range []string{
		"/var/run/cdi/nvidia.yaml",
		"/var/run/cdi/nvidia.yml",
		"/etc/cdi/nvidia.yaml",
		"/etc/cdi/nvidia.yml",
	} {
		if path := fixture.sysrootPath(stale); fileExists(path) {
			t.Fatalf("stale CDI artifact %s survived deploy", path)
		}
	}
	for _, installed := range []string{nvidiaCdiSpecHostPath, etcCdiSpecHostPath} {
		data, err := os.ReadFile(fixture.sysrootPath(installed))
		if err != nil {
			t.Fatalf("read %s: %v", installed, err)
		}
		if string(data) != cdiOutput {
			t.Fatalf("%s content = %q, want %q", installed, data, cdiOutput)
		}
	}
	dropinPath := fixture.sysrootPath(containerdDropinHost)
	installedDropin, err := os.ReadFile(dropinPath)
	if err != nil {
		t.Fatalf("read drop-in: %v", err)
	}
	if string(installedDropin) != string(fixture.dropin) {
		t.Fatalf("drop-in content = %q, want %q", installedDropin, fixture.dropin)
	}
	installedConfig, err := os.ReadFile(fixture.sysrootPath(canonicalContainerd))
	if err != nil {
		t.Fatalf("read containerd config: %v", err)
	}
	if string(installedConfig) != string(fixture.canonical) {
		t.Fatalf("containerd config = %q, want canonical %q", installedConfig, fixture.canonical)
	}
	calls := fixture.calls(t)
	if restarts := matchingCalls(calls, isContainerdRestart); len(restarts) != 0 {
		t.Fatalf("canonical config restarted containerd: %+v", restarts)
	}
	ctkIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isNvidiaCtkGenerate(call, fixture.sysrootPath(nvidiaCdiSpecHostPath))
	})
	if ctkIndex < 0 {
		t.Fatalf("missing nvidia-ctk CDI JSON generation call: %+v", calls)
	}
	ctkCalls := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isNvidiaCtkGenerate(call, fixture.sysrootPath(nvidiaCdiSpecHostPath))
	})
	if len(ctkCalls) != 1 {
		t.Fatalf("nvidia-ctk CDI generate calls = %d, want 1: %+v", len(ctkCalls), ctkCalls)
	}
	cleanupIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "sudo" && containsSequence(call.Args, "rm", "-f") && hasArg(call.Args, "/var/run/cdi/nvidia.yaml")
	})
	if cleanupIndex < 0 || cleanupIndex >= ctkIndex {
		t.Fatalf("stale cleanup/index=%d cdi generate/index=%d, want cleanup first", cleanupIndex, ctkIndex)
	}
	copyIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "sudo" && containsSequence(call.Args, "cp", nvidiaCdiSpecHostPath, etcCdiSpecHostPath)
	})
	if copyIndex < 0 || copyIndex <= ctkIndex {
		t.Fatalf("CDI copy/index=%d cdi generate/index=%d, want copy after generation", copyIndex, ctkIndex)
	}
	dropinInstallIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSudoInstallTarget(call, containerdDropinHost)
	})
	if dropinInstallIndex < 0 {
		t.Fatalf("missing containerd drop-in install call: %+v", calls)
	}
	importIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isCtrImport(call, "strimserver-container.tar")
	})
	if importIndex < 0 || dropinInstallIndex >= importIndex || ctkIndex >= importIndex {
		t.Fatalf("drop-in/index=%d cdi/index=%d import/index=%d, want installs before import", dropinInstallIndex, ctkIndex, importIndex)
	}
	reloads := matchingCalls(calls, isSystemctlDaemonReload)
	if len(reloads) != 2 {
		t.Fatalf("daemon-reload calls = %d, want 2 (drop-in and service unit): %+v", len(reloads), reloads)
	}
	firstReloadIndex := firstCallIndex(calls, isSystemctlDaemonReload)
	if dropinInstallIndex >= firstReloadIndex || firstReloadIndex >= importIndex {
		t.Fatalf("drop-in install/index=%d daemon-reload/index=%d import/index=%d, want drop-in reload before import", dropinInstallIndex, firstReloadIndex, importIndex)
	}
	unitInstallIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "sudo" && hasArg(call.Args, "install") && hasArgSuffix(call.Args, "/etc/systemd/system/strimserver.service")
	})
	if unitInstallIndex < 0 {
		t.Fatalf("missing strimserver unit install call: %+v", calls)
	}
	lastReloadIndex := -1
	for index := len(calls) - 1; index >= 0; index-- {
		if isSystemctlDaemonReload(calls[index]) {
			lastReloadIndex = index
			break
		}
	}
	if unitInstallIndex >= lastReloadIndex {
		t.Fatalf("unit install/index=%d final daemon-reload/index=%d, want reload after unit install", unitInstallIndex, lastReloadIndex)
	}
}

func TestDeployFloorUnchangedDropinSkipsReinstallAndReload(t *testing.T) {
	scenario := deploytest.Scenario{Nvidia: &deploytest.NvidiaScenario{DriverVersion: floorVersion}}
	fixture := newFloorFixture(t, scenario, floorVersion, func(fixture *floorFixture) {
		writeFloorFile(t, fixture.sysrootPath(containerdDropinHost), string(fixture.dropin), 0o644)
	})
	result := fixture.run(t)
	requireFloorSuccess(t, result, "unchanged drop-in deploy")
	calls := fixture.calls(t)
	if installs := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoInstallTarget(call, containerdDropinHost)
	}); len(installs) != 0 {
		t.Fatalf("unchanged drop-in was reinstalled: %+v", installs)
	}
	reloads := matchingCalls(calls, isSystemctlDaemonReload)
	if len(reloads) != 1 {
		t.Fatalf("daemon-reload calls = %d, want 1 (service unit only): %+v", len(reloads), reloads)
	}
	unitInstallIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "sudo" && hasArg(call.Args, "install") && hasArgSuffix(call.Args, "/etc/systemd/system/strimserver.service")
	})
	reloadIndex := firstCallIndex(calls, isSystemctlDaemonReload)
	if unitInstallIndex < 0 || reloadIndex <= unitInstallIndex {
		t.Fatalf("unit install/index=%d daemon-reload/index=%d, want reload after unit install", unitInstallIndex, reloadIndex)
	}
	installedDropin, err := os.ReadFile(fixture.sysrootPath(containerdDropinHost))
	if err != nil {
		t.Fatalf("read drop-in: %v", err)
	}
	if string(installedDropin) != string(fixture.dropin) {
		t.Fatalf("drop-in content = %q, want %q", installedDropin, fixture.dropin)
	}
}

func TestDeployFloorArm64GeneratesAndInstallsCDI(t *testing.T) {
	cdiOutput := "{\"cdiVersion\":\"0.7.0\",\"arch\":\"arm64\",\"devices\":[]}\n"
	scenario := deploytest.Scenario{
		Nvidia: &deploytest.NvidiaScenario{
			DriverVersion: floorVersion,
			ComputeCap:    "7.5",
			CDIOutput:     cdiOutput,
		},
		Uname: &deploytest.UnameScenario{Machine: "aarch64"},
	}
	fixture := newFloorFixture(t, scenario, floorVersion, nil)
	result := fixture.run(t)
	requireFloorSuccess(t, result, "arm64 floor met deploy")
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"NVIDIA driver floor satisfied (" + floorVersion + ")",
		"generating the CDI device spec (arm64)",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("arm64 output missing %q:\n%s", want, combined)
		}
	}
	calls := fixture.calls(t)
	if len(matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isNvidiaCtkGenerate(call, fixture.sysrootPath(nvidiaCdiSpecHostPath))
	})) != 1 {
		t.Fatalf("arm64 deploy did not generate the CDI JSON spec: %+v", calls)
	}
	for _, installed := range []string{nvidiaCdiSpecHostPath, etcCdiSpecHostPath} {
		data, err := os.ReadFile(fixture.sysrootPath(installed))
		if err != nil {
			t.Fatalf("read %s: %v", installed, err)
		}
		if string(data) != cdiOutput {
			t.Fatalf("%s content = %q, want %q", installed, data, cdiOutput)
		}
	}
}
