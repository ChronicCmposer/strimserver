package deployhelpers

import (
	"bytes"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const invokeHelperScript = `set -uo pipefail
source "$1"
shift
"$@"
`

var passphrasePattern = regexp.MustCompile(`^[A-Za-z0-9]{70}$`)

func newWorkspace(t *testing.T) (deploytest.Layout, string, string, string) {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	awsDir := filepath.Join(layout.WorkspaceDir, "deploy", "aws")
	return layout, filepath.Join(awsDir, "lib", "deploy.sh"), filepath.Join(awsDir, "deploy.sh"), filepath.Join(awsDir, "containerd-config.toml")
}

func newSession(t *testing.T, scenario deploytest.Scenario) *deploytest.Session {
	t.Helper()
	session, err := deploytest.NewSession(deploytest.SessionOptions{BaseDir: t.TempDir(), Scenario: scenario})
	if err != nil {
		t.Fatalf("NewSession: %v", err)
	}
	t.Cleanup(func() {
		if err := session.Close(); err != nil {
			t.Errorf("Session.Close: %v", err)
		}
	})
	return session
}

func writeScript(t *testing.T, session *deploytest.Session, name string, content string) string {
	t.Helper()
	path := filepath.Join(session.WorkDir, name)
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatalf("write script %s: %v", name, err)
	}
	return path
}

func writeFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func runScript(t *testing.T, session *deploytest.Session, script string, args ...string) deploytest.RunResult {
	t.Helper()
	result, err := session.Run(deploytest.RunOptions{Script: script, Args: args})
	if err != nil {
		t.Fatalf("run script: %v", err)
	}
	return result
}

func invokeHelper(t *testing.T, session *deploytest.Session, lib string, name string, args ...string) deploytest.RunResult {
	t.Helper()
	script := writeScript(t, session, "invoke.sh", invokeHelperScript)
	callArgs := append([]string{lib, name}, args...)
	return runScript(t, session, script, callArgs...)
}

func requireSuccess(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func requireFailure(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode == 0 {
		t.Fatalf("%s succeeded, want failure\nstdout:\n%s\nstderr:\n%s", context, result.Stdout, result.Stderr)
	}
}

func sessionCalls(t *testing.T, session *deploytest.Session) []deploytest.CallRecord {
	t.Helper()
	calls, err := session.Calls()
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

func callsContainingSequence(calls []deploytest.CallRecord, command string, sequence ...string) []deploytest.CallRecord {
	var matches []deploytest.CallRecord
	for _, call := range calls {
		if command != "" && call.Command != command {
			continue
		}
		if containsSequence(call.Args, sequence...) {
			matches = append(matches, call)
		}
	}
	return matches
}

func requireCall(t *testing.T, calls []deploytest.CallRecord, command string, sequence ...string) {
	t.Helper()
	if len(callsContainingSequence(calls, command, sequence...)) == 0 {
		t.Fatalf("no %s call containing %v", command, sequence)
	}
}

func callsMentioning(calls []deploytest.CallRecord, needle string) []deploytest.CallRecord {
	var matches []deploytest.CallRecord
	for _, call := range calls {
		for _, arg := range call.Args {
			if strings.Contains(arg, needle) {
				matches = append(matches, call)
				break
			}
		}
	}
	return matches
}

func requireMode(t *testing.T, path string, want os.FileMode) {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat %s: %v", path, err)
	}
	if got := info.Mode().Perm(); got != want {
		t.Errorf("%s mode = %04o, want %04o", path, got, want)
	}
}

func requireDir(t *testing.T, path string) {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat %s: %v", path, err)
	}
	if !info.IsDir() {
		t.Fatalf("%s is not a directory", path)
	}
}

func rewriteFile(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	return string(data)
}

func countLinesMatching(content string, pattern *regexp.Regexp) int {
	count := 0
	for _, line := range strings.Split(content, "\n") {
		if pattern.MatchString(line) {
			count++
		}
	}
	return count
}

