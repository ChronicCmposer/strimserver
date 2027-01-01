package deployddns

import (
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"strimserver/tools/deploytest"
)

const (
	ddnsTestIP       = "203.0.113.10"
	ddnsTestHost     = "strim"
	ddnsTestDomain   = "example.com"
	ddnsTestFQDN     = "strim.example.com"
	ddnsTestDriver   = "620.70.06"
	ddnsTestToken    = "tok-203-0-113-10"
	ddnsTestInvokeID = "feedfacefeedfacefeedfacefeedface"
)

type ddnsFixture struct {
	session    *deploytest.Session
	layout     deploytest.Layout
	awsDir     string
	deploySh   string
	deployRoot string
	sysroot    string
	env        map[string]string
	canonical  []byte
	dropin     []byte
}

func writeDDNSFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func newDDNSFixture(t *testing.T, scenario deploytest.Scenario, prepare func(*ddnsFixture)) ddnsFixture {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	if scenario.Systemctl == nil {
		scenario.Systemctl = &deploytest.SystemctlScenario{}
	}
	if scenario.Systemctl.Units == nil {
		scenario.Systemctl.Units = map[string]deploytest.SystemctlUnit{}
	}
	if _, ok := scenario.Systemctl.Units["containerd"]; !ok {
		scenario.Systemctl.Units["containerd"] = deploytest.SystemctlUnit{Exists: true, Active: true, Enabled: true}
	}
	if scenario.IMDS == nil {
		scenario.IMDS = &deploytest.IMDSScenario{Token: ddnsTestToken, PublicIP: ddnsTestIP, InstanceType: "g4dn.xlarge"}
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
	imdslib, err := os.ReadFile(filepath.Join(awsDir, "imdslib.sh"))
	if err != nil {
		t.Fatalf("read imdslib.sh: %v", err)
	}
	deployRoot := filepath.Join(session.Root, "deploy-root")
	sysroot := session.SysrootDir
	for _, dir := range []string{
		filepath.Join(deployRoot, "config"),
		filepath.Join(deployRoot, "lib"),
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
	writeDDNSFile(t, filepath.Join(deployRoot, "imdslib.sh"), string(imdslib), 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "fish-deploy.sh"), "", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "strimserver.service"), "strimserver unit payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "strimserver-container.tar"), "strimserver image payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "strim-ddns.service"), "refresh unit payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "strim-ddns.timer"), "refresh timer payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "deploy.sh"), "bundle deploy payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "lib", "deploy.sh"), "bundle deploy lib payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "lib", "nvidia.sh"), "bundle nvidia lib payload\n", 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "containerd-nvme.conf"), string(dropin), 0o644)
	writeDDNSFile(t, filepath.Join(deployRoot, "config", "strimserver.env"),
		"ENABLE_DDNS=false\nDDNS_HOST="+ddnsTestHost+"\nDDNS_DOMAIN=\n", 0o644)
	writeDDNSFile(t, filepath.Join(sysroot, "etc", "containerd", "config.toml"), string(canonical), 0o644)
	writeDDNSFile(t, filepath.Join(sysroot, "etc", "systemd", "system", "containerd.service.d", "10-strimserver-nvme.conf"), string(dropin), 0o644)
	writeDDNSFile(t, filepath.Join(sysroot, "etc", "resolv.conf"), "", 0o644)
	writeDDNSFile(t, filepath.Join(sysroot, "etc", "hosts"), "", 0o644)
	procVersion := filepath.Join(session.Root, "proc-version")
	writeDDNSFile(t, procVersion,
		"NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  "+ddnsTestDriver+"  Release Build\n", 0o644)
	deviceNode := filepath.Join(session.Root, "nvidia0")
	writeDDNSFile(t, deviceNode, "", 0o644)
	fixture := ddnsFixture{
		session:    session,
		layout:     layout,
		awsDir:     awsDir,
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

func (fixture ddnsFixture) run(t *testing.T) deploytest.RunResult {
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

func (fixture ddnsFixture) start(t *testing.T) *deploytest.Process {
	t.Helper()
	process, err := fixture.session.Start(deploytest.RunOptions{
		Script: fixture.deploySh,
		Dir:    fixture.deployRoot,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("start deploy.sh: %v", err)
	}
	t.Cleanup(func() {
		_ = process.Kill()
	})
	return process
}

func (fixture ddnsFixture) enableDDNS(t *testing.T) {
	t.Helper()
	writeDDNSFile(t, filepath.Join(fixture.deployRoot, "config", "strimserver.env"),
		"ENABLE_DDNS=true\nDDNS_HOST="+ddnsTestHost+"\nDDNS_DOMAIN="+ddnsTestDomain+"\n", 0o644)
	writeDDNSFile(t, filepath.Join(fixture.deployRoot, "ddns-password"), "ddns-secret\n", 0o600)
}

func (fixture ddnsFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func (fixture ddnsFixture) sysrootPath(hostPath string) string {
	return filepath.Join(fixture.sysroot, filepath.FromSlash(strings.TrimPrefix(hostPath, "/")))
}

func (fixture ddnsFixture) latestLog(t *testing.T) string {
	t.Helper()
	matches, err := filepath.Glob(filepath.Join(fixture.deployRoot, "logs", "deploy-*.log"))
	if err != nil {
		t.Fatalf("glob deploy logs: %v", err)
	}
	if len(matches) == 0 {
		t.Fatalf("no deploy log found under %s", filepath.Join(fixture.deployRoot, "logs"))
	}
	sort.Strings(matches)
	return matches[len(matches)-1]
}

func containsSequenceDDNS(args []string, sequence ...string) bool {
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

func matchingDDNSCalls(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) []deploytest.CallRecord {
	var matched []deploytest.CallRecord
	for _, call := range calls {
		if match(call) {
			matched = append(matched, call)
		}
	}
	return matched
}

func firstDDNSCallIndex(calls []deploytest.CallRecord, match func(deploytest.CallRecord) bool) int {
	for index, call := range calls {
		if match(call) {
			return index
		}
	}
	return -1
}

func isSudoCall(call deploytest.CallRecord, sequence ...string) bool {
	return call.Command == "sudo" && containsSequenceDDNS(call.Args, sequence...)
}

func isSystemctlCall(call deploytest.CallRecord, sequence ...string) bool {
	return call.Command == "systemctl" && containsSequenceDDNS(call.Args, sequence...)
}

func isCtrImportCall(call deploytest.CallRecord, archive string) bool {
	return call.Command == "ctr" && containsSequenceDDNS(call.Args, "i", "import", archive)
}

func isAnyCtrImport(call deploytest.CallRecord) bool {
	return call.Command == "ctr" && containsSequenceDDNS(call.Args, "i", "import")
}

func isSudoInstallDDNS(call deploytest.CallRecord, suffix string) bool {
	if call.Command != "sudo" || !containsSequenceDDNS(call.Args, "install") {
		return false
	}
	for _, arg := range call.Args {
		if strings.HasSuffix(arg, suffix) {
			return true
		}
	}
	return false
}

func isSetupCall(call deploytest.CallRecord) bool {
	if isAnyCtrImport(call) {
		return true
	}
	if call.Command == "systemctl" {
		if containsSequenceDDNS(call.Args, "daemon-reload") ||
			containsSequenceDDNS(call.Args, "enable") ||
			containsSequenceDDNS(call.Args, "disable") ||
			containsSequenceDDNS(call.Args, "install") {
			return true
		}
	}
	if call.Command == "sudo" {
		if containsSequenceDDNS(call.Args, "install") ||
			containsSequenceDDNS(call.Args, "daemon-reload") ||
			containsSequenceDDNS(call.Args, "enable") ||
			containsSequenceDDNS(call.Args, "disable") {
			return true
		}
	}
	return false
}

func nonEmptyLines(text string) []string {
	var lines []string
	for _, line := range strings.Split(text, "\n") {
		line = strings.TrimRight(line, "\r")
		if line != "" {
			lines = append(lines, line)
		}
	}
	return lines
}

func lastNonEmptyLine(text string) string {
	lines := nonEmptyLines(text)
	if len(lines) == 0 {
		return ""
	}
	return lines[len(lines)-1]
}

func lineIndex(lines []string, match func(string) bool) int {
	for index, line := range lines {
		if match(line) {
			return index
		}
	}
	return -1
}

func fileExistsDDNS(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func requireDDNSSuccess(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func waitForDDNSEvent(t *testing.T, session *deploytest.Session, kind string, key string) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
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

var (
	m1LinePattern       = regexp.MustCompile(`^M1: service ready \(\d+s\)$`)
	m1OverrunPattern    = regexp.MustCompile(`^M1: service ready \(\d+s, over 60s target\)$`)
	m2LinePattern       = regexp.MustCompile(`^M2: DDNS verified, deploy complete \(\d+s\)$`)
	m2DisabledPattern   = regexp.MustCompile(`^M2: deploy complete \(DDNS disabled\)$`)
	credentialNoticePattern = regexp.MustCompile(`(?m)^SRT credentials are fetched by the OBS plugin over mTLS; the passphrase stays on the host at .+ \(0600\)$`)
	boundedSystemctlSrc = regexp.MustCompile(`sudo timeout -k 5 [0-9]+ systemctl (start|stop|disable)`)
	sleepCommandSource  = regexp.MustCompile(`(?:^|[;&|\s])sleep[ \t]`)
)

func TestDDNSBlockingEnabledHappyPath(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	result := fixture.run(t)
	requireDDNSSuccess(t, result, "enabled DDNS deploy")

	stdoutLines := nonEmptyLines(result.Stdout)
	if len(stdoutLines) == 0 || !m2LinePattern.MatchString(stdoutLines[len(stdoutLines)-1]) {
		t.Fatalf("M2 is not the last stdout line:\n%s", result.Stdout)
	}
	m1Index := lineIndex(stdoutLines, func(line string) bool { return m1LinePattern.MatchString(line) })
	m2Index := lineIndex(stdoutLines, func(line string) bool { return m2LinePattern.MatchString(line) })
	if m1Index < 0 || m2Index < 0 || m1Index >= m2Index {
		t.Fatalf("M1 index=%d M2 index=%d, want M1 before M2:\n%s", m1Index, m2Index, result.Stdout)
	}

	if len(credentialNoticePattern.FindAllString(result.Stderr, -1)) != 1 {
		t.Fatalf("stderr missing single SRT credential notice:\n%s", result.Stderr)
	}
	passphrase := readDeployPassphrase(t, fixture)
	if strings.Contains(result.Stdout, passphrase) || strings.Contains(result.Stderr, passphrase) {
		t.Fatalf("deploy output leaked the SRT passphrase:\n%s", result.Stdout)
	}
	logPath := fixture.latestLog(t)
	logData, err := os.ReadFile(logPath)
	if err != nil {
		t.Fatalf("read deploy log: %v", err)
	}
	logText := string(logData)
	if strings.Contains(logText, passphrase) || strings.Contains(logText, "configure-local-encoder") {
		t.Fatalf("deploy log leaked the SRT passphrase:\n%s", logText)
	}
	if !m2LinePattern.MatchString(lastNonEmptyLine(logText)) {
		t.Fatalf("deploy log does not end with M2:\n%s", logText)
	}
	if !strings.Contains(logText, "M1: service ready") {
		t.Fatalf("deploy log missing M1:\n%s", logText)
	}
	if info, err := os.Stat(logPath); err != nil || info.Mode().Perm() != 0o640 {
		t.Fatalf("deploy log mode = %v, want 0640", info)
	}
	if info, err := os.Stat(filepath.Join(fixture.deployRoot, "logs")); err != nil || info.Mode().Perm() != 0o755 {
		t.Fatalf("deploy log dir mode = %v, %v, want 0755", info, err)
	}
	lastRC, err := os.ReadFile(filepath.Join(fixture.deployRoot, "logs", "deploy-last.rc"))
	if err != nil || strings.TrimSpace(string(lastRC)) != "0" {
		t.Fatalf("deploy-last.rc = %q, %v", lastRC, err)
	}

	calls := fixture.calls(t)
	refreshMatch := func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "40", "systemctl", "start", "strim-ddns.service")
	}
	verifyMatch := func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "150", "systemctl", "start", "strim-ddns-verify.service")
	}
	refreshCalls := matchingDDNSCalls(calls, refreshMatch)
	verifyCalls := matchingDDNSCalls(calls, verifyMatch)
	if len(refreshCalls) != 1 {
		t.Fatalf("refresh start calls = %d, want 1: %+v", len(refreshCalls), refreshCalls)
	}
	if len(verifyCalls) != 1 {
		t.Fatalf("verify start calls = %d, want 1: %+v", len(verifyCalls), verifyCalls)
	}
	refreshIndex := firstDDNSCallIndex(calls, refreshMatch)
	verifyIndex := firstDDNSCallIndex(calls, verifyMatch)
	if refreshIndex < 0 || verifyIndex < 0 || refreshIndex >= verifyIndex {
		t.Fatalf("refresh/index=%d verify/index=%d, want refresh before verify", refreshIndex, verifyIndex)
	}
	if starts := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSystemctlCall(call, "start", "strim-ddns.service") || isSystemctlCall(call, "start", "strim-ddns-verify.service")
	}); len(starts) != 2 {
		t.Fatalf("systemctl DDNS start calls = %d, want 2: %+v", len(starts), starts)
	}
	for index, call := range calls {
		if index > refreshIndex && index < verifyIndex {
			isFollower := call.Command == "journalctl" || isSudoCall(call, "journalctl")
			isRefreshStart := isSystemctlCall(call, "start", "strim-ddns.service")
			if !isFollower && !isRefreshStart {
				t.Fatalf("DDNS block call between refresh and verify is not the follower: %+v", call)
			}
		}
		if isSetupCall(call) && (index >= refreshIndex || index >= verifyIndex) {
			t.Fatalf("setup call ran after the DDNS starts: %+v", call)
		}
	}

	importCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImportCall(call, "strimserver-container.tar") || isCtrImportCall(call, "strim-ddns-container.tar")
	})
	if len(importCalls) != 2 {
		t.Fatalf("image imports = %d, want 2: %+v", len(importCalls), importCalls)
	}
	strimserverImports := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImportCall(call, "strimserver-container.tar")
	})
	strimDDNSImports := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImportCall(call, "strim-ddns-container.tar")
	})
	if len(strimserverImports) != 1 || len(strimDDNSImports) != 1 {
		t.Fatalf("import counts strimserver=%d strim-ddns=%d, want 1 each", len(strimserverImports), len(strimDDNSImports))
	}
	importIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isCtrImportCall(call, "strim-ddns-container.tar")
	})
	if importIndex < 0 || importIndex >= refreshIndex {
		t.Fatalf("strim-ddns import/index=%d refresh/index=%d, want import before DDNS block", importIndex, refreshIndex)
	}
	disableIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "10", "systemctl", "disable", "strim-ddns-verify.service")
	})
	enableIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "30", "systemctl", "enable", "--now", "strim-ddns.timer")
	})
	if disableIndex < 0 || enableIndex < 0 || disableIndex >= enableIndex {
		t.Fatalf("verify disable/index=%d timer enable/index=%d, want disable before enable", disableIndex, enableIndex)
	}
	if enableIndex >= refreshIndex {
		t.Fatalf("timer enable/index=%d refresh/index=%d, want timer enabled before DDNS block", enableIndex, refreshIndex)
	}
	verifyUnitPath := fixture.sysrootPath("/etc/systemd/system/strim-ddns-verify.service")
	verifyUnitData, err := os.ReadFile(verifyUnitPath)
	if err != nil {
		t.Fatalf("read installed verify unit: %v", err)
	}
	verifyUnit := string(verifyUnitData)
	for _, want := range []string{
		ddnsTestIP,
		"attempt ",
		"verified after ",
		`check "$$DDNS_HOST" "$$DDNS_DOMAIN" "` + ddnsTestIP + `"`,
	} {
		if !strings.Contains(verifyUnit, want) {
			t.Fatalf("installed verify unit missing %q:\n%s", want, verifyUnit)
		}
	}
	for _, forbidden := range []string{"__EXPECTED_IP__", "2>/dev/null", "seq 1 24"} {
		if strings.Contains(verifyUnit, forbidden) {
			t.Fatalf("installed verify unit contains %q:\n%s", forbidden, verifyUnit)
		}
	}
	refreshUnitData, err := os.ReadFile(fixture.sysrootPath("/etc/systemd/system/strim-ddns.service"))
	if err != nil || string(refreshUnitData) != "refresh unit payload\n" {
		t.Fatalf("installed refresh unit = %q, %v", refreshUnitData, err)
	}
	timerData, err := os.ReadFile(fixture.sysrootPath("/etc/systemd/system/strim-ddns.timer"))
	if err != nil || string(timerData) != "refresh timer payload\n" {
		t.Fatalf("installed timer = %q, %v", timerData, err)
	}
	for _, source := range []string{"strim-ddns.service", "strim-ddns.timer", "ddns-password"} {
		if fileExistsDDNS(filepath.Join(fixture.deployRoot, source)) {
			t.Fatalf("source payload %s was not removed", source)
		}
	}
	installedPassword, err := os.ReadFile(fixture.sysrootPath("/etc/strim-ddns/password"))
	if err != nil || string(installedPassword) != "ddns-secret\n" {
		t.Fatalf("installed DDNS password = %q, %v", installedPassword, err)
	}

	if cursorCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "--show-cursor", "-n", "0")
	}); len(cursorCalls) != 1 {
		t.Fatalf("cursor capture calls = %d, want 1: %+v", len(cursorCalls), cursorCalls)
	}

	if guardCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "pgrep" && containsSequenceDDNS(call.Args, "-f")
	}); len(guardCalls) != 1 {
		t.Fatalf("orphan import guard calls = %d, want 1: %+v", len(guardCalls), guardCalls)
	}
	guardIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "pgrep" && containsSequenceDDNS(call.Args, "-f")
	})
	mountIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return call.Command == "mountpoint"
	})
	if guardIndex < 0 || mountIndex < 0 || guardIndex >= mountIndex {
		t.Fatalf("guard/index=%d mountpoint/index=%d, want guard before consuming work", guardIndex, mountIndex)
	}
	if disabledCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSystemctlCall(call, "disable", "--now", "strim-ddns.timer") ||
			isSudoCall(call, "systemctl", "disable", "--now", "strim-ddns.timer")
	}); len(disabledCalls) != 0 {
		t.Fatalf("disabled-path disables ran in enabled deploy: %+v", disabledCalls)
	}
	wantTokenCall := false
	wantPublicIPCall := false
	for _, call := range matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool { return call.Command == "curl" }) {
		if !containsSequenceDDNS(call.Args, "--connect-timeout", "2") || !containsSequenceDDNS(call.Args, "--max-time", "5") {
			t.Fatalf("curl call not bounded: %+v", call)
		}
		if containsSequenceDDNS(call.Args, "PUT", "http://169.254.169.254/latest/api/token") &&
			containsSequenceDDNS(call.Args, "X-aws-ec2-metadata-token-ttl-seconds: 21600") {
			wantTokenCall = true
		}
		if containsSequenceDDNS(call.Args, "http://169.254.169.254/latest/meta-data/public-ipv4") &&
			containsSequenceDDNS(call.Args, "X-aws-ec2-metadata-token: "+ddnsTestToken) {
			wantPublicIPCall = true
		}
	}
	if !wantTokenCall || !wantPublicIPCall {
		t.Fatalf("IMDS token/public-ip curl contract missing: token=%v publicIP=%v", wantTokenCall, wantPublicIPCall)
	}

	state, err := fixture.session.State()
	if err != nil {
		t.Fatalf("State: %v", err)
	}
	if !state.SystemctlUnits["strim-ddns.service"].Active || !state.SystemctlUnits["strim-ddns-verify.service"].Active {
		t.Fatalf("DDNS units not active after deploy: %+v", state.SystemctlUnits)
	}
	if !state.SystemctlUnits["strim-ddns.timer"].Enabled {
		t.Fatalf("DDNS timer not enabled: %+v", state.SystemctlUnits["strim-ddns.timer"])
	}
	for _, cleaned := range []string{
		filepath.Join(fixture.deployRoot, "deploy.sh"),
		filepath.Join(fixture.deployRoot, "lib", "deploy.sh"),
		filepath.Join(fixture.deployRoot, "lib", "nvidia.sh"),
	} {
		if fileExistsDDNS(cleaned) {
			t.Fatalf("success cleanup left %s", cleaned)
		}
	}
	if fileExistsDDNS(filepath.Join(fixture.deployRoot, "lib")) {
		t.Fatalf("success cleanup left lib directory")
	}
}

