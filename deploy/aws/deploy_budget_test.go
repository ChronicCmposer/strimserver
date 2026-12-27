package deploybudget

import (
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

type budgetFixture struct {
	session    *deploytest.Session
	layout     deploytest.Layout
	deploySh   string
	deployRoot string
	sysroot    string
	env        map[string]string
}

func writeTestFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func newBudgetFixture(t *testing.T, scenario deploytest.Scenario, prepare func(deployRoot string, sysroot string)) budgetFixture {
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
	deployRoot := filepath.Join(session.Root, "deploy-root")
	sysroot := session.SysrootDir
	for _, dir := range []string{
		filepath.Join(deployRoot, "config"),
		filepath.Join(sysroot, "run"),
		filepath.Join(sysroot, "etc", "containerd"),
		filepath.Join(sysroot, "etc", "systemd", "system"),
		filepath.Join(sysroot, "etc", "cdi"),
		filepath.Join(sysroot, "etc", "strim-ddns"),
		filepath.Join(sysroot, "var", "run", "cdi"),
	} {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatalf("mkdir %s: %v", dir, err)
		}
	}
	writeTestFile(t, filepath.Join(deployRoot, "imdslib.sh"),
		"get_public_ip() { printf '%s\\n' \"203.0.113.10\"; }\nget_instance_type() { printf '%s\\n' \"g4dn.xlarge\"; }\n", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "fish-deploy.sh"), "", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "strimserver.service"), "", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "strimserver-container.tar"), "", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "strim-ddns.service"), "", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "strim-ddns.timer"), "", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "containerd-nvme.conf"),
		"[Unit]\nConditionPathIsMountPoint=/mnt/nvme\n", 0o644)
	writeTestFile(t, filepath.Join(deployRoot, "config", "strimserver.env"),
		"ENABLE_DDNS=false\nDDNS_HOST=strim\nDDNS_DOMAIN=\n", 0o644)
	writeTestFile(t, filepath.Join(sysroot, "etc", "containerd", "config.toml"), string(canonical), 0o644)
	writeTestFile(t, filepath.Join(sysroot, "etc", "resolv.conf"), "", 0o644)
	writeTestFile(t, filepath.Join(sysroot, "etc", "hosts"), "", 0o644)
	procVersion := filepath.Join(session.Root, "proc-version")
	writeTestFile(t, procVersion,
		"NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.70.06  Release Build\n", 0o644)
	deviceNode := filepath.Join(session.Root, "nvidia0")
	writeTestFile(t, deviceNode, "", 0o644)
	if prepare != nil {
		prepare(deployRoot, sysroot)
	}
	env := map[string]string{
		"DEPLOY_ROOT":              deployRoot,
		"DEPLOY_LOGS_ROOT":         filepath.Join(deployRoot, "logs"),
		"DEPLOY_LOCK_FILE":         filepath.Join(sysroot, "run", "strimserver-deploy.lock"),
		"NVIDIA_PROC_VERSION_FILE": procVersion,
		"NVIDIA_DEVICE_NODE":       deviceNode,
	}
	return budgetFixture{
		session:    session,
		layout:     layout,
		deploySh:   filepath.Join(awsDir, "deploy.sh"),
		deployRoot: deployRoot,
		sysroot:    sysroot,
		env:        env,
	}
}