func anyLineMatches(content string, pattern *regexp.Regexp) bool {
	return countLinesMatching(content, pattern) > 0
}

func containsLine(content string, want string) bool {
	for _, line := range strings.Split(content, "\n") {
		if line == want {
			return true
		}
	}
	return false
}

func TestDeployGenerateSRTPassphraseUnderPipefail(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	script := writeScript(t, session, "generate.sh", "set -euo pipefail\nsource \"$1\"\ndeploy_generate_srt_passphrase\n")
	for index := 0; index < 20; index++ {
		result := runScript(t, session, script, lib)
		requireSuccess(t, result, "deploy_generate_srt_passphrase")
		value := strings.TrimSuffix(result.Stdout, "\n")
		if strings.Contains(value, "\n") || len(value) != 70 || !passphrasePattern.MatchString(value) {
			t.Fatalf("iteration %d passphrase = %q", index+1, value)
		}
		if result.Stderr != "" {
			t.Fatalf("iteration %d stderr = %q", index+1, result.Stderr)
		}
	}
}

func TestDeployWriteSRTPassphraseCreatesPrivateFileAndNeverPrintsValue(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	passFile := filepath.Join(session.TempDir, "srt-passphrase")
	result := invokeHelper(t, session, lib, "deploy_write_srt_passphrase", passFile, "sudo")
	requireSuccess(t, result, "deploy_write_srt_passphrase")
	requireMode(t, passFile, 0o600)
	value := strings.TrimSuffix(rewriteFile(t, passFile), "\n")
	if len(value) != 70 || !passphrasePattern.MatchString(value) {
		t.Fatalf("passphrase length/content = %d/%q", len(value), value)
	}
	if strings.Contains(result.Stdout, value) || strings.Contains(result.Stderr, value) {
		t.Fatalf("passphrase value leaked in output stdout=%q stderr=%q", result.Stdout, result.Stderr)
	}
	requireCall(t, sessionCalls(t, session), "sudo", "install", "-m", "0600", "-o", "root", "-g", "root")
}

func TestDeployWriteSRTPassphraseRerunKeepsValueAndTightensMode(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	passFile := filepath.Join(session.TempDir, "srt-passphrase")
	first := invokeHelper(t, session, lib, "deploy_write_srt_passphrase", passFile, "sudo")
	requireSuccess(t, first, "initial deploy_write_srt_passphrase")
	value := strings.TrimSuffix(rewriteFile(t, passFile), "\n")
	if err := os.Chmod(passFile, 0o644); err != nil {
		t.Fatal(err)
	}
	before := len(sessionCalls(t, session))
	second := invokeHelper(t, session, lib, "deploy_write_srt_passphrase", passFile, "sudo")
	requireSuccess(t, second, "rerun deploy_write_srt_passphrase")
	requireMode(t, passFile, 0o600)
	if got := strings.TrimSuffix(rewriteFile(t, passFile), "\n"); got != value {
		t.Fatalf("passphrase changed on rerun: %q != %q", got, value)
	}
	if strings.Contains(second.Stdout, value) || strings.Contains(second.Stderr, value) {
		t.Fatalf("passphrase value leaked on rerun stdout=%q stderr=%q", second.Stdout, second.Stderr)
	}
	newCalls := sessionCalls(t, session)[before:]
	requireCall(t, newCalls, "sudo", "chmod", "0600", passFile)
	requireCall(t, newCalls, "sudo", "chown", "root:root", passFile)
}

func TestDeployWriteSRTPassphraseCreatesMissingParentDirectory(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	parent := filepath.Join(session.TempDir, "secrets")
	passFile := filepath.Join(parent, "srt-passphrase")
	result := invokeHelper(t, session, lib, "deploy_write_srt_passphrase", passFile, "sudo")
	requireSuccess(t, result, "deploy_write_srt_passphrase missing parent")
	requireDir(t, parent)
	requireMode(t, parent, 0o750)
	requireMode(t, passFile, 0o600)
	requireCall(t, sessionCalls(t, session), "sudo", "install", "-d", "-m", "0750", "-o", "root", "-g", "root", parent)
}

