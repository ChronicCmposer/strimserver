package deployrustfakehost

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const (
	v2DriverVersion = "620.70.06"
	v2PublicIP      = "203.0.113.10"
	v2CdiDevice     = "nvidia.com/gpu=0"
)

type v2Fixture struct {
	session    *deploytest.Session
	deploySh   string
	deployRoot string
	sysroot    string
	env        map[string]string
}

func writeV2File(t *testing.T, path string, content string, mode os.FileMode) {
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

func newV2Fixture(t *testing.T, scenario deploytest.Scenario, prepare func(*v2Fixture)) v2Fixture {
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
		t.Fatalf("read containerd drop-in: %v", err)
	}
	unitTemplate, err := os.ReadFile(filepath.Join(awsDir, "strimserver-v2.service"))
	if err != nil {
		t.Fatalf("read rendered v2 unit template: %v", err)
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
	writeV2File(t, filepath.Join(deployRoot, "imdslib.sh"),
		"get_public_ip() { printf '%s\\n' \""+v2PublicIP+"\"; }\nget_instance_type() { printf '%s\\n' \"g4dn.xlarge\"; }\n", 0o644)
	writeV2File(t, filepath.Join(deployRoot, "fish-deploy.sh"), "", 0o644)
	writeV2File(t, filepath.Join(deployRoot, "strimserver.service"), string(unitTemplate), 0o644)
	writeV2File(t, filepath.Join(deployRoot, "strimserver-container.tar"), "", 0o644)
	writeV2File(t, filepath.Join(deployRoot, "strim-ddns.service"), "", 0o644)
	writeV2File(t, filepath.Join(deployRoot, "strim-ddns.timer"), "", 0o644)
	writeV2File(t, filepath.Join(deployRoot, "containerd-nvme.conf"), string(dropin), 0o644)
	writeV2File(t, filepath.Join(deployRoot, "config", "strimserver.env"),
		"ENABLE_DDNS=false\nDDNS_HOST=strim\nDDNS_DOMAIN=\n", 0o644)
	writeV2File(t, filepath.Join(sysroot, "etc", "containerd", "config.toml"), string(canonical), 0o644)
	writeV2File(t, filepath.Join(sysroot, "etc", "resolv.conf"), "", 0o644)
	writeV2File(t, filepath.Join(sysroot, "etc", "hosts"), "", 0o644)
	procVersion := filepath.Join(session.Root, "proc-version")
	writeV2File(t, procVersion,
		"NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+v2DriverVersion+"  Release Build\n", 0o644)
	deviceNode := filepath.Join(session.Root, "nvidia0")
	writeV2File(t, deviceNode, "", 0o644)
	fixture := v2Fixture{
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
	}
	if prepare != nil {
		prepare(&fixture)
	}
	return fixture
}

func (fixture v2Fixture) run(t *testing.T) deploytest.RunResult {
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

func (fixture v2Fixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func (fixture v2Fixture) sysrootPath(hostPath string) string {
	return filepath.Join(fixture.sysroot, filepath.FromSlash(strings.TrimPrefix(hostPath, "/")))
}

func requireV2Success(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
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

func matchingV2Calls(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) []deploytest.CallRecord {
	var matched []deploytest.CallRecord
	for _, call := range calls {
		if match(call) {
			matched = append(matched, call)
		}
	}
	return matched
}

func firstV2CallIndex(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) int {
	for index, call := range calls {
		if match(call) {
			return index
		}
	}
	return -1
}

func isV2CtrImport(call deploytest.CallRecord, archive string) bool {
	return call.Command == "ctr" && containsSequence(call.Args, "i", "import", archive)
}

func isV2CtrImagesLsQuiet(call deploytest.CallRecord) bool {
	return call.Command == "ctr" && containsSequence(call.Args, "-n", "strimserver", "images", "ls", "-q")
}

func isV2CtrTag(call deploytest.CallRecord, shortRef string) bool {
	if call.Command != "ctr" || !containsSequence(call.Args, "-n", "strimserver", "images", "tag") || len(call.Args) == 0 {
		return false
	}
	return call.Args[len(call.Args)-1] == shortRef
}

func tagVerified(calls []deploytest.CallRecord, shortRef string) bool {
	tagIndex := firstV2CallIndex(calls, func(call deploytest.CallRecord) bool {
		return isV2CtrTag(call, shortRef)
	})
	if tagIndex < 0 {
		return false
	}
	for index := tagIndex + 1; index < len(calls); index++ {
		if calls[index].Command != "ctr" {
			continue
		}
		return isV2CtrImagesLsQuiet(calls[index])
	}
	return false
}

func isV2NvidiaCtkGenerate(call deploytest.CallRecord, outputPath string) bool {
	if call.Command != "nvidia-ctk" || !containsSequence(call.Args, "cdi", "generate", "--format=json") {
		return false
	}
	return hasArg(call.Args, "--output="+outputPath)
}

func v2FileExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func readV2WorkspaceFile(t *testing.T, relative string) string {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	data, err := os.ReadFile(filepath.Join(layout.WorkspaceDir, filepath.FromSlash(relative)))
	if err != nil {
		t.Fatalf("read %s: %v", relative, err)
	}
	return string(data)
}

func TestV2DeployImportsRendersAndCleansUpSingleImage(t *testing.T) {
	fixture := newV2Fixture(t, deploytest.Scenario{}, nil)
	result := fixture.run(t)
	requireV2Success(t, result, "v2 fake-host deploy")
	calls := fixture.calls(t)

	imports := matchingV2Calls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "ctr" && containsSequence(call.Args, "i", "import")
	})
	if len(imports) != 1 || !isV2CtrImport(imports[0], "strimserver-container.tar") {
		t.Fatalf("image import calls = %+v, want only strimserver-container.tar", imports)
	}
	for _, call := range calls {
		for _, arg := range call.Args {
			if strings.Contains(arg, "strimserver-go") || strings.Contains(arg, "strimserver-c-") {
				t.Fatalf("legacy image variant referenced: %+v", call)
			}
		}
	}
	unitPath := fixture.sysrootPath("/etc/systemd/system/strimserver.service")
	unitData, err := os.ReadFile(unitPath)
	if err != nil {
		t.Fatalf("read installed unit: %v", err)
	}
	unit := string(unitData)
	if !strings.Contains(unit, "--device "+v2CdiDevice) {
		t.Fatalf("installed unit missing host CDI device:\n%s", unit)
	}
	if regexp.MustCompile(`__GPU_CDI_DEVICE__|__IMAGE__|__CONTAINER__`).MatchString(unit) {
		t.Fatalf("installed unit retained build-time placeholder:\n%s", unit)
	}
	if !strings.Contains(unit, "strimserver:latest strimserver") {
		t.Fatalf("installed unit missing strimserver:latest strimserver:\n%s", unit)
	}
	if v2FileExists(filepath.Join(fixture.deployRoot, "strimserver.service")) {
		t.Fatal("bundled strimserver.service was not removed")
	}
	tagCalls := matchingV2Calls(calls, func(call deploytest.CallRecord) bool {
		return isV2CtrTag(call, "strimserver:latest")
	})
	if len(tagCalls) != 1 || !hasArg(tagCalls[0].Args, "--local") {
		t.Fatalf("short image tag calls = %+v, want one local tag", tagCalls)
	}
	if v2FileExists(filepath.Join(fixture.deployRoot, "strimserver-container.tar")) {
		t.Fatal("imported strimserver-container.tar was not removed")
	}
	passphrasePath := filepath.Join(fixture.deployRoot, "srt-passphrase")
	passphraseBytes, err := os.ReadFile(passphrasePath)
	if err != nil {
		t.Fatalf("read srt passphrase: %v", err)
	}
	passphrase := strings.TrimSpace(string(passphraseBytes))
	if len(passphrase) != 70 {
		t.Fatalf("srt passphrase length = %d, want 70", len(passphrase))
	}
	info, err := os.Stat(passphrasePath)
	if err != nil {
		t.Fatalf("stat srt passphrase: %v", err)
	}
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("srt passphrase mode = %#o, want 0600", info.Mode().Perm())
	}
	logMatches, err := filepath.Glob(filepath.Join(fixture.deployRoot, "logs", "deploy-*.log"))
	if err != nil {
		t.Fatalf("glob deploy logs: %v", err)
	}
	if len(logMatches) != 1 {
		t.Fatalf("deploy logs = %v, want 1", logMatches)
	}
	logData, err := os.ReadFile(logMatches[0])
	if err != nil {
		t.Fatalf("read deploy log: %v", err)
	}
	if strings.Contains(string(logData), passphrase) {
		t.Fatalf("deploy log leaked the SRT passphrase")
	}
}

func TestV2DeployArm64GeneratesAndInstallsCDI(t *testing.T) {
	scenario := deploytest.Scenario{Uname: &deploytest.UnameScenario{Machine: "aarch64"}}
	fixture := newV2Fixture(t, scenario, nil)
	result := fixture.run(t)
	requireV2Success(t, result, "arm64 v2 fake-host deploy")
	if !strings.Contains(result.Stdout+result.Stderr, "generating the CDI device spec (arm64)") {
		t.Fatalf("arm64 deploy did not report arm64 CDI generation:\n%s", result.Stdout+result.Stderr)
	}
	calls := fixture.calls(t)
	ctkCalls := matchingV2Calls(calls, func(call deploytest.CallRecord) bool {
		return isV2NvidiaCtkGenerate(call, fixture.sysrootPath("/var/run/cdi/nvidia.json"))
	})
	if len(ctkCalls) != 1 {
		t.Fatalf("nvidia-ctk CDI generate calls = %d, want 1: %+v", len(ctkCalls), calls)
	}
	copyCalls := matchingV2Calls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "sudo" && containsSequence(call.Args, "cp", "/var/run/cdi/nvidia.json", "/etc/cdi/nvidia.json")
	})
	if len(copyCalls) != 1 {
		t.Fatalf("CDI install copy calls = %d, want 1: %+v", len(copyCalls), copyCalls)
	}
	for _, path := range []string{"/var/run/cdi/nvidia.json", "/etc/cdi/nvidia.json"} {
		if !v2FileExists(fixture.sysrootPath(path)) {
			t.Fatalf("arm64 deploy did not create %s", path)
		}
	}
	unitData, err := os.ReadFile(fixture.sysrootPath("/etc/systemd/system/strimserver.service"))
	if err != nil {
		t.Fatalf("read installed unit: %v", err)
	}
	if !strings.Contains(string(unitData), "--device "+v2CdiDevice) {
		t.Fatalf("arm64 installed unit missing CDI device:\n%s", unitData)
	}
}