func TestDDNSBlockingRefreshFailureExits3(t *testing.T) {
	scenario := deploytest.Scenario{
		ResponseRules: []deploytest.ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"start", "strim-ddns.service"}, Response: deploytest.Response{ExitCode: 1, Stderr: "refresh boom\n"}},
		},
	}
	fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	result := fixture.run(t)
	if result.ExitCode != 3 {
		t.Fatalf("refresh failure exited %d, want 3\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "DDNS refresh (strim-ddns.service)") || !strings.Contains(combined, "refresh boom") {
		t.Fatalf("refresh failure missing stage/output:\n%s", combined)
	}
	if !strings.Contains(result.Stdout, "M1: service ready") || strings.Contains(result.Stdout, "M2:") {
		t.Fatalf("refresh failure milestone output wrong:\n%s", result.Stdout)
	}
	calls := fixture.calls(t)
	if len(matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImportCall(call, "strimserver-container.tar")
	})) != 1 {
		t.Fatalf("strimserver import did not stay in place: %+v", calls)
	}
	if len(matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "150", "systemctl", "start", "strim-ddns-verify.service")
	})) != 0 {
		t.Fatalf("verify start ran after refresh failure: %+v", calls)
	}
	if !fileExistsDDNS(fixture.sysrootPath("/etc/systemd/system/strim-ddns-verify.service")) {
		t.Fatalf("pre-M1 verify unit install did not stay in place")
	}
	if !fileExistsDDNS(fixture.sysrootPath("/etc/systemd/system/strim-ddns.service")) {
		t.Fatalf("pre-M1 refresh unit install did not stay in place")
	}
	if !fileExistsDDNS(filepath.Join(fixture.deployRoot, "deploy.sh")) {
		t.Fatalf("failed deploy removed its payload")
	}
	lastRC, err := os.ReadFile(filepath.Join(fixture.deployRoot, "logs", "deploy-last.rc"))
	if err != nil || strings.TrimSpace(string(lastRC)) != "3" {
		t.Fatalf("deploy-last.rc = %q, %v", lastRC, err)
	}
}