func TestDeployPrependContainerdRootStateIsIdempotent(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	cfg := filepath.Join(session.TempDir, "containerd.toml")
	writeFile(t, cfg, "version = 2\nroot = '/stale/root'\nstate   =   \"/stale/state\"\n[plugins]\n  keep = true\n", 0o600)
	for run := 0; run < 2; run++ {
		result := invokeHelper(t, session, lib, "deploy_prepend_containerd_root_state", cfg, cfg, "sudo", canon)
		requireSuccess(t, result, "deploy_prepend_containerd_root_state")
	}
	content := rewriteFile(t, cfg)
	rootLine := regexp.MustCompile(`^root=`)
	stateLine := regexp.MustCompile(`^state=`)
	if got := countLinesMatching(content, rootLine); got != 1 {
		t.Fatalf("root lines = %d, want 1\n%s", got, content)
	}
	if got := countLinesMatching(content, stateLine); got != 1 {
		t.Fatalf("state lines = %d, want 1\n%s", got, content)
	}
	for _, want := range []string{"root='/mnt/nvme/containerd'", "state='/mnt/nvme/containerd-state'", "version = 2", "  keep = true"} {
		if !containsLine(content, want) {
			t.Fatalf("missing line %q\n%s", want, content)
		}
	}
	if anyLineMatches(content, regexp.MustCompile(`^[ \t]+(root|state)[ \t]*=`)) {
		t.Fatalf("indented stale root/state survives\n%s", content)
	}
}

func TestDeployPrependContainerdRootStateMissingConfigUsesCanonicalBytes(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	out := filepath.Join(session.TempDir, "canonical-missing.toml")
	result := invokeHelper(t, session, lib, "deploy_prepend_containerd_root_state", filepath.Join(session.TempDir, "does-not-exist.toml"), out, "sudo", canon)
	requireSuccess(t, result, "deploy_prepend_containerd_root_state missing config")
	if !strings.Contains(result.Stderr, "no existing config") {
		t.Fatalf("stderr = %q, want missing-config notice", result.Stderr)
	}
	got, err := os.ReadFile(out)
	if err != nil {
		t.Fatalf("read %s: %v", out, err)
	}
	want, err := os.ReadFile(canon)
	if err != nil {
		t.Fatalf("read %s: %v", canon, err)
	}
	if !bytes.Equal(got, want) {
		t.Fatalf("out bytes = %q, want canonical %q", got, want)
	}
	if len(got) != 64 {
		t.Fatalf("canonical bytes length = %d, want 64", len(got))
	}
}

func TestDeployPrependContainerdRootStateInstallsCustomCanonicalSource(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	source := filepath.Join(session.TempDir, "other-canonical.toml")
	sourceContent := "root='/custom/containerd'\nstate='/custom/containerd-state'\n\n"
	writeFile(t, source, sourceContent, 0o600)
	out := filepath.Join(session.TempDir, "other-canonical-out.toml")
	result := invokeHelper(t, session, lib, "deploy_prepend_containerd_root_state", filepath.Join(session.TempDir, "no-existing.toml"), out, "sudo", source)
	requireSuccess(t, result, "deploy_prepend_containerd_root_state custom source")
	if got := rewriteFile(t, out); got != sourceContent {
		t.Fatalf("out = %q, want %q", got, sourceContent)
	}
	canonicalData, err := os.ReadFile(canon)
	if err != nil {
		t.Fatalf("read canonical config: %v", err)
	}
	if len(canonicalData) != 64 || string(canonicalData) == sourceContent {
		t.Fatalf("unexpected canonical fixture: %q", canonicalData)
	}
}