func TestV2DeployPreflightMissingToolRefusesBeforeLock(t *testing.T) {
	scenario := deploytest.Scenario{ResponseRules: []deploytest.ResponseRule{
		{
			Command:    "sudo",
			ArgsPrefix: []string{"-n", "sh", "-c", `command -v "$1"`, "_", "wget"},
			Response:   deploytest.Response{ExitCode: 1, Stderr: "simulated missing wget in secure_path\n"},
		},
		{
			Command:    "sudo",
			ArgsPrefix: []string{"-n", "test", "-x"},
			Response:   deploytest.Response{ExitCode: 1},
		},
		{
			Command:    "sudo",
			ArgsPrefix: []string{"test", "-x"},
			Response:   deploytest.Response{ExitCode: 1},
		},
	}}
	fixture := newV2Fixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("missing-tool deploy exited 0\nstdout:\n%s\nstderr:\n%s", result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"required host tool 'wget'",
		"probe rc",
		"simulated missing wget in secure_path",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("missing-tool output missing %q:\n%s", want, combined)
		}
	}
	if v2FileExists(filepath.Join(fixture.sysroot, "run", "strimserver-deploy.lock")) {
		t.Fatal("missing-tool preflight acquired the deploy lock")
	}
}

func TestV2DeployUnitInstallFailureRefusesWithCapturedOutput(t *testing.T) {
	scenario := deploytest.Scenario{ResponseRules: []deploytest.ResponseRule{
		{
			Command:    "sudo",
			ArgsPrefix: []string{"install", "-D", "-m", "644"},
			ArgsSuffix: []string{"/etc/systemd/system/strimserver.service"},
			Response:   deploytest.Response{ExitCode: 1, Stderr: "simulated unit install failure\n"},
		},
	}}
	fixture := newV2Fixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("unit-install refusal exited 0\nstdout:\n%s\nstderr:\n%s", result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"systemd unit install failed",
		"probe rc 1",
		"simulated unit install failure",
		"end captured output",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("unit-install refusal missing %q:\n%s", want, combined)
		}
	}
	if v2FileExists(fixture.sysrootPath("/etc/systemd/system/strimserver.service")) {
		t.Fatal("failed unit install left an installed unit")
	}
}

