package deploytest

import (
	"bytes"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

func runFake(t *testing.T, args ...string) (int, string, string) {
	t.Helper()
	var stdout bytes.Buffer
	var stderr bytes.Buffer
	code := FakeMain(args, strings.NewReader(""), &stdout, &stderr)
	return code, stdout.String(), stderr.String()
}

func TestFakeSystemctlStateAndCalls(t *testing.T) {
	session := newSessionForTest(t, Scenario{Systemctl: &SystemctlScenario{Units: map[string]SystemctlUnit{
		"demo.service":  {Exists: true},
		"other.service": {Exists: true, Active: true},
	}}})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "systemctl", "is-active", "--quiet", "demo.service")
	if code != 3 || stdout != "" || stderr != "" {
		t.Fatalf("is-active inactive = (%d, %q, %q)", code, stdout, stderr)
	}
	code, _, stderr = runFake(t, "systemctl", "enable", "--now", "demo.service")
	if code != 0 || stderr != "" {
		t.Fatalf("enable --now = (%d, %q)", code, stderr)
	}
	code, stdout, _ = runFake(t, "systemctl", "is-active", "demo.service")
	if code != 0 || stdout != "active\n" {
		t.Fatalf("is-active active = (%d, %q)", code, stdout)
	}
	code, stdout, _ = runFake(t, "systemctl", "show", "-p", "FragmentPath", "--value", "demo.service")
	if code != 0 || stdout != "/etc/systemd/system/demo.service\n" {
		t.Fatalf("show FragmentPath = (%d, %q)", code, stdout)
	}
	state, err := session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	unit := state.SystemctlUnits["demo.service"]
	if !unit.Exists || !unit.Active || !unit.Enabled {
		t.Fatalf("demo.service state = %+v", unit)
	}
	events, err := session.StateEvents()
	if err != nil {
		t.Fatalf("StateEvents: %v", err)
	}
	if len(events) != 1 || events[0].Kind != "systemctl" || events[0].Key != "demo.service" || events[0].Value != "enabled+active" {
		t.Fatalf("state events = %+v", events)
	}
	calls, err := session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	if len(calls) != 4 {
		t.Fatalf("calls = %d, want 4: %+v", len(calls), calls)
	}
	if calls[0].Command != "systemctl" || calls[0].Args[0] != "is-active" || calls[0].ExitCode != 3 {
		t.Fatalf("first call = %+v", calls[0])
	}
	for index := 1; index < len(calls); index++ {
		if calls[index-1].Seq >= calls[index].Seq {
			t.Fatalf("calls not ordered by sequence: %+v", calls)
		}
	}
}