func TestDeployCanonicalContainerdConfigResolvesToRepoSibling(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	script := writeScript(t, session, "canonical.sh", "set -uo pipefail\nsource \"$1\"\ndeploy__canonical_containerd_config\n")
	result := runScript(t, session, script, lib)
	requireSuccess(t, result, "deploy__canonical_containerd_config")
	resolved := strings.TrimSpace(result.Stdout)
	resolvedInfo, err := os.Stat(resolved)
	if err != nil {
		t.Fatalf("stat resolved canonical config %s: %v", resolved, err)
	}
	wantInfo, err := os.Stat(canon)
	if err != nil {
		t.Fatalf("stat repo canonical config %s: %v", canon, err)
	}
	if !os.SameFile(resolvedInfo, wantInfo) {
		t.Fatalf("resolved %s is not the repo sibling %s", resolved, canon)
	}
}

func TestDeployPrependContainerdRootStatePreservesExistingKeys(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	cfg := filepath.Join(session.TempDir, "preserve.toml")
	writeFile(t, cfg, "version = 2\nroot = '/stale/root'\nstate = '/stale/state'\noom_score_adj = -999\n[plugins.\"io.containerd.grpc.v1.cri\"]\n  sandbox_image = \"registry.example/pause:3.9\"\n  [plugins.\"io.containerd.grpc.v1.cri\".containerd.runtimes.runc]\n    runtime_type = \"io.containerd.runc.v2\"\n", 0o600)
	result := invokeHelper(t, session, lib, "deploy_prepend_containerd_root_state", cfg, cfg, "sudo", canon)
	requireSuccess(t, result, "deploy_prepend_containerd_root_state preserve keys")
	content := rewriteFile(t, cfg)
	if got := countLinesMatching(content, regexp.MustCompile(`^root=`)); got != 1 {
		t.Fatalf("root lines = %d, want 1", got)
	}
	if got := countLinesMatching(content, regexp.MustCompile(`^state=`)); got != 1 {
		t.Fatalf("state lines = %d, want 1", got)
	}
	for _, want := range []string{
		"version = 2",
		"oom_score_adj = -999",
		"  sandbox_image = \"registry.example/pause:3.9\"",
		"    runtime_type = \"io.containerd.runc.v2\"",
		"root='/mnt/nvme/containerd'",
		"state='/mnt/nvme/containerd-state'",
	} {
		if !containsLine(content, want) {
			t.Fatalf("missing line %q\n%s", want, content)
		}
	}
	if anyLineMatches(content, regexp.MustCompile(`^[ \t]+(root|state)[ \t]*=`)) {
		t.Fatalf("indented stale root/state survives\n%s", content)
	}
}

func TestDeployPrependContainerdRootStateUnreadableConfigFailsClosed(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{ResponseRules: []deploytest.ResponseRule{
		{Command: "sudo", ArgsPrefix: []string{"cat"}, Response: deploytest.Response{ExitCode: 1, Stderr: "denied\n"}},
	}})
	cfg := filepath.Join(session.TempDir, "unreadable.toml")
	writeFile(t, cfg, "root = '/x'\n", 0o600)
	out := filepath.Join(session.TempDir, "unreadable-out.toml")
	result := invokeHelper(t, session, lib, "deploy_prepend_containerd_root_state", cfg, out, "sudo", canon)
	requireFailure(t, result, "deploy_prepend_containerd_root_state unreadable config")
	if _, err := os.Stat(out); !os.IsNotExist(err) {
		t.Fatalf("output %s exists after failed read (err=%v)", out, err)
	}
	leftovers, err := filepath.Glob(out + ".tmp.*")
	if err != nil {
		t.Fatal(err)
	}
	if len(leftovers) != 0 {
		t.Fatalf("leftover temp files: %v", leftovers)
	}
}