func TestV2DeployDDNSShortTagsEachImportedImage(t *testing.T) {
	fixture := newV2Fixture(t, deploytest.Scenario{}, func(fixture *v2Fixture) {
		writeV2File(t, filepath.Join(fixture.deployRoot, "config", "strimserver.env"),
			"ENABLE_DDNS=true\nDDNS_HOST=strim\nDDNS_DOMAIN=example.com\n", 0o644)
		writeV2File(t, filepath.Join(fixture.deployRoot, "ddns-password"), "ddns-secret\n", 0o600)
	})
	result := fixture.run(t)
	requireV2Success(t, result, "DDNS v2 fake-host deploy")
	calls := fixture.calls(t)
	for _, ref := range []string{"strimserver:latest", "strim-ddns:latest"} {
		tags := matchingV2Calls(calls, func(call deploytest.CallRecord) bool {
			return isV2CtrTag(call, ref)
		})
		if len(tags) != 1 {
			t.Fatalf("tag calls for %s = %d, want 1: %+v", ref, len(tags), tags)
		}
		if !tagVerified(calls, ref) {
			t.Fatalf("short ref %s was not verified by an images ls -q probe after tagging", ref)
		}
	}
	lsCalls := matchingV2Calls(calls, isV2CtrImagesLsQuiet)
	if len(lsCalls) != 4 {
		t.Fatalf("images ls -q probe calls = %d, want 4: %+v", len(lsCalls), lsCalls)
	}
	state, err := fixture.session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	for _, ref := range []string{"strimserver:latest", "strim-ddns:latest"} {
		found := false
		for _, stored := range state.CtrImages {
			if stored == ref {
				found = true
				break
			}
		}
		if !found {
			t.Fatalf("short ref %s missing from ctr state: %v", ref, state.CtrImages)
		}
	}
}