func (fixture budgetFixture) run(t *testing.T) deploytest.RunResult {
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

func (fixture budgetFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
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

func isCtrImport(call deploytest.CallRecord, archive string) bool {
	return call.Command == "ctr" && containsSequence(call.Args, "i", "import", archive)
}

func isContainerdRestart(call deploytest.CallRecord) bool {
	return call.Command == "systemctl" && containsSequence(call.Args, "restart", "containerd.service")
}

func isServiceUnitTouch(call deploytest.CallRecord) bool {
	for _, arg := range call.Args {
		if strings.Contains(arg, "strimserver.service") {
			return true
		}
	}
	return false
}

func requireSuccess(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func TestDeployBudgetFastPath(t *testing.T) {
	fixture := newBudgetFixture(t, deploytest.Scenario{}, nil)
	result := fixture.run(t)
	requireSuccess(t, result, "deploy.sh canonical fast path")
	calls := fixture.calls(t)

	if sleeps := matchingCalls(calls, func(call deploytest.CallRecord) bool { return call.Command == "sleep" }); len(sleeps) != 0 {
		t.Fatalf("fast path invoked sleep: %+v", sleeps)
	}
	if dnfCalls := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		if call.Command == "dnf" || call.Command == "dnf5" {
			return true
		}
		return call.Command == "sudo" && containsSequence(call.Args, "dnf")
	}); len(dnfCalls) != 0 {
		t.Fatalf("fast path invoked dnf: %+v", dnfCalls)
	}
	for _, call := range calls {
		for _, arg := range call.Args {
			if strings.Contains(arg, "setup-gpu") {
				t.Fatalf("fast path invoked setup-gpu.sh: %+v", call)
			}
		}
	}
	deploySource, err := os.ReadFile(fixture.deploySh)
	if err != nil {
		t.Fatalf("read deploy.sh: %v", err)
	}
	if strings.Contains(string(deploySource), "nvidia_ensure_driver_floor") {
		t.Fatalf("deploy.sh references nvidia_ensure_driver_floor")
	}
	if restarts := matchingCalls(calls, isContainerdRestart); len(restarts) != 0 {
		t.Fatalf("canonical config restarted containerd: %+v", restarts)
	}
	imports := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImport(call, "strimserver-container.tar")
	})
	if len(imports) != 1 {
		t.Fatalf("strimserver import calls = %d, want 1: %+v", len(imports), imports)
	}
	importIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isCtrImport(call, "strimserver-container.tar")
	})
	installIndex := firstCallIndex(calls, isServiceUnitTouch)
	if importIndex < 0 || installIndex < 0 || importIndex >= installIndex {
		t.Fatalf("import/index=%d service-unit/index=%d, want import before service unit", importIndex, installIndex)
	}
	canonical, err := os.ReadFile(filepath.Join(fixture.layout.WorkspaceDir, "deploy", "aws", "containerd-config.toml"))
	if err != nil {
		t.Fatalf("read canonical config: %v", err)
	}
	installed, err := os.ReadFile(filepath.Join(fixture.sysroot, "etc", "containerd", "config.toml"))
	if err != nil {
		t.Fatalf("read installed config: %v", err)
	}
	if string(installed) != string(canonical) {
		t.Fatalf("canonical deploy rewrote config: got %q want %q", installed, canonical)
	}
	state, err := fixture.session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if state.Hostname != "strimserver" {
		t.Fatalf("hostname state = %q, want strimserver", state.Hostname)
	}
}

func TestDeployBudgetChangedContainerdConfigRestartsBeforeImports(t *testing.T) {
	scenario := deploytest.Scenario{}
	fixture := newBudgetFixture(t, scenario, func(deployRoot string, sysroot string) {
		writeTestFile(t, filepath.Join(sysroot, "etc", "containerd", "config.toml"),
			"version = 2\nroot = '/stale'\n", 0o644)
	})
	result := fixture.run(t)
	requireSuccess(t, result, "deploy.sh changed containerd config")
	calls := fixture.calls(t)
	restarts := matchingCalls(calls, isContainerdRestart)
	if len(restarts) != 1 {
		t.Fatalf("containerd restart calls = %d, want 1: %+v", len(restarts), restarts)
	}
	restartIndex := firstCallIndex(calls, isContainerdRestart)
	importIndex := firstCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isCtrImport(call, "strimserver-container.tar")
	})
	if restartIndex < 0 || importIndex < 0 || restartIndex >= importIndex {
		t.Fatalf("restart/index=%d import/index=%d, want restart before import", restartIndex, importIndex)
	}
}