func TestDDNSBlockingRefreshBackstopExits4(t *testing.T) {
	scenario := deploytest.Scenario{
		ResponseRules: []deploytest.ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"start", "strim-ddns.service"}, Response: deploytest.Response{ExitCode: 124}},
		},
	}
	fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	result := fixture.run(t)
	if result.ExitCode != 4 {
		t.Fatalf("refresh backstop exited %d, want 4\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "DDNS refresh (strim-ddns.service) backstop") || !strings.Contains(combined, "strim-ddns.service") {
		t.Fatalf("refresh backstop output missing stage:\n%s", combined)
	}
	calls := fixture.calls(t)
	if stops := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "150", "systemctl", "stop", "strim-ddns.service")
	}); len(stops) != 1 {
		t.Fatalf("refresh backstop stop calls = %d, want 1: %+v", len(stops), stops)
	}
	if strings.Contains(result.Stdout, "M2:") {
		t.Fatalf("refresh backstop printed M2:\n%s", result.Stdout)
	}
}

func TestDDNSBlockingVerifyFailureExits3WithScopedJournal(t *testing.T) {
	scenario := deploytest.Scenario{
		Systemctl: &deploytest.SystemctlScenario{Units: map[string]deploytest.SystemctlUnit{
			"containerd": {Exists: true, Active: true, Enabled: true},
			"strim-ddns-verify.service": {
				Exists:     true,
				Properties: map[string]string{"InvocationID": ddnsTestInvokeID},
			},
		}},
		ResponseRules: []deploytest.ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"start", "strim-ddns-verify.service"}, Response: deploytest.Response{ExitCode: 1, Stderr: "verify boom\n"}},
		},
	}
	fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	result := fixture.run(t)
	if result.ExitCode != 3 {
		t.Fatalf("verify failure exited %d, want 3\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "DDNS verification (strim-ddns-verify.service)") || !strings.Contains(combined, "verify boom") {
		t.Fatalf("verify failure output missing stage/error:\n%s", combined)
	}
	if !strings.Contains(combined, "Inspect: sudo journalctl -u strim-ddns-verify") {
		t.Fatalf("verify failure missing remediation:\n%s", combined)
	}
	if strings.Contains(result.Stdout, "M2:") {
		t.Fatalf("verify failure printed M2:\n%s", result.Stdout)
	}
	calls := fixture.calls(t)
	if tailCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "_SYSTEMD_INVOCATION_ID="+ddnsTestInvokeID, "-n", "20")
	}); len(tailCalls) != 1 {
		t.Fatalf("invocation-scoped journal tail calls = %d, want 1: %+v", len(tailCalls), tailCalls)
	}
	if stops := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "150", "systemctl", "stop", "strim-ddns-verify.service")
	}); len(stops) != 0 {
		t.Fatalf("plain verify failure ran backstop stop: %+v", stops)
	}
}