func TestV2DeployMissingImageRefRefusesLoudly(t *testing.T) {
	scenario := deploytest.Scenario{Ctr: &deploytest.CtrScenario{
		ImportRefs: map[string]string{"strimserver": "docker.io/library/unrelated-image:latest"},
	}}
	fixture := newV2Fixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode == 0 {
		t.Fatalf("missing-ref deploy exited 0\nstdout:\n%s\nstderr:\n%s", result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"strimserver image name probe failed",
		"probe rc 1",
		"no strimserver image matching",
		"unrelated-image:latest",
		"images imported!",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("missing-ref output missing %q:\n%s", want, combined)
		}
	}
	calls := fixture.calls(t)
	tagCalls := matchingV2Calls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "ctr" && containsSequence(call.Args, "images", "tag")
	})
	if len(tagCalls) != 0 {
		t.Fatalf("missing-ref deploy created short tags: %+v", tagCalls)
	}
	if v2FileExists(fixture.sysrootPath("/etc/systemd/system/strimserver.service")) {
		t.Fatal("missing-ref deploy installed the service unit")
	}
}

func TestDeployEF3OrphanGuardExcludesItsOwnArgv(t *testing.T) {
	source := readV2WorkspaceFile(t, "deploy/aws/deploy.sh")
	guardPattern := regexp.MustCompile(`(?m)^if timeout -k 5 5 pgrep -f '([^']+)' >/dev/null 2>&1; then$`)
	match := guardPattern.FindStringSubmatch(source)
	if match == nil {
		t.Fatal("orphan-import guard line not found")
	}
	guard := match[1]
	regex, err := regexp.Compile(guard)
	if err != nil {
		t.Fatalf("compile guard pattern %q: %v", guard, err)
	}
	selfArgv := "timeout -k 5 5 pgrep -f " + guard
	if regex.MatchString(selfArgv) {
		t.Fatalf("guard pattern %q matches its own timeout argv %q", guard, selfArgv)
	}
	realImport := "ctr -n strimserver i import strimserver-container.tar"
	if !regex.MatchString(realImport) {
		t.Fatalf("guard pattern %q does not match a real import %q", guard, realImport)
	}
}