func TestDeployPrepareLogsDirectoryCreatesPrivateLogs(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	logsRoot := filepath.Join(session.TempDir, "logs")
	script := writeScript(t, session, "logs.sh", invokeHelperScript)
	result, err := session.Run(deploytest.RunOptions{
		Script: script,
		Args:   []string{lib, "deploy_prepare_logs_directory", logsRoot, "sudo"},
		Env:    map[string]string{"DEPLOY_LOGS_ROOT": logsRoot},
	})
	if err != nil {
		t.Fatalf("run logs helper: %v", err)
	}
	requireSuccess(t, result, "deploy_prepare_logs_directory")
	requireDir(t, logsRoot)
	requireMode(t, logsRoot, 0o755)
	for _, name := range []string{"mediamtx.log", "normalize.log", "egress.log"} {
		requireMode(t, filepath.Join(logsRoot, name), 0o640)
	}
	requireCall(t, sessionCalls(t, session), "sudo", "install", "-d", "-m", "0755", "-o", "root", "-g", "root", logsRoot)
	for _, name := range []string{"mediamtx.log", "normalize.log", "egress.log"} {
		requireCall(t, sessionCalls(t, session), "sudo", "install", "-m", "0640", "-o", "root", "-g", "root", "/dev/null", filepath.Join(logsRoot, name))
	}
}

func TestDeployPrepareLogsDirectoryNormalizesLateLogAndPreservesContent(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	logsRoot := filepath.Join(session.TempDir, "logs")
	env := map[string]string{"DEPLOY_LOGS_ROOT": logsRoot}
	script := writeScript(t, session, "logs.sh", invokeHelperScript)
	run := func() deploytest.RunResult {
		result, err := session.Run(deploytest.RunOptions{
			Script: script,
			Args:   []string{lib, "deploy_prepare_logs_directory", logsRoot, "sudo"},
			Env:    env,
		})
		if err != nil {
			t.Fatalf("run logs helper: %v", err)
		}
		return result
	}
	requireSuccess(t, run(), "initial deploy_prepare_logs_directory")
	lateLog := filepath.Join(logsRoot, "late.log")
	writeFile(t, lateLog, "keep-this-content\n", 0o644)
	requireMode(t, lateLog, 0o644)
	requireSuccess(t, run(), "normalize late log")
	requireMode(t, lateLog, 0o640)
	requireMode(t, logsRoot, 0o755)
	if got := rewriteFile(t, lateLog); got != "keep-this-content\n" {
		t.Fatalf("late.log content = %q, want preserved", got)
	}
	requireSuccess(t, run(), "idempotent deploy_prepare_logs_directory")
	requireMode(t, lateLog, 0o640)
	requireMode(t, logsRoot, 0o755)
}

func TestDeployPrepareLogsDirectoryExcludesDeployArtifacts(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	logsRoot := filepath.Join(session.TempDir, "logs")
	env := map[string]string{"DEPLOY_LOGS_ROOT": logsRoot}
	script := writeScript(t, session, "logs.sh", invokeHelperScript)
	first, err := session.Run(deploytest.RunOptions{
		Script: script,
		Args:   []string{lib, "deploy_prepare_logs_directory", logsRoot, "sudo"},
		Env:    env,
	})
	if err != nil {
		t.Fatalf("initial logs helper: %v", err)
	}
	requireSuccess(t, first, "initial deploy_prepare_logs_directory")
	deployLog := filepath.Join(logsRoot, "deploy-20260101T000000Z.log")
	deployRC := filepath.Join(logsRoot, "deploy-last.rc")
	writeFile(t, deployLog, "", 0o600)
	writeFile(t, deployRC, "", 0o600)
	before := len(sessionCalls(t, session))
	second, err := session.Run(deploytest.RunOptions{
		Script: script,
		Args:   []string{lib, "deploy_prepare_logs_directory", logsRoot, "sudo"},
		Env:    env,
	})
	if err != nil {
		t.Fatalf("second logs helper: %v", err)
	}
	requireSuccess(t, second, "second deploy_prepare_logs_directory")
	requireMode(t, deployLog, 0o600)
	requireMode(t, deployRC, 0o600)
	newCalls := sessionCalls(t, session)[before:]
	if matches := callsMentioning(newCalls, "deploy-20260101T000000Z.log"); len(matches) != 0 {
		t.Fatalf("normalization touched deploy log: %+v", matches)
	}
	if matches := callsMentioning(newCalls, "deploy-last.rc"); len(matches) != 0 {
		t.Fatalf("normalization touched deploy-last.rc: %+v", matches)
	}
}