func TestDeployBudgetImportsRunInBackgroundAndJoinAtBarrier(t *testing.T) {
	scenario := deploytest.Scenario{Ctr: &deploytest.CtrScenario{ImportBarrier: 2}}
	fixture := newBudgetFixture(t, scenario, func(deployRoot string, sysroot string) {
		writeTestFile(t, filepath.Join(deployRoot, "config", "strimserver.env"),
			"ENABLE_DDNS=true\nDDNS_HOST=strim\nDDNS_DOMAIN=example.com\n", 0o644)
		writeTestFile(t, filepath.Join(deployRoot, "ddns-password"), "ddns-password-value\n", 0o600)
	})
	result := fixture.run(t)
	requireSuccess(t, result, "deploy.sh background import barrier")
	calls := fixture.calls(t)
	imports := matchingCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImport(call, "strimserver-container.tar") || isCtrImport(call, "strim-ddns-container.tar")
	})
	if len(imports) != 2 {
		t.Fatalf("import calls = %d, want 2: %+v", len(imports), imports)
	}
	serviceIndex := firstCallIndex(calls, isServiceUnitTouch)
	if serviceIndex < 0 {
		t.Fatalf("no service unit install after imports")
	}
	for _, call := range imports {
		index := firstCallIndex(calls, func(candidate deploytest.CallRecord) bool {
			return candidate.Seq == call.Seq
		})
		if index < 0 || index >= serviceIndex {
			t.Fatalf("import call seq=%d index=%d not before service unit index=%d", call.Seq, index, serviceIndex)
		}
	}
	state, err := fixture.session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if state.CtrImportsStarted != 2 {
		t.Fatalf("ctr imports started = %d, want 2", state.CtrImportsStarted)
	}
}

func TestDeployBudgetImportFailureNamesImageAndAborts(t *testing.T) {
	scenario := deploytest.Scenario{Ctr: &deploytest.CtrScenario{FailImportImages: []string{"strimserver"}}}
	fixture := newBudgetFixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("failed import deploy exited 0\nstdout:\n%s\nstderr:\n%s", result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "failed to import image(s): strimserver") {
		t.Fatalf("failure output did not name strimserver import:\n%s", combined)
	}
	if strings.Contains(combined, "images imported!") {
		t.Fatalf("failed import reported success:\n%s", combined)
	}
	calls := fixture.calls(t)
	if serviceCalls := matchingCalls(calls, isServiceUnitTouch); len(serviceCalls) != 0 {
		t.Fatalf("service unit touched after failed import: %+v", serviceCalls)
	}
}

func TestDeployBudgetStructuralTimeoutBounds(t *testing.T) {
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	awsDir := filepath.Join(layout.WorkspaceDir, "deploy", "aws")
	refresh := readTimeoutStartSec(t, filepath.Join(awsDir, "strim-ddns.service.template"))
	verify := readTimeoutStartSec(t, filepath.Join(awsDir, "strim-ddns-verify.service.template"))
	if refresh != 30 {
		t.Fatalf("refresh TimeoutStartSec = %d, want 30", refresh)
	}
	if verify != 140 {
		t.Fatalf("verify TimeoutStartSec = %d, want 140", verify)
	}
	if refresh >= 40 {
		t.Fatalf("refresh TimeoutStartSec = %d, want below 40s backstop", refresh)
	}
	if verify >= 150 {
		t.Fatalf("verify TimeoutStartSec = %d, want below 150s backstop", verify)
	}
	const m1Target = 60
	if total := m1Target + refresh + verify; total > 240 {
		t.Fatalf("M1 %d + refresh %d + verify %d = %d, want <= 240", m1Target, refresh, verify, total)
	}
	deploySourceBytes, err := os.ReadFile(filepath.Join(awsDir, "deploy.sh"))
	if err != nil {
		t.Fatalf("read deploy.sh: %v", err)
	}
	deploySource := string(deploySourceBytes)
	if !regexp.MustCompile(`M1_ELAPSED.*-gt 60|over 60s target`).MatchString(deploySource) {
		t.Fatalf("deploy.sh lost the 60s M1 target")
	}
	if regexp.MustCompile(`(?:^|[;&|\s])sleep[ \t]`).MatchString(deploySource) {
		t.Fatalf("deploy.sh contains an unbounded sleep command")
	}
}

func readTimeoutStartSec(t *testing.T, path string) int {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	pattern := regexp.MustCompile(`(?m)^TimeoutStartSec=(\S+)`)
	match := pattern.FindStringSubmatch(string(data))
	if match == nil {
		t.Fatalf("%s has no TimeoutStartSec", path)
	}
	value, err := strconv.Atoi(match[1])
	if err != nil {
		t.Fatalf("%s TimeoutStartSec %q is not an integer: %v", path, match[1], err)
	}
	return value
}