func TestDDNSBlockingVerifyBackstopExits4(t *testing.T) {
	scenario := deploytest.Scenario{
		ResponseRules: []deploytest.ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"start", "strim-ddns-verify.service"}, Response: deploytest.Response{ExitCode: 137}},
		},
	}
	fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	result := fixture.run(t)
	if result.ExitCode != 4 {
		t.Fatalf("verify backstop exited %d, want 4\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "DDNS verify (strim-ddns-verify.service) backstop") {
		t.Fatalf("verify backstop output missing stage:\n%s", combined)
	}
	calls := fixture.calls(t)
	if stops := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "timeout", "-k", "5", "150", "systemctl", "stop", "strim-ddns-verify.service")
	}); len(stops) != 1 {
		t.Fatalf("verify backstop stop calls = %d, want 1: %+v", len(stops), stops)
	}
}

func TestDDNSBlockingVerifyStopFailureWarnsAndExits4(t *testing.T) {
	scenario := deploytest.Scenario{
		ResponseRules: []deploytest.ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"start", "strim-ddns-verify.service"}, Response: deploytest.Response{ExitCode: 137}},
			{Command: "systemctl", ArgsPrefix: []string{"stop", "strim-ddns-verify.service"}, Response: deploytest.Response{ExitCode: 1}},
		},
	}
	fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	result := fixture.run(t)
	if result.ExitCode != 4 {
		t.Fatalf("stop failure exited %d, want 4\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "unit may still be running; inspect systemctl status strim-ddns-verify.service") {
		t.Fatalf("stop failure missing warning:\n%s", combined)
	}
}

func TestDDNSDisabledDisablePath(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, nil)
	result := fixture.run(t)
	requireDDNSSuccess(t, result, "disabled DDNS deploy")
	if !m2DisabledPattern.MatchString(lastNonEmptyLine(result.Stdout)) {
		t.Fatalf("disabled M2 is not the last stdout line:\n%s", result.Stdout)
	}
	if len(credentialNoticePattern.FindAllString(result.Stderr, -1)) != 1 {
		t.Fatalf("disabled stderr missing single SRT credential notice:\n%s", result.Stderr)
	}
	passphrase := readDeployPassphrase(t, fixture)
	if strings.Contains(result.Stdout, passphrase) || strings.Contains(result.Stderr, passphrase) {
		t.Fatalf("disabled deploy output leaked the SRT passphrase:\n%s", result.Stdout)
	}
	calls := fixture.calls(t)
	for _, want := range []func(deploytest.CallRecord) bool{
		func(call deploytest.CallRecord) bool {
			return isSudoCall(call, "timeout", "-k", "5", "10", "systemctl", "disable", "--now", "strim-ddns.timer")
		},
		func(call deploytest.CallRecord) bool {
			return isSudoCall(call, "timeout", "-k", "5", "10", "systemctl", "disable", "strim-ddns-verify.service")
		},
		func(call deploytest.CallRecord) bool {
			return isSudoCall(call, "timeout", "-k", "5", "10", "systemctl", "stop", "strim-ddns.service", "strim-ddns-verify.service")
		},
	} {
		if len(matchingDDNSCalls(calls, want)) != 1 {
			t.Fatalf("disabled path missing bounded call: %+v", calls)
		}
	}
	if installs := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoInstallDDNS(call, "strim-ddns")
	}); len(installs) != 0 {
		t.Fatalf("disabled path installed DDNS units: %+v", installs)
	}
	if starts := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSystemctlCall(call, "start", "strim-ddns.service") || isSystemctlCall(call, "start", "strim-ddns-verify.service")
	}); len(starts) != 0 {
		t.Fatalf("disabled path started DDNS units: %+v", starts)
	}
	if imports := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isCtrImportCall(call, "strim-ddns-container.tar")
	}); len(imports) != 0 {
		t.Fatalf("disabled path imported DDNS image: %+v", imports)
	}
	for _, unit := range []string{"strim-ddns.service", "strim-ddns.timer", "strim-ddns-verify.service"} {
		if fileExistsDDNS(fixture.sysrootPath("/etc/systemd/system/" + unit)) {
			t.Fatalf("disabled path installed %s", unit)
		}
	}
}