func TestFakeResponseRulesAndLogging(t *testing.T) {
	session := newSessionForTest(t, Scenario{
		Responses: map[string]Response{
			"systemctl": {ExitCode: 1, Stderr: "generic\n"},
		},
		ResponseRules: []ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"show"}, Response: Response{Stdout: "{\"state\":\"active\"}\n"}},
		},
	})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "systemctl", "show", "demo.service")
	if code != 0 || stdout != "{\"state\":\"active\"}\n" || stderr != "" {
		t.Fatalf("rule response = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "systemctl", "restart", "demo.service")
	if code != 1 || stdout != "" || stderr != "generic\n" {
		t.Fatalf("generic response = (%d, %q, %q)", code, stdout, stderr)
	}
	calls, err := session.Calls()
	if err != nil {
		t.Fatal(err)
	}
	if len(calls) != 2 || calls[0].Command != "systemctl" || calls[0].Args[0] != "show" || calls[0].ExitCode != 0 || calls[0].Cwd == "" || calls[0].Pid == 0 {
		t.Fatalf("calls = %+v", calls)
	}
}

func TestFakeSudoPassThroughAndResponseHook(t *testing.T) {
	session := newSessionForTest(t, Scenario{
		ResponseRules: []ResponseRule{
			{Command: "sudo", ArgsPrefix: []string{"cat"}, Response: Response{ExitCode: 9, Stderr: "denied\n"}},
		},
	})
	script := filepath.Join(session.WorkDir, "sudo.sh")
	content := "#!/bin/bash\nsudo sh -c 'exit 7'\nprintf 'sudo-rc=%s\\n' \"$?\"\nsudo cat /etc/hostname\nprintf 'cat-rc=%s\\n' \"$?\"\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	result, err := session.RunScript(script)
	if err != nil {
		t.Fatalf("RunScript: %v", err)
	}
	if result.ExitCode != 0 || result.Stderr != "denied\n" {
		t.Fatalf("result = %+v", result)
	}
	if !strings.Contains(result.Stdout, "sudo-rc=7\n") || !strings.Contains(result.Stdout, "cat-rc=9\n") {
		t.Fatalf("stdout = %q", result.Stdout)
	}
	calls, err := session.Calls()
	if err != nil {
		t.Fatal(err)
	}
	if len(calls) != 2 || calls[0].Command != "sudo" {
		t.Fatalf("calls = %+v", calls)
	}
	if calls[0].ExitCode != 7 {
		t.Fatalf("sudo pass-through exit = %d", calls[0].ExitCode)
	}
	if calls[1].ExitCode != 9 || strings.Join(calls[1].Args, " ") != "cat /etc/hostname" {
		t.Fatalf("sudo hook call = %+v", calls[1])
	}
}

func TestFakeSudoStripsInstallOwnershipAndChownIsNoop(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	script := filepath.Join(session.WorkDir, "ownership.sh")
	target := filepath.Join(session.TempDir, "owned-file")
	content := "#!/bin/bash\nsudo install -m 0600 -o root -g root /dev/null \"$1\"\nsudo chown root:root \"$1\"\nstat -c '%a' \"$1\"\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	result, err := session.RunScript(script, target)
	if err != nil {
		t.Fatalf("RunScript: %v", err)
	}
	if result.ExitCode != 0 || result.Stdout != "600\n" {
		t.Fatalf("result = %+v", result)
	}
	calls, err := session.Calls()
	if err != nil {
		t.Fatal(err)
	}
	if len(calls) != 2 || calls[0].Command != "sudo" || calls[1].Command != "sudo" {
		t.Fatalf("calls = %+v", calls)
	}
	if !strings.Contains(strings.Join(calls[0].Args, " "), "-o root -g root") {
		t.Fatalf("install ownership flags were not logged: %+v", calls[0].Args)
	}
}

func TestFakeDefaultsForGuardCommands(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	t.Setenv(StateDirEnv, session.StateDir)
	if code, _, _ := runFake(t, "pgrep", "-f", "pattern"); code != 1 {
		t.Fatalf("pgrep default exit = %d, want 1", code)
	}
	if code, stdout, _ := runFake(t, "mountpoint", "-q", "/mnt/nvme"); code != 0 || stdout != "" {
		t.Fatalf("mountpoint -q = (%d, %q)", code, stdout)
	}
	if code, stdout, _ := runFake(t, "journalctl", "--show-cursor", "-n", "0"); code != 0 || !strings.Contains(stdout, "-- cursor:") {
		t.Fatalf("journalctl cursor = (%d, %q)", code, stdout)
	}
}

func TestFakeFlockLocksDescriptor(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "lock")
	first, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	defer first.Close()
	second, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	defer second.Close()
	var stdout bytes.Buffer
	var stderr bytes.Buffer
	code := handleFlock([]string{"-n", strconv.Itoa(int(first.Fd()))}, &stdout, &stderr)
	if code != 0 {
		t.Fatalf("first lock = %d stderr=%q", code, stderr.String())
	}
	code = handleFlock([]string{"-n", strconv.Itoa(int(second.Fd()))}, &stdout, &stderr)
	if code != 1 {
		t.Fatalf("second lock = %d, want 1", code)
	}
	code = handleFlock([]string{"-u", strconv.Itoa(int(first.Fd()))}, &stdout, &stderr)
	if code != 0 {
		t.Fatalf("unlock = %d stderr=%q", code, stderr.String())
	}
}