func TestDeployPrepareLogsDirectoryRejectsSymlink(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	realDir := filepath.Join(session.TempDir, "real-logs")
	if err := os.MkdirAll(realDir, 0o755); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(session.TempDir, "link-logs")
	if err := os.Symlink(realDir, link); err != nil {
		t.Fatal(err)
	}
	script := writeScript(t, session, "logs.sh", invokeHelperScript)
	result, err := session.Run(deploytest.RunOptions{
		Script: script,
		Args:   []string{lib, "deploy_prepare_logs_directory", link, "sudo"},
		Env:    map[string]string{"DEPLOY_LOGS_ROOT": link},
	})
	if err != nil {
		t.Fatalf("run symlink logs helper: %v", err)
	}
	requireFailure(t, result, "deploy_prepare_logs_directory on symlink")
	entries, err := os.ReadDir(realDir)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Fatalf("symlink target was modified: %v", entries)
	}
}

func TestDeployPrepareLogsDirectoryRejectsWrongRoot(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	expected := filepath.Join(session.TempDir, "expected")
	if err := os.MkdirAll(expected, 0o755); err != nil {
		t.Fatal(err)
	}
	wrong := filepath.Join(session.TempDir, "not-the-root")
	script := writeScript(t, session, "logs.sh", invokeHelperScript)
	result, err := session.Run(deploytest.RunOptions{
		Script: script,
		Args:   []string{lib, "deploy_prepare_logs_directory", wrong, "sudo"},
		Env:    map[string]string{"DEPLOY_LOGS_ROOT": expected},
	})
	if err != nil {
		t.Fatalf("run wrong-root logs helper: %v", err)
	}
	requireFailure(t, result, "deploy_prepare_logs_directory wrong root")
	if _, err := os.Stat(wrong); !os.IsNotExist(err) {
		t.Fatalf("wrong root %s was created (err=%v)", wrong, err)
	}
}

func TestDeployApplyContainerdConfigUnchangedNoRestart(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	cfg := filepath.Join(session.TempDir, "canonical.toml")
	canonicalData, err := os.ReadFile(canon)
	if err != nil {
		t.Fatalf("read canonical config: %v", err)
	}
	writeFile(t, cfg, string(canonicalData), 0o644)
	out := filepath.Join(session.TempDir, "canon-out.toml")
	result := invokeHelper(t, session, lib, "deploy_apply_containerd_config", cfg, out, "sudo", canon)
	requireSuccess(t, result, "deploy_apply_containerd_config unchanged")
	if got := strings.TrimSpace(result.Stdout); got != "unchanged" {
		t.Fatalf("state = %q, want unchanged", got)
	}
	if got := rewriteFile(t, cfg); got != string(canonicalData) {
		t.Fatalf("canonical config was modified")
	}
	if _, err := os.Stat(out); !os.IsNotExist(err) {
		t.Fatalf("scratch out %s exists (err=%v)", out, err)
	}
	if restarts := callsContainingSequence(sessionCalls(t, session), "systemctl", "restart", "containerd.service"); len(restarts) != 0 {
		t.Fatalf("unexpected containerd restart calls: %+v", restarts)
	}
}

func TestDeployApplyContainerdConfigChangedRestartsOnce(t *testing.T) {
	_, lib, _, canon := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	cfg := filepath.Join(session.TempDir, "changed.toml")
	writeFile(t, cfg, "version = 2\nroot = '/stale'\n[plugins]\n  keep = true\n", 0o644)
	out := filepath.Join(session.TempDir, "changed-out.toml")
	result := invokeHelper(t, session, lib, "deploy_apply_containerd_config", cfg, out, "sudo", canon)
	requireSuccess(t, result, "deploy_apply_containerd_config changed")
	if got := strings.TrimSpace(result.Stdout); got != "changed" {
		t.Fatalf("state = %q, want changed", got)
	}
	restarts := callsContainingSequence(sessionCalls(t, session), "systemctl", "restart", "containerd.service")
	if len(restarts) != 1 {
		t.Fatalf("containerd restart count = %d, want 1: %+v", len(restarts), restarts)
	}
	content := rewriteFile(t, cfg)
	for _, want := range []string{"root='/mnt/nvme/containerd'", "state='/mnt/nvme/containerd-state'", "  keep = true"} {
		if !containsLine(content, want) {
			t.Fatalf("missing line %q\n%s", want, content)
		}
	}
	if _, err := os.Stat(out); !os.IsNotExist(err) {
		t.Fatalf("scratch out %s exists (err=%v)", out, err)
	}
}