func TestDDNSMissingConfigFailsFastBeforeImports(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "config", "strimserver.env"),
			"ENABLE_DDNS=true\nDDNS_HOST="+ddnsTestHost+"\nDDNS_DOMAIN=\n", 0o644)
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "ddns-password"), "ddns-secret\n", 0o600)
	})
	result := fixture.run(t)
	if result.ExitCode != 1 {
		t.Fatalf("missing config exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "DDNS_DOMAIN") || !strings.Contains(combined, "Dynamic DNS configuration is missing") {
		t.Fatalf("missing config output wrong:\n%s", combined)
	}
	if strings.Contains(result.Stdout, "M1:") {
		t.Fatalf("missing config printed M1:\n%s", result.Stdout)
	}
	calls := fixture.calls(t)
	if imports := matchingDDNSCalls(calls, isAnyCtrImport); len(imports) != 0 {
		t.Fatalf("missing config imported images: %+v", imports)
	}
}

func TestDDNSEnvMergeAndScrub(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "config", "strimserver.env"),
			"ENABLE_DDNS=false\nTWITCH_STREAM_KEY=\"keep-me\"\n", 0o644)
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "ddns-config"),
			"ENABLE_DDNS=true\nDDNS_HOST="+ddnsTestHost+"\nDDNS_DOMAIN="+ddnsTestDomain+"\n", 0o600)
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "ddns-password"), "ddns-secret\n", 0o600)
	})
	result := fixture.run(t)
	requireDDNSSuccess(t, result, "env merge deploy")
	envData, err := os.ReadFile(filepath.Join(fixture.deployRoot, "config", "strimserver.env"))
	if err != nil {
		t.Fatalf("read merged env: %v", err)
	}
	envText := string(envData)
	if strings.Count(envText, "ENABLE_DDNS=") != 1 || !strings.Contains(envText, "ENABLE_DDNS=true") {
		t.Fatalf("ENABLE_DDNS merge wrong:\n%s", envText)
	}
	if !strings.Contains(envText, "DDNS_HOST="+ddnsTestHost+"\n") || !strings.Contains(envText, "DDNS_DOMAIN="+ddnsTestDomain+"\n") {
		t.Fatalf("DDNS settings missing:\n%s", envText)
	}
	if !strings.Contains(envText, "TWITCH_STREAM_KEY=\"keep-me\"") {
		t.Fatalf("unrelated env key lost:\n%s", envText)
	}
	if fileExistsDDNS(filepath.Join(fixture.deployRoot, "ddns-config")) {
		t.Fatalf("ddns-config transfer file was not scrubbed")
	}
}

func TestDDNSMissingEnvFatalWithoutTruncation(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		if err := os.Remove(filepath.Join(fixture.deployRoot, "config", "strimserver.env")); err != nil {
			t.Fatalf("remove env: %v", err)
		}
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "ddns-config"),
			"ENABLE_DDNS=true\nDDNS_HOST="+ddnsTestHost+"\nDDNS_DOMAIN="+ddnsTestDomain+"\n", 0o600)
		writeDDNSFile(t, filepath.Join(fixture.deployRoot, "ddns-password"), "ddns-secret\n", 0o600)
	})
	result := fixture.run(t)
	if result.ExitCode != 1 {
		t.Fatalf("missing env exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "config/strimserver.env") {
		t.Fatalf("missing env output does not name env file:\n%s", combined)
	}
	if fileExistsDDNS(filepath.Join(fixture.deployRoot, "config", "strimserver.env")) {
		t.Fatalf("missing env path created a truncated env file")
	}
	if imports := matchingDDNSCalls(fixture.calls(t), isAnyCtrImport); len(imports) != 0 {
		t.Fatalf("missing env imported images: %+v", imports)
	}
}