func TestDeployEF5SourceWaitsAreBounded(t *testing.T) {
	fish := readV2WorkspaceFile(t, "deploy/aws/fish-deploy.sh")
	if !strings.Contains(fish, "timeout -k 10 300 wget --timeout=30 --tries=3") {
		t.Fatal("fish download lost its outer and wget timeout bounds")
	}
	lib := readV2WorkspaceFile(t, "deploy/aws/lib/deploy.sh")
	if !strings.Contains(lib, `timeout -k 5 60 "${restart_cmd[@]}"`) {
		t.Fatal("containerd restart lost its bounded timeout wrapper")
	}
	deploy := readV2WorkspaceFile(t, "deploy/aws/deploy.sh")
	networkExec := regexp.MustCompile(`(^|[;&|[:space:]])(ssh|curl|wget)([[:space:]]|$)`)
	allowedLine := regexp.MustCompile(`^[[:space:]]*#|printf|require_host_tools|lsmod modinfo`)
	for index, line := range strings.Split(deploy, "\n") {
		if networkExec.MatchString(line) && !allowedLine.MatchString(line) {
			t.Fatalf("deploy.sh line %d has unbounded network execution: %s", index+1, line)
		}
	}
}

const ef5TimeoutFunction = `timeout() {
  printf '%s\n' "$*" >> "$EF5_TIMEOUT_LOG"
  if [ "${1:-}" = "-k" ]; then
    shift 3
  fi
  "$@"
}
`

const ef5FishFixture = `set -uo pipefail
` + ef5TimeoutFunction + `wget() {
  local out=""
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -O) out="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  [ -z "$out" ] || : >"$out"
  return 0
}
sha256sum() { return 0; }
tar() { return 0; }
sudo() { return 0; }
rm() {
  local arg
  for arg in "$@"; do
    case "$arg" in /mnt/nvme/*) return 0 ;; esac
  done
  command rm "$@"
}
uname() { printf 'x86_64\n'; }
cd "$1" || exit 1
source "$2"
`

const ef5ContainerdFixture = `set -uo pipefail
` + ef5TimeoutFunction + `sudo() {
  local args=()
  local arg
  for arg in "$@"; do
    if [ "$arg" != "-n" ]; then
      args+=("$arg")
    fi
  done
  "${args[@]}"
}
systemctl() { return 0; }
source "$1"
deploy_apply_containerd_config "$2" "$3" sudo "$4"
`