func ddnsFixture(t *testing.T, session *deploytest.Session) (string, string) {
	t.Helper()
	dir := filepath.Join(session.TempDir, "ddns-env")
	envPath := filepath.Join(dir, "strimserver.env")
	writeFile(t, envPath, "ENABLE_DDNS=false\nDDNS_HOST=old\nDDNS_HOST=duplicate\nDDNS_DOMAIN=old.example\nTWITCH_STREAM_KEY=keep-me\nOTHER_SETTING=1\n", 0o600)
	settingsPath := filepath.Join(session.TempDir, "ddns-config")
	writeFile(t, settingsPath, "ENABLE_DDNS=true\nDDNS_HOST=new\nDDNS_DOMAIN=new.example\n", 0o600)
	return envPath, settingsPath
}

func TestDeployWriteDDNSEnvSettingsReplacesAndPreserves(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	envPath, settingsPath := ddnsFixture(t, session)
	result := invokeHelper(t, session, lib, "deploy_write_ddns_env_settings", envPath, settingsPath)
	requireSuccess(t, result, "deploy_write_ddns_env_settings")
	requireMode(t, envPath, 0o600)
	content := rewriteFile(t, envPath)
	for _, key := range []string{"ENABLE_DDNS", "DDNS_HOST", "DDNS_DOMAIN"} {
		pattern := regexp.MustCompile(`^` + key + `=`)
		if got := countLinesMatching(content, pattern); got != 1 {
			t.Fatalf("%s lines = %d, want 1\n%s", key, got, content)
		}
	}
	for _, want := range []string{"ENABLE_DDNS=true", "DDNS_HOST=new", "DDNS_DOMAIN=new.example", "TWITCH_STREAM_KEY=keep-me", "OTHER_SETTING=1"} {
		if !containsLine(content, want) {
			t.Fatalf("missing line %q\n%s", want, content)
		}
	}
	leftovers, err := filepath.Glob(envPath + ".tmp.*")
	if err != nil {
		t.Fatal(err)
	}
	if len(leftovers) != 0 {
		t.Fatalf("leftover temp files: %v", leftovers)
	}
}

func TestDeployWriteDDNSEnvSettingsIsByteIdempotent(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	envPath, settingsPath := ddnsFixture(t, session)
	requireSuccess(t, invokeHelper(t, session, lib, "deploy_write_ddns_env_settings", envPath, settingsPath), "initial ddns write")
	before := rewriteFile(t, envPath)
	requireSuccess(t, invokeHelper(t, session, lib, "deploy_write_ddns_env_settings", envPath, settingsPath), "second ddns write")
	if got := rewriteFile(t, envPath); got != before {
		t.Fatalf("env changed on rerun:\nbefore:\n%s\nafter:\n%s", before, got)
	}
}