func TestDDNSOrphanImportGuardExits5(t *testing.T) {
	scenario := deploytest.Scenario{Responses: map[string]deploytest.Response{"pgrep": {ExitCode: 0}}}
	fixture := newDDNSFixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode != 5 {
		t.Fatalf("orphan import exited %d, want 5\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "another deploy is running") {
		t.Fatalf("orphan import output missing lock message:\n%s", combined)
	}
	if mounts := matchingDDNSCalls(fixture.calls(t), func(call deploytest.CallRecord) bool {
		return call.Command == "mountpoint"
	}); len(mounts) != 0 {
		t.Fatalf("orphan guard ran mountpoint: %+v", mounts)
	}
}

func TestDDNSHeldLockExits5(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, nil)
	lockPath := fixture.env["DEPLOY_LOCK_FILE"]
	lockFile, err := os.OpenFile(lockPath, os.O_CREATE|os.O_RDWR, 0o644)
	if err != nil {
		t.Fatalf("open lock: %v", err)
	}
	defer lockFile.Close()
	if err := syscall.Flock(int(lockFile.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		t.Fatalf("flock test lock: %v", err)
	}
	defer syscall.Flock(int(lockFile.Fd()), syscall.LOCK_UN)
	result := fixture.run(t)
	if result.ExitCode != 5 {
		t.Fatalf("held lock exited %d, want 5\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "another deploy is running") {
		t.Fatalf("held lock output missing message:\n%s", combined)
	}
	if mounts := matchingDDNSCalls(fixture.calls(t), func(call deploytest.CallRecord) bool {
		return call.Command == "mountpoint"
	}); len(mounts) != 0 {
		t.Fatalf("held lock ran mountpoint: %+v", mounts)
	}
}

func TestDDNSMountpointPreconditionExits1(t *testing.T) {
	scenario := deploytest.Scenario{Responses: map[string]deploytest.Response{"mountpoint": {ExitCode: 1}}}
	fixture := newDDNSFixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode != 1 {
		t.Fatalf("unmounted nvme exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "/mnt/nvme") || !strings.Contains(combined, "not a mounted filesystem") {
		t.Fatalf("mountpoint failure output wrong:\n%s", combined)
	}
	matches, err := filepath.Glob(filepath.Join(fixture.deployRoot, "logs", "deploy-*.log"))
	if err != nil {
		t.Fatalf("glob logs: %v", err)
	}
	if len(matches) != 0 {
		t.Fatalf("unmounted nvme opened deploy logs: %v", matches)
	}
	if imports := matchingDDNSCalls(fixture.calls(t), isAnyCtrImport); len(imports) != 0 {
		t.Fatalf("unmounted nvme imported images: %+v", imports)
	}
}

func TestDDNSIMDSFailuresExit1BeforeImports(t *testing.T) {
	cases := []struct {
		name     string
		publicIP string
	}{
		{name: "garbage", publicIP: "garbage"},
		{name: "empty", publicIP: ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			scenario := deploytest.Scenario{IMDS: &deploytest.IMDSScenario{
				Token:        ddnsTestToken,
				PublicIP:     tc.publicIP,
				InstanceType: "g4dn.xlarge",
			}}
			fixture := newDDNSFixture(t, scenario, nil)
			result := fixture.run(t)
			if result.ExitCode != 1 {
				t.Fatalf("IMDS %s exited %d, want 1\nstdout:\n%s\nstderr:\n%s", tc.name, result.ExitCode, result.Stdout, result.Stderr)
			}
			combined := result.Stdout + result.Stderr
			if !strings.Contains(combined, "cannot determine public IPv4 from IMDS (no public IP associated?)") {
				t.Fatalf("IMDS %s missing remediation:\n%s", tc.name, combined)
			}
			if imports := matchingDDNSCalls(fixture.calls(t), isAnyCtrImport); len(imports) != 0 {
				t.Fatalf("IMDS %s imported images: %+v", tc.name, imports)
			}
		})
	}
}

func TestDDNSContainerdGuards(t *testing.T) {
	t.Run("stopped", func(t *testing.T) {
		scenario := deploytest.Scenario{Systemctl: &deploytest.SystemctlScenario{Units: map[string]deploytest.SystemctlUnit{
			"containerd": {Exists: true, Active: false},
		}}}
		fixture := newDDNSFixture(t, scenario, nil)
		result := fixture.run(t)
		requireDDNSSuccess(t, result, "stopped containerd deploy")
		calls := fixture.calls(t)
		if starts := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
			return isSudoCall(call, "timeout", "-k", "5", "30", "systemctl", "start", "containerd")
		}); len(starts) != 1 {
			t.Fatalf("containerd start calls = %d, want 1: %+v", len(starts), starts)
		}
		if activeChecks := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
			return isSystemctlCall(call, "is-active", "--quiet", "containerd")
		}); len(activeChecks) < 2 {
			t.Fatalf("containerd is-active calls = %d, want >=2: %+v", len(activeChecks), activeChecks)
		}
	})
	t.Run("running", func(t *testing.T) {
		fixture := newDDNSFixture(t, deploytest.Scenario{}, nil)
		result := fixture.run(t)
		requireDDNSSuccess(t, result, "running containerd deploy")
		if starts := matchingDDNSCalls(fixture.calls(t), func(call deploytest.CallRecord) bool {
			return call.Command == "systemctl" && containsSequenceDDNS(call.Args, "start", "containerd")
		}); len(starts) != 0 {
			t.Fatalf("running containerd was started: %+v", starts)
		}
	})
	t.Run("start_failure", func(t *testing.T) {
		scenario := deploytest.Scenario{
			Systemctl: &deploytest.SystemctlScenario{Units: map[string]deploytest.SystemctlUnit{
				"containerd": {Exists: true, Active: false},
			}},
			ResponseRules: []deploytest.ResponseRule{
				{Command: "systemctl", ArgsPrefix: []string{"start", "containerd"}, Response: deploytest.Response{ExitCode: 1}},
			},
		}
		fixture := newDDNSFixture(t, scenario, nil)
		result := fixture.run(t)
		if result.ExitCode != 1 {
			t.Fatalf("containerd start failure exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
		}
		if imports := matchingDDNSCalls(fixture.calls(t), isAnyCtrImport); len(imports) != 0 {
			t.Fatalf("containerd start failure imported images: %+v", imports)
		}
	})
	t.Run("still_inactive", func(t *testing.T) {
		scenario := deploytest.Scenario{
			Systemctl: &deploytest.SystemctlScenario{Units: map[string]deploytest.SystemctlUnit{
				"containerd": {Exists: true, Active: false},
			}},
			ResponseRules: []deploytest.ResponseRule{
				{Command: "systemctl", ArgsPrefix: []string{"start", "containerd"}, Response: deploytest.Response{ExitCode: 0}},
			},
		}
		fixture := newDDNSFixture(t, scenario, nil)
		result := fixture.run(t)
		if result.ExitCode != 1 {
			t.Fatalf("containerd still inactive exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
		}
		combined := result.Stdout + result.Stderr
		if !strings.Contains(combined, "containerd liveness re-check") {
			t.Fatalf("still inactive output missing re-check refusal:\n%s", combined)
		}
		if imports := matchingDDNSCalls(fixture.calls(t), isAnyCtrImport); len(imports) != 0 {
			t.Fatalf("still inactive imported images: %+v", imports)
		}
	})
}

func TestDDNSDriverSkewFailsFloorGate(t *testing.T) {
	scenario := deploytest.Scenario{Nvidia: &deploytest.NvidiaScenario{
		DriverVersion: "595.112.07",
		LoadedModules: []string{"nvidia"},
	}}
	fixture := newDDNSFixture(t, scenario, nil)
	result := fixture.run(t)
	if result.ExitCode != 1 {
		t.Fatalf("driver skew exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	for _, want := range []string{
		"loaded=" + ddnsTestDriver,
		"on-disk nvidia=595.112.07",
		"nvidia-uvm=595.112.07",
		"nvidia_uvm is not loaded",
		"/strimserver/ami/baked/latest",
		"setup-gpu.sh",
	} {
		if !strings.Contains(combined, want) {
			t.Fatalf("driver skew output missing %q:\n%s", want, combined)
		}
	}
	if strings.Contains(combined, "NVIDIA driver floor satisfied") {
		t.Fatalf("driver skew printed floor-satisfied success:\n%s", combined)
	}
	calls := fixture.calls(t)
	if ctk := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool { return call.Command == "nvidia-ctk" }); len(ctk) != 0 {
		t.Fatalf("driver skew generated CDI: %+v", ctk)
	}
	if imports := matchingDDNSCalls(calls, isAnyCtrImport); len(imports) != 0 {
		t.Fatalf("driver skew imported images: %+v", imports)
	}
}

func TestDDNSM1OverrunWarnOnly(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		fixture.env["DEPLOY_M1_ELAPSED_OVERRIDE"] = "73"
	})
	result := fixture.run(t)
	requireDDNSSuccess(t, result, "M1 overrun deploy")
	if !strings.Contains(result.Stdout, "M1: service ready (73s, over 60s target)") {
		t.Fatalf("M1 overrun warning missing:\n%s", result.Stdout)
	}
	if !m2DisabledPattern.MatchString(lastNonEmptyLine(result.Stdout)) {
		t.Fatalf("M1 overrun deploy did not finish with disabled M2:\n%s", result.Stdout)
	}
}