func TestFakeMainErrors(t *testing.T) {
	if code, _, stderr := runFake(t, "unknown-command"); code != 127 || !strings.Contains(stderr, "unknown command") {
		t.Fatalf("unknown command = (%d, %q)", code, stderr)
	}
	t.Setenv(StateDirEnv, "")
	if code, _, stderr := runFake(t, "chown"); code != 1 || !strings.Contains(stderr, StateDirEnv) {
		t.Fatalf("missing state dir = (%d, %q)", code, stderr)
	}
}
func TestFakeRealpathCanonicalizesExistingAndMissingPaths(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	t.Setenv(StateDirEnv, session.StateDir)
	base := t.TempDir()
	realDir := filepath.Join(base, "real", "nested")
	if err := os.MkdirAll(realDir, 0o755); err != nil {
		t.Fatal(err)
	}
	existing := filepath.Join(realDir, "file.txt")
	if err := os.WriteFile(existing, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	linkDir := filepath.Join(base, "link")
	if err := os.Symlink(realDir, linkDir); err != nil {
		t.Fatal(err)
	}
	resolvedExisting, err := filepath.EvalSymlinks(existing)
	if err != nil {
		t.Fatal(err)
	}
	code, stdout, stderr := runFake(t, "realpath", existing)
	if code != 0 || strings.TrimSpace(stdout) != resolvedExisting || stderr != "" {
		t.Fatalf("existing realpath = (%d, %q, %q), want %q", code, stdout, stderr, resolvedExisting)
	}
	missing := filepath.Join(base, "missing", "deep", "leaf")
	code, stdout, stderr = runFake(t, "realpath", "-m", "--", missing)
	if code != 0 || strings.TrimSpace(stdout) != missing || stderr != "" {
		t.Fatalf("missing realpath -m = (%d, %q, %q), want %q", code, stdout, stderr, missing)
	}
	wantMissing := filepath.Join(realDir, "new", "leaf")
	code, stdout, stderr = runFake(t, "realpath", "--canonicalize-missing", "--", filepath.Join(linkDir, "new", "leaf"))
	if code != 0 || strings.TrimSpace(stdout) != wantMissing || stderr != "" {
		t.Fatalf("realpath through symlink = (%d, %q, %q), want %q", code, stdout, stderr, wantMissing)
	}
	code, stdout, stderr = runFake(t, "realpath", missing)
	if code == 0 || stdout != "" || stderr == "" {
		t.Fatalf("missing realpath without -m = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "realpath", "-q", "-e", missing)
	if code == 0 || stdout != "" || stderr != "" {
		t.Fatalf("quiet missing realpath = (%d, %q, %q)", code, stdout, stderr)
	}
	current, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	relative := filepath.Join("fake-rel", "child")
	code, stdout, stderr = runFake(t, "realpath", "-m", relative)
	if code != 0 || strings.TrimSpace(stdout) != filepath.Join(current, relative) || stderr != "" {
		t.Fatalf("relative realpath -m = (%d, %q, %q)", code, stdout, stderr)
	}
}

func TestFakeSudoRemapsHostPathsIntoScenarioSysroot(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	script := filepath.Join(session.WorkDir, "sysroot.sh")
	content := "#!/bin/bash\nset -euo pipefail\nsudo mkdir -p /etc/demo\nprintf 'payload\\n' | sudo tee /etc/demo/out\nsudo cat /etc/demo/out\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	result, err := session.RunScript(script)
	if err != nil {
		t.Fatalf("RunScript: %v", err)
	}
	if result.ExitCode != 0 || result.Stdout != "payload\npayload\n" {
		t.Fatalf("result = %+v", result)
	}
	data, err := os.ReadFile(filepath.Join(session.SysrootDir, "etc", "demo", "out"))
	if err != nil {
		t.Fatalf("read sysroot output: %v", err)
	}
	if string(data) != "payload\n" {
		t.Fatalf("sysroot output = %q", data)
	}
}

func TestFakeResponseRuleArgsSuffix(t *testing.T) {
	session := newSessionForTest(t, Scenario{ResponseRules: []ResponseRule{
		{Command: "aws", ArgsPrefix: []string{"s3"}, ArgsSuffix: []string{"bucket"}, Response: Response{ExitCode: 9, Stderr: "denied\n"}},
	}})
	t.Setenv(StateDirEnv, session.StateDir)
	code, _, stderr := runFake(t, "aws", "s3", "cp", "bucket")
	if code != 9 || stderr != "denied\n" {
		t.Fatalf("suffix match = (%d, %q)", code, stderr)
	}
	if code, _, stderr = runFake(t, "aws", "s3", "cp", "other"); code != 0 || stderr != "" {
		t.Fatalf("suffix mismatch = (%d, %q)", code, stderr)
	}
	if code, _, stderr = runFake(t, "aws", "ec2", "bucket"); code != 0 || stderr != "" {
		t.Fatalf("prefix mismatch = (%d, %q)", code, stderr)
	}
}

func TestFakeCtrImportRefOverride(t *testing.T) {
	session := newSessionForTest(t, Scenario{Ctr: &CtrScenario{
		ImportRefs: map[string]string{"strimserver": "docker.io/library/unrelated-image:latest"},
	}})
	t.Setenv(StateDirEnv, session.StateDir)
	code, _, stderr := runFake(t, "ctr", "-n", "strimserver", "i", "import", "strimserver-container.tar")
	if code != 0 || stderr != "" {
		t.Fatalf("import = (%d, %q)", code, stderr)
	}
	code, stdout, stderr := runFake(t, "ctr", "-n", "strimserver", "images", "ls", "-q")
	if code != 0 || stderr != "" {
		t.Fatalf("list = (%d, %q)", code, stderr)
	}
	if strings.TrimSpace(stdout) != "docker.io/library/unrelated-image:latest" {
		t.Fatalf("list stdout = %q", stdout)
	}
	if strings.Contains(stdout, "strimserver:latest") {
		t.Fatalf("default ref leaked into override: %q", stdout)
	}
}

func TestFakeCtrImportTagListAndFailure(t *testing.T) {
	session := newSessionForTest(t, Scenario{Ctr: &CtrScenario{FailImportImages: []string{"broken"}}})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "ctr", "-n", "strimserver", "i", "import", "strimserver-container.tar")
	if code != 0 || stdout != "" || stderr != "" {
		t.Fatalf("import = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "ctr", "-n", "strimserver", "images", "tag", "--local", "--skip-reference-check", "--force", "docker.io/library/strimserver:latest", "strimserver:latest")
	if code != 0 || stdout != "" || stderr != "" {
		t.Fatalf("tag = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "ctr", "-n", "strimserver", "images", "ls", "-q")
	if code != 0 || stderr != "" {
		t.Fatalf("list = (%d, %q, %q)", code, stdout, stderr)
	}
	if !strings.Contains(stdout, "docker.io/library/strimserver:latest\n") || !strings.Contains(stdout, "strimserver:latest\n") {
		t.Fatalf("list stdout = %q", stdout)
	}
	code, _, stderr = runFake(t, "ctr", "-n", "strimserver", "images", "tag", "docker.io/library/missing:latest", "missing:latest")
	if code == 0 || !strings.Contains(stderr, "not found") {
		t.Fatalf("missing tag = (%d, %q)", code, stderr)
	}
	code, _, stderr = runFake(t, "ctr", "-n", "strimserver", "i", "import", "broken-container.tar")
	if code == 0 || !strings.Contains(stderr, "failed to import broken") {
		t.Fatalf("failed import = (%d, %q)", code, stderr)
	}
	state, err := session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if len(state.CtrImages) != 2 {
		t.Fatalf("state images = %v", state.CtrImages)
	}
}

func TestFakeTeeAndNvidiaCtkWriteFiles(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	t.Setenv(StateDirEnv, session.StateDir)
	target := filepath.Join(session.TempDir, "tee.log")
	code, _, stderr := runFakeWithStdin(t, "payload\n", "tee", "-a", "--output-error=warn", target)
	if code != 0 || stderr != "" {
		t.Fatalf("tee = (%d, %q)", code, stderr)
	}
	code, stdout, stderr := runFakeWithStdin(t, "tail\n", "tee", "-a", "--output-error=warn", target)
	if code != 0 || stderr != "" || stdout != "tail\n" {
		t.Fatalf("tee append = (%d, %q, %q)", code, stdout, stderr)
	}
	data, err := os.ReadFile(target)
	if err != nil {
		t.Fatal(err)
	}
	if string(data) != "payload\ntail\n" {
		t.Fatalf("tee file = %q", data)
	}
	code, _, stderr = runFake(t, "nvidia-ctk", "cdi", "generate", "--format=json", "--output=/var/run/cdi/nvidia.json")
	if code != 0 || stderr != "" {
		t.Fatalf("nvidia-ctk = (%d, %q)", code, stderr)
	}
	cdi, err := os.ReadFile(filepath.Join(session.SysrootDir, "var", "run", "cdi", "nvidia.json"))
	if err != nil {
		t.Fatalf("read CDI output: %v", err)
	}
	if !strings.Contains(string(cdi), "cdiVersion") {
		t.Fatalf("CDI output = %q", cdi)
	}
}

func runFakeWithStdin(t *testing.T, input string, args ...string) (int, string, string) {
	t.Helper()
	var stdout bytes.Buffer
	var stderr bytes.Buffer
	code := FakeMain(args, strings.NewReader(input), &stdout, &stderr)
	return code, stdout.String(), stderr.String()
}

func TestFakeNvidiaSmiModinfoUnameAndCtkScenario(t *testing.T) {
	cdi := "{\"cdiVersion\":\"0.7.0\",\"devices\":[{\"name\":\"0\"}]}\n"
	session := newSessionForTest(t, Scenario{
		Nvidia: &NvidiaScenario{DriverVersion: "610.0.0", ComputeCap: "7.5", CDIOutput: cdi},
		Uname:  &UnameScenario{Machine: "aarch64", Release: "6.1.0-test"},
	})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "modinfo", "-k", "6.1.0-test", "-F", "version", "nvidia")
	if code != 0 || stdout != "610.0.0\n" || stderr != "" {
		t.Fatalf("modinfo nvidia = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "modinfo", "-k", "6.1.0-test", "-F", "version", "nvidia-uvm")
	if code != 0 || stdout != "610.0.0\n" || stderr != "" {
		t.Fatalf("modinfo nvidia-uvm = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "nvidia-smi", "--query-gpu=driver_version", "--format=csv,noheader")
	if code != 0 || stdout != "610.0.0\n" || stderr != "" {
		t.Fatalf("nvidia-smi driver = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "nvidia-smi", "--query-gpu=compute_cap", "--format=csv,noheader")
	if code != 0 || stdout != "7.5\n" || stderr != "" {
		t.Fatalf("nvidia-smi compute_cap = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "nvidia-smi", "--query-gpu=driver_version,compute_cap", "--format=csv,noheader")
	if code != 0 || stdout != "610.0.0, 7.5\n" || stderr != "" {
		t.Fatalf("nvidia-smi combined = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "uname", "-m")
	if code != 0 || stdout != "aarch64\n" || stderr != "" {
		t.Fatalf("uname -m = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "uname", "-r")
	if code != 0 || stdout != "6.1.0-test\n" || stderr != "" {
		t.Fatalf("uname -r = (%d, %q, %q)", code, stdout, stderr)
	}
	code, _, stderr = runFake(t, "nvidia-ctk", "cdi", "generate", "--format=json", "--output=/var/run/cdi/nvidia.json")
	if code != 0 || stderr != "" {
		t.Fatalf("nvidia-ctk = (%d, %q)", code, stderr)
	}
	data, err := os.ReadFile(filepath.Join(session.SysrootDir, "var", "run", "cdi", "nvidia.json"))
	if err != nil {
		t.Fatalf("read CDI output: %v", err)
	}
	if string(data) != cdi {
		t.Fatalf("CDI output = %q, want %q", data, cdi)
	}
}

func TestFakeNvidiaSmiRejectsMissingQueryValue(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "nvidia-smi", "--query-gpu")
	if code != 1 || stdout != "" || !strings.Contains(stderr, "missing query fields") {
		t.Fatalf("nvidia-smi missing value = (%d, %q, %q)", code, stdout, stderr)
	}
}

func TestFakeCurlIMDSResponses(t *testing.T) {
	session := newSessionForTest(t, Scenario{IMDS: &IMDSScenario{Token: "tok-123", PublicIP: "203.0.113.10", InstanceType: "g4dn.xlarge"}})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "curl", "-sS", "--connect-timeout", "2", "--max-time", "5", "-X", "PUT", "http://169.254.169.254/latest/api/token", "-H", "X-aws-ec2-metadata-token-ttl-seconds: 21600")
	if code != 0 || stdout != "tok-123\n" || stderr != "" {
		t.Fatalf("token curl = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "curl", "-sS", "--connect-timeout", "2", "--max-time", "5", "-H", "X-aws-ec2-metadata-token: tok-123", "http://169.254.169.254/latest/meta-data/public-ipv4")
	if code != 0 || stdout != "203.0.113.10\n" || stderr != "" {
		t.Fatalf("public-ip curl = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "curl", "-sS", "--connect-timeout", "2", "--max-time", "5", "-H", "X-aws-ec2-metadata-token: tok-123", "http://169.254.169.254/latest/meta-data/instance-type")
	if code != 0 || stdout != "g4dn.xlarge\n" || stderr != "" {
		t.Fatalf("instance-type curl = (%d, %q, %q)", code, stdout, stderr)
	}
	empty := newSessionForTest(t, Scenario{IMDS: &IMDSScenario{}})
	t.Setenv(StateDirEnv, empty.StateDir)
	code, stdout, stderr = runFake(t, "curl", "-sS", "http://169.254.169.254/latest/meta-data/public-ipv4")
	if code != 0 || stdout != "" || stderr != "" {
		t.Fatalf("empty public-ip curl = (%d, %q, %q)", code, stdout, stderr)
	}
	code, stdout, stderr = runFake(t, "curl", "-sS", "http://example.invalid/other")
	if code != 0 || stdout != "" || stderr != "" {
		t.Fatalf("other curl = (%d, %q, %q)", code, stdout, stderr)
	}
}

func waitForStateEventForTest(t *testing.T, session *Session, kind string, key string) {
	t.Helper()
	deadline := time.Now().Add(2 * time.Second)
	for {
		events, err := session.StateEvents()
		if err != nil {
			t.Fatalf("StateEvents: %v", err)
		}
		for _, event := range events {
			if event.Kind == kind && event.Key == key {
				return
			}
		}
		if time.Now().After(deadline) {
			t.Fatalf("state event %s %s not recorded; events=%+v", kind, key, events)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func TestFakeSystemctlBlockStartsWaitsForRelease(t *testing.T) {
	session := newSessionForTest(t, Scenario{Systemctl: &SystemctlScenario{BlockStarts: []string{"blocked.service"}}})
	t.Setenv(StateDirEnv, session.StateDir)
	var stdout bytes.Buffer
	var stderr bytes.Buffer
	done := make(chan int, 1)
	go func() {
		done <- FakeMain([]string{"systemctl", "start", "blocked.service"}, strings.NewReader(""), &stdout, &stderr)
	}()
	waitForStateEventForTest(t, session, "systemctl_blocked", "blocked.service")
	if err := session.ReleaseBlock("systemctl", "blocked.service"); err != nil {
		t.Fatalf("ReleaseBlock: %v", err)
	}
	select {
	case code := <-done:
		if code != 0 || stderr.String() != "" {
			t.Fatalf("blocked start = (%d, %q)", code, stderr.String())
		}
	case <-time.After(2 * time.Second):
		t.Fatal("blocked systemctl start did not finish after release")
	}
	state, err := session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if !state.SystemctlUnits["blocked.service"].Active {
		t.Fatalf("blocked.service not active after release: %+v", state.SystemctlUnits["blocked.service"])
	}
}

func TestFakeCtrBlockImportsWaitsForRelease(t *testing.T) {
	session := newSessionForTest(t, Scenario{Ctr: &CtrScenario{BlockImports: []string{"blocked"}}})
	t.Setenv(StateDirEnv, session.StateDir)
	var stdout bytes.Buffer
	var stderr bytes.Buffer
	done := make(chan int, 1)
	go func() {
		done <- FakeMain([]string{"ctr", "-n", "strimserver", "i", "import", "blocked-container.tar"}, strings.NewReader(""), &stdout, &stderr)
	}()
	waitForStateEventForTest(t, session, "ctr_import_blocked", "blocked")
	if err := session.ReleaseBlock("ctr", "blocked"); err != nil {
		t.Fatalf("ReleaseBlock: %v", err)
	}
	select {
	case code := <-done:
		if code != 0 || stderr.String() != "" {
			t.Fatalf("blocked import = (%d, %q)", code, stderr.String())
		}
	case <-time.After(2 * time.Second):
		t.Fatal("blocked ctr import did not finish after release")
	}
	state, err := session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if !containsString(state.CtrImages, "docker.io/library/blocked:latest") {
		t.Fatalf("blocked import not recorded: %v", state.CtrImages)
	}
}

func TestFakeLsmodScenarioModules(t *testing.T) {
	session := newSessionForTest(t, Scenario{Nvidia: &NvidiaScenario{LoadedModules: []string{"nvidia"}}})
	t.Setenv(StateDirEnv, session.StateDir)
	code, stdout, stderr := runFake(t, "lsmod")
	if code != 0 || stderr != "" {
		t.Fatalf("lsmod = (%d, %q)", code, stderr)
	}
	if !strings.Contains(stdout, "nvidia ") || strings.Contains(stdout, "nvidia_uvm") {
		t.Fatalf("lsmod modules = %q", stdout)
	}
}