func TestDeployWriteDDNSEnvSettingsPartialKeepsOtherKeys(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	envPath := filepath.Join(session.TempDir, "ddns-env", "strimserver.env")
	writeFile(t, envPath, "ENABLE_DDNS=true\nDDNS_HOST=new\nDDNS_DOMAIN=new.example\nTWITCH_STREAM_KEY=keep-me\n", 0o600)
	settingsPath := filepath.Join(session.TempDir, "ddns-partial")
	writeFile(t, settingsPath, "DDNS_HOST=partial\n", 0o600)
	requireSuccess(t, invokeHelper(t, session, lib, "deploy_write_ddns_env_settings", envPath, settingsPath), "partial ddns write")
	content := rewriteFile(t, envPath)
	if got := countLinesMatching(content, regexp.MustCompile(`^DDNS_HOST=`)); got != 1 {
		t.Fatalf("DDNS_HOST lines = %d, want 1\n%s", got, content)
	}
	for _, want := range []string{"DDNS_HOST=partial", "ENABLE_DDNS=true", "DDNS_DOMAIN=new.example"} {
		if !containsLine(content, want) {
			t.Fatalf("missing line %q\n%s", want, content)
		}
	}
}

func TestDeployWriteDDNSEnvSettingsEmptySettingsIsNoop(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	envPath := filepath.Join(session.TempDir, "ddns-env", "strimserver.env")
	writeFile(t, envPath, "ENABLE_DDNS=true\nDDNS_HOST=new\n", 0o600)
	settingsPath := filepath.Join(session.TempDir, "ddns-empty")
	writeFile(t, settingsPath, "", 0o600)
	before := rewriteFile(t, envPath)
	requireSuccess(t, invokeHelper(t, session, lib, "deploy_write_ddns_env_settings", envPath, settingsPath), "empty ddns settings")
	if got := rewriteFile(t, envPath); got != before {
		t.Fatalf("env changed for empty settings: %q", got)
	}
	leftovers, err := filepath.Glob(envPath + ".tmp.*")
	if err != nil {
		t.Fatal(err)
	}
	if len(leftovers) != 0 {
		t.Fatalf("leftover temp files: %v", leftovers)
	}
}

func TestDeployWriteDDNSEnvSettingsMissingEnvFailsLoud(t *testing.T) {
	_, lib, _, _ := newWorkspace(t)
	session := newSession(t, deploytest.Scenario{})
	missing := filepath.Join(session.TempDir, "no-such-env", "strimserver.env")
	settingsPath := filepath.Join(session.TempDir, "ddns-config")
	writeFile(t, settingsPath, "DDNS_HOST=new\n", 0o600)
	result := invokeHelper(t, session, lib, "deploy_write_ddns_env_settings", missing, settingsPath)
	requireFailure(t, result, "missing env file")
	if _, err := os.Stat(missing); !os.IsNotExist(err) {
		t.Fatalf("missing env file was created (err=%v)", err)
	}
}

func TestDeployScriptPrintsOnlyEncoderPassphraseAndSourcesHelpers(t *testing.T) {
	_, _, deploySh, _ := newWorkspace(t)
	content := rewriteFile(t, deploySh)
	intended := regexp.MustCompile(`^[[:space:]]*printf "configure-local-encoder\.zsh --strimserver-host %s --passphrase %s\\n\\n" "\$ENCODER_HOST" "\$SRT_READ_PASSPHRASE"$`)
	if got := countLinesMatching(content, intended); got != 1 {
		t.Fatalf("intended encoder print count = %d, want 1", got)
	}
	if !strings.Contains(content, `ENCODER_HOST="${DDNS_FQDN:-$PUBLIC_IP}"`) {
		t.Fatal("deploy.sh does not prefer the DDNS FQDN for the encoder host")
	}
	printPattern := regexp.MustCompile(`^[[:space:]]*(printf|echo|print)[^#]*\$SRT_READ_PASSPHRASE([^_[:alnum:]]|$)`)
	fileRedirect := regexp.MustCompile(`> *"?\$SRT_READ_PASSPHRASE_FILE`)
	for index, line := range strings.Split(content, "\n") {
		if !printPattern.MatchString(line) || fileRedirect.MatchString(line) {
			continue
		}
		if !intended.MatchString(line) {
			t.Errorf("line %d prints SRT passphrase outside encoder command: %s", index+1, line)
		}
	}
	if !strings.Contains(content, "lib/deploy.sh") {
		t.Fatal("deploy.sh does not source lib/deploy.sh")
	}
}