func TestDDNSSignalDuringVerifyStart(t *testing.T) {
	cases := []struct {
		name     string
		signal   syscall.Signal
		expected int
	}{
		{name: "HUP", signal: syscall.SIGHUP, expected: 129},
		{name: "INT", signal: syscall.SIGINT, expected: 130},
		{name: "TERM", signal: syscall.SIGTERM, expected: 143},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			scenario := deploytest.Scenario{Systemctl: &deploytest.SystemctlScenario{
				BlockStarts: []string{"strim-ddns-verify.service"},
			}}
			fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
				fixture.enableDDNS(t)
			})
			process := fixture.start(t)
			waitForDDNSEvent(t, fixture.session, "systemctl_blocked", "strim-ddns-verify.service")
			if err := process.Signal(tc.signal); err != nil {
				t.Fatalf("Signal: %v", err)
			}
			if err := fixture.session.ReleaseBlock("systemctl", "strim-ddns-verify.service"); err != nil {
				t.Fatalf("ReleaseBlock: %v", err)
			}
			result, err := process.Wait()
			if err != nil {
				t.Fatalf("Wait: %v", err)
			}
			if result.ExitCode != tc.expected {
				t.Fatalf("signal %s exit = %d, want %d\nstdout:\n%s\nstderr:\n%s", tc.name, result.ExitCode, tc.expected, result.Stdout, result.Stderr)
			}
			calls := fixture.calls(t)
			if stops := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
				return isSudoCall(call, "timeout", "-k", "5", "150", "systemctl", "stop", "strim-ddns-verify.service")
			}); len(stops) != 1 {
				t.Fatalf("signal %s stop calls = %d, want 1: %+v", tc.name, len(stops), stops)
			}
			lastRC, err := os.ReadFile(filepath.Join(fixture.deployRoot, "logs", "deploy-last.rc"))
			if err != nil || strings.TrimSpace(string(lastRC)) != strconv.Itoa(tc.expected) {
				t.Fatalf("signal %s deploy-last.rc = %q, %v, want %d", tc.name, lastRC, err, tc.expected)
			}
			if strings.Contains(result.Stdout, "M2:") {
				t.Fatalf("signal %s printed M2:\n%s", tc.name, result.Stdout)
			}
			logData, err := os.ReadFile(fixture.latestLog(t))
			if err != nil {
				t.Fatalf("read deploy log: %v", err)
			}
			if !strings.Contains(string(logData), "M1: service ready") {
				t.Fatalf("signal %s deploy log does not reach M1:\n%s", tc.name, logData)
			}
		})
	}
}

func waitForDDNSCall(t *testing.T, fixture ddnsFixture, match func(deploytest.CallRecord) bool) {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for {
		if len(matchingDDNSCalls(fixture.calls(t), match)) > 0 {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("expected fake call was not recorded: %+v", fixture.calls(t))
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func TestDDNSJournalFollowerIsCursorScoped(t *testing.T) {
	scenario := deploytest.Scenario{Systemctl: &deploytest.SystemctlScenario{
		BlockStarts: []string{"strim-ddns-verify.service"},
	}}
	fixture := newDDNSFixture(t, scenario, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	process := fixture.start(t)
	waitForDDNSEvent(t, fixture.session, "systemctl_blocked", "strim-ddns-verify.service")
	waitForDDNSCall(t, fixture, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "--after-cursor", "s=fakecursor;c=1", "-f", "-u", "strim-ddns-verify.service")
	})
	if err := fixture.session.ReleaseBlock("systemctl", "strim-ddns-verify.service"); err != nil {
		t.Fatalf("ReleaseBlock: %v", err)
	}
	result, err := process.Wait()
	if err != nil {
		t.Fatalf("Wait: %v", err)
	}
	requireDDNSSuccess(t, result, "journal follower deploy")
	calls := fixture.calls(t)
	if cursorCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "--show-cursor", "-n", "0")
	}); len(cursorCalls) != 1 {
		t.Fatalf("cursor capture calls = %d, want 1: %+v", len(cursorCalls), cursorCalls)
	}
	if followCalls := matchingDDNSCalls(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "--after-cursor", "s=fakecursor;c=1", "-f", "-u", "strim-ddns-verify.service")
	}); len(followCalls) != 1 {
		t.Fatalf("follower calls = %d, want 1: %+v", len(followCalls), followCalls)
	}
	cursorIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "--show-cursor", "-n", "0")
	})
	followIndex := firstDDNSCallIndex(calls, func(call deploytest.CallRecord) bool {
		return isSudoCall(call, "journalctl", "--after-cursor", "s=fakecursor;c=1", "-f", "-u", "strim-ddns-verify.service")
	})
	if cursorIndex < 0 || followIndex < 0 || cursorIndex >= followIndex {
		t.Fatalf("cursor/index=%d follower/index=%d, want cursor before follower", cursorIndex, followIndex)
	}
}

func TestDDNSCredentialNoticePrecedesFinalM2Output(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	wrapper := writeDDNSFileForTest(t, fixture.session.WorkDir, "combined.sh", "#!/bin/bash\nexec bash \"$1\" 2>&1\n")
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: wrapper,
		Args:   []string{fixture.deploySh},
		Dir:    fixture.deployRoot,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("run combined deploy: %v", err)
	}
	requireDDNSSuccess(t, result, "combined DDNS deploy")
	lines := nonEmptyLines(result.Stdout)
	if len(lines) == 0 || !m2LinePattern.MatchString(lines[len(lines)-1]) {
		t.Fatalf("M2 is not the last combined output line:\n%s", result.Stdout)
	}
	m1Index := lineIndex(lines, func(line string) bool { return m1LinePattern.MatchString(line) })
	noticeIndex := lineIndex(lines, func(line string) bool { return credentialNoticePattern.MatchString(line) })
	m2Index := lineIndex(lines, func(line string) bool { return m2LinePattern.MatchString(line) })
	if m1Index < 0 || noticeIndex < 0 || m2Index < 0 || !(m1Index < noticeIndex && noticeIndex < m2Index) {
		t.Fatalf("combined output order M1=%d notice=%d M2=%d, want M1 < notice < M2:\n%s", m1Index, noticeIndex, m2Index, result.Stdout)
	}
}

func readDeployPassphrase(t *testing.T, fixture ddnsFixture) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(fixture.deployRoot, "srt-passphrase"))
	if err != nil {
		t.Fatalf("read deploy passphrase file: %v", err)
	}
	value := strings.TrimSpace(string(data))
	if value == "" {
		t.Fatal("deploy passphrase file is empty")
	}
	return value
}

func writeDDNSFileForTest(t *testing.T, dir string, name string, content string) string {
	t.Helper()
	path := filepath.Join(dir, name)
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatalf("write %s: %v", path, err)
	}
	return path
}

func TestDDNSInterruptDuringImportsExits143(t *testing.T) {
	scenario := deploytest.Scenario{Ctr: &deploytest.CtrScenario{BlockImports: []string{"strimserver"}}}
	fixture := newDDNSFixture(t, scenario, nil)
	process := fixture.start(t)
	waitForDDNSEvent(t, fixture.session, "ctr_import_blocked", "strimserver")
	if err := process.Signal(syscall.SIGTERM); err != nil {
		t.Fatalf("Signal: %v", err)
	}
	if err := fixture.session.ReleaseBlock("ctr", "strimserver"); err != nil {
		t.Fatalf("ReleaseBlock: %v", err)
	}
	result, err := process.Wait()
	if err != nil {
		t.Fatalf("Wait: %v", err)
	}
	if result.ExitCode != 143 {
		t.Fatalf("imports interrupt exit = %d, want 143\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	if services := matchingDDNSCalls(fixture.calls(t), func(call deploytest.CallRecord) bool {
		return isSudoInstallDDNS(call, "strimserver.service")
	}); len(services) != 0 {
		t.Fatalf("imports interrupt installed the service after barrier: %+v", services)
	}
	lastRC, err := os.ReadFile(filepath.Join(fixture.deployRoot, "logs", "deploy-last.rc"))
	if err != nil || strings.TrimSpace(string(lastRC)) != "143" {
		t.Fatalf("imports interrupt deploy-last.rc = %q, %v", lastRC, err)
	}
}