func TestDeployEF5SourcedWaitsExecuteUnderTimeoutBounds(t *testing.T) {
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	session, err := deploytest.NewSession(deploytest.SessionOptions{BaseDir: t.TempDir(), Scenario: deploytest.Scenario{}})
	if err != nil {
		t.Fatalf("NewSession: %v", err)
	}
	t.Cleanup(func() {
		if err := session.Close(); err != nil {
			t.Errorf("Session.Close: %v", err)
		}
	})
	awsDir := filepath.Join(layout.WorkspaceDir, "deploy", "aws")
	fishLog := filepath.Join(session.WorkDir, "fish-timeout.log")
	writeV2File(t, fishLog, "", 0o644)
	fishWork := filepath.Join(session.WorkDir, "fish-work")
	writeV2File(t, filepath.Join(fishWork, "prompt_login.fish"), "prompt\n", 0o644)
	fishScript := filepath.Join(session.WorkDir, "fish-fixture.sh")
	writeV2File(t, fishScript, ef5FishFixture, 0o644)
	fishResult, err := session.Run(deploytest.RunOptions{
		Script: fishScript,
		Args:   []string{fishWork, filepath.Join(awsDir, "fish-deploy.sh")},
		Dir:    session.WorkDir,
		Env:    map[string]string{"EF5_TIMEOUT_LOG": fishLog},
	})
	if err != nil {
		t.Fatalf("run fish fixture: %v", err)
	}
	if fishResult.ExitCode != 0 {
		t.Fatalf("fish fixture exited %d\nstdout:\n%s\nstderr:\n%s", fishResult.ExitCode, fishResult.Stdout, fishResult.Stderr)
	}
	fishLogData, err := os.ReadFile(fishLog)
	if err != nil {
		t.Fatalf("read fish timeout log: %v", err)
	}
	if !strings.Contains(string(fishLogData), "-k 10 300 wget --timeout=30 --tries=3") {
		t.Fatalf("fish download did not execute through the timeout bound:\n%s", fishLogData)
	}

	containerdLog := filepath.Join(session.WorkDir, "containerd-timeout.log")
	writeV2File(t, containerdLog, "", 0o644)
	cfgPath := filepath.Join(session.WorkDir, "containerd.toml")
	writeV2File(t, cfgPath, "version = 2\n", 0o644)
	outPath := filepath.Join(session.WorkDir, "containerd.out")
	containerdScript := filepath.Join(session.WorkDir, "containerd-fixture.sh")
	writeV2File(t, containerdScript, ef5ContainerdFixture, 0o644)
	containerdResult, err := session.Run(deploytest.RunOptions{
		Script: containerdScript,
		Args: []string{
			filepath.Join(awsDir, "lib", "deploy.sh"),
			cfgPath,
			outPath,
			filepath.Join(awsDir, "containerd-config.toml"),
		},
		Dir: session.WorkDir,
		Env: map[string]string{"EF5_TIMEOUT_LOG": containerdLog},
	})
	if err != nil {
		t.Fatalf("run containerd fixture: %v", err)
	}
	if containerdResult.ExitCode != 0 {
		t.Fatalf("containerd fixture exited %d\nstdout:\n%s\nstderr:\n%s", containerdResult.ExitCode, containerdResult.Stdout, containerdResult.Stderr)
	}
	if strings.TrimSpace(containerdResult.Stdout) != "changed" {
		t.Fatalf("containerd fixture stdout = %q, want changed", containerdResult.Stdout)
	}
	containerdLogData, err := os.ReadFile(containerdLog)
	if err != nil {
		t.Fatalf("read containerd timeout log: %v", err)
	}
	if !strings.Contains(string(containerdLogData), "-k 5 60 sudo systemctl restart containerd.service") {
		t.Fatalf("containerd restart did not execute through the timeout bound:\n%s", containerdLogData)
	}
}

func TestDeployEF8V2ReusesIdentityWithoutProvisioning(t *testing.T) {
	provisioning := regexp.MustCompile(`aws[[:space:]]+(iam|logs|service-quotas)|create-log-group|attach-role-policy|put-retention-policy`)
	for _, relative := range []string{
		"deploy/aws/deploy.sh",
		"deploy/aws/setup-gpu.sh",
		"deploy/aws/lib/deploy.sh",
		"deploy/aws/lib/nvidia.sh",
	} {
		source := readV2WorkspaceFile(t, relative)
		if match := provisioning.FindString(source); match != "" {
			t.Fatalf("%s adds AWS provisioning %q", relative, match)
		}
	}
	deploy := readV2WorkspaceFile(t, "deploy/aws/deploy.sh")
	if !strings.Contains(deploy, "reuses the existing deploy identity, CDI spec") {
		t.Fatal("deploy.sh lost the existing-identity/CDI reuse statement")
	}
}