func TestDDNSUnitTemplateContract(t *testing.T) {
	awsDir := filepath.Join(findDDNSWorkspace(t), "deploy", "aws")
	verifyTemplate := readDDNSText(t, filepath.Join(awsDir, "strim-ddns-verify.service.template"))
	refreshTemplate := readDDNSText(t, filepath.Join(awsDir, "strim-ddns.service.template"))
	timer := readDDNSText(t, filepath.Join(awsDir, "strim-ddns.timer"))
	v2Template := readDDNSText(t, filepath.Join(awsDir, "strimserver-v2.service.template"))

	for _, tc := range []struct {
		name     string
		pattern  string
		expected bool
		text     string
	}{
		{name: "verify After refresh", pattern: `(?m)^After=.*strim-ddns\.service`, expected: true, text: verifyTemplate},
		{name: "verify no Wants refresh", pattern: `(?m)^Wants=strim-ddns\.service`, expected: false, text: verifyTemplate},
		{name: "verify no Install section", pattern: `(?m)^\[Install\]`, expected: false, text: verifyTemplate},
		{name: "verify mount assertion", pattern: `(?m)^AssertPathIsMountPoint=/mnt/nvme$`, expected: true, text: verifyTemplate},
		{name: "verify timeout", pattern: `(?m)^TimeoutStartSec=140$`, expected: true, text: verifyTemplate},
		{name: "verify bounded attempt", pattern: `timeout 30`, expected: true, text: verifyTemplate},
		{name: "verify retry sleep", pattern: `sleep 5`, expected: true, text: verifyTemplate},
		{name: "verify distinct container", pattern: `strim-ddns-verify`, expected: true, text: verifyTemplate},
		{name: "verify bounded stop cleanup", pattern: `(?m)^ExecStopPost=-timeout -k 5 10 /usr/bin/ctr -n strimserver tasks kill -s KILL strim-ddns-verify`, expected: true, text: verifyTemplate},
		{name: "refresh timeout", pattern: `(?m)^TimeoutStartSec=30$`, expected: true, text: refreshTemplate},
		{name: "refresh mount condition", pattern: `(?m)^ConditionPathIsMountPoint=/mnt/nvme$`, expected: true, text: refreshTemplate},
		{name: "refresh bounded start cleanup", pattern: `(?m)^ExecStartPre=-timeout -k 5 10 /usr/bin/ctr -n strimserver tasks kill -s KILL strim-ddns`, expected: true, text: refreshTemplate},
		{name: "refresh bounded stop cleanup", pattern: `(?m)^ExecStopPost=-timeout -k 5 10 /usr/bin/ctr -n strimserver tasks kill -s KILL strim-ddns`, expected: true, text: refreshTemplate},
		{name: "timer persistent", pattern: `(?m)^Persistent=true$`, expected: true, text: timer},
		{name: "v2 service mount assertion", pattern: `(?m)^AssertPathIsMountPoint=/mnt/nvme$`, expected: true, text: v2Template},
	} {
		matched := regexp.MustCompile(tc.pattern).MatchString(tc.text)
		if matched != tc.expected {
			t.Fatalf("%s: matched=%v, want %v", tc.name, matched, tc.expected)
		}
	}
	killIndex := strings.Index(verifyTemplate, "tasks kill -s KILL strim-ddns-verify")
	deleteIndex := strings.Index(verifyTemplate, "containers delete strim-ddns-verify")
	if killIndex < 0 || deleteIndex < 0 || killIndex >= deleteIndex {
		t.Fatalf("verify pre-attempt kill/delete order wrong: kill=%d delete=%d", killIndex, deleteIndex)
	}
	if strings.Contains(verifyTemplate, "seq 1 24") {
		t.Fatalf("verify template still has a fixed attempt count")
	}
}

func findDDNSWorkspace(t *testing.T) string {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	return layout.WorkspaceDir
}

func readDDNSText(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	return string(data)
}

func TestDDNSMissingVerifyTemplateFailsFast(t *testing.T) {
	fixture := newDDNSFixture(t, deploytest.Scenario{}, func(fixture *ddnsFixture) {
		fixture.enableDDNS(t)
	})
	missingDir := filepath.Join(fixture.session.WorkDir, "missing-template")
	if err := os.MkdirAll(missingDir, 0o755); err != nil {
		t.Fatalf("mkdir missing template dir: %v", err)
	}
	deployData := readDDNSText(t, fixture.deploySh)
	writeDDNSFile(t, filepath.Join(missingDir, "deploy.sh"), deployData, 0o644)
	if err := os.Symlink(filepath.Join(fixture.awsDir, "lib"), filepath.Join(missingDir, "lib")); err != nil {
		t.Fatalf("symlink lib: %v", err)
	}
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: filepath.Join(missingDir, "deploy.sh"),
		Dir:    fixture.deployRoot,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("run missing-template deploy: %v", err)
	}
	if result.ExitCode != 1 {
		t.Fatalf("missing template exited %d, want 1\nstdout:\n%s\nstderr:\n%s", result.ExitCode, result.Stdout, result.Stderr)
	}
	combined := result.Stdout + result.Stderr
	if !strings.Contains(combined, "strim-ddns-verify.service.template") {
		t.Fatalf("missing template output does not name template:\n%s", combined)
	}
	if fileExistsDDNS(fixture.sysrootPath("/etc/systemd/system/strim-ddns-verify.service")) {
		t.Fatalf("missing template still installed verify unit")
	}
}

func TestDDNSStaticBoundedContracts(t *testing.T) {
	awsDir := filepath.Join(findDDNSWorkspace(t), "deploy", "aws")
	deploySource := readDDNSText(t, filepath.Join(awsDir, "deploy.sh"))
	for lineNumber, line := range strings.Split(deploySource, "\n") {
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "#") || strings.Contains(trimmed, "printf") {
			continue
		}
		if !strings.Contains(trimmed, "systemctl start") && !strings.Contains(trimmed, "systemctl stop") && !strings.Contains(trimmed, "systemctl disable") {
			continue
		}
		if !boundedSystemctlSrc.MatchString(trimmed) {
			t.Fatalf("deploy.sh:%d unbounded systemctl mutation: %s", lineNumber+1, trimmed)
		}
	}
	if sleepCommandSource.MatchString(stripShellComments(deploySource)) {
		t.Fatalf("deploy.sh contains an unbounded sleep command")
	}
	if strings.Contains(deploySource, "seq 1 24") {
		t.Fatalf("deploy.sh contains a fixed 24-attempt loop")
	}
	imdsSource := readDDNSText(t, filepath.Join(awsDir, "imdslib.sh"))
	curlLines := 0
	for lineNumber, line := range strings.Split(imdsSource, "\n") {
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "#") {
			continue
		}
		if !regexp.MustCompile(`(^|[^A-Za-z0-9_])curl `).MatchString(trimmed) {
			continue
		}
		curlLines++
		if !strings.Contains(trimmed, "--max-time 5") {
			t.Fatalf("imdslib.sh:%d unbounded curl: %s", lineNumber+1, trimmed)
		}
	}
	if curlLines == 0 {
		t.Fatalf("imdslib.sh has no curl invocation")
	}
}

func stripShellComments(source string) string {
	var kept []string
	for _, line := range strings.Split(source, "\n") {
		if strings.HasPrefix(strings.TrimSpace(line), "#") {
			continue
		}
		kept = append(kept, line)
	}
	return strings.Join(kept, "\n")
}
