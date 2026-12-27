package fishdeploytest

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const fishWrapperScript = `set -uo pipefail
umask 077
cat() {
  local mode
  mode="$(command stat -c '%a' "$1" 2>/dev/null || printf 'missing')"
  printf '%s\t%s\n' "$mode" "$*" >> "$FAKE_CAT_LOG"
  command cat "$@"
}
FISH_DEPLOY_LIB_ONLY=1
source "$1"
shift
"$@"
`

type fishFixture struct {
	session *deploytest.Session
	wrapper string
	catLog  string
	lib     string
	env     map[string]string
}

func writeFishFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func newFishFixture(t *testing.T) fishFixture {
	t.Helper()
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
	wrapper := filepath.Join(session.WorkDir, "invoke_fish.sh")
	if err := os.WriteFile(wrapper, []byte(fishWrapperScript), 0o644); err != nil {
		t.Fatalf("write wrapper: %v", err)
	}
	catLog := filepath.Join(session.Root, "cat.log")
	return fishFixture{
		session: session,
		wrapper: wrapper,
		catLog:  catLog,
		lib:     filepath.Join(layout.WorkspaceDir, "deploy", "aws", "fish-deploy.sh"),
		env:     map[string]string{"FAKE_CAT_LOG": catLog},
	}
}

func (fixture fishFixture) run(t *testing.T, args ...string) deploytest.RunResult {
	t.Helper()
	callArgs := append([]string{fixture.lib}, args...)
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: fixture.wrapper,
		Args:   callArgs,
		Dir:    fixture.session.WorkDir,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("run fish wrapper: %v", err)
	}
	return result
}

func (fixture fishFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

type fishCatRead struct {
	mode string
	path string
}

func (fixture fishFixture) catReads(t *testing.T) []fishCatRead {
	t.Helper()
	data, err := os.ReadFile(fixture.catLog)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		t.Fatalf("read cat log: %v", err)
	}
	var reads []fishCatRead
	for _, line := range strings.Split(strings.TrimSuffix(string(data), "\n"), "\n") {
		if line == "" {
			continue
		}
		parts := strings.SplitN(line, "\t", 2)
		if len(parts) != 2 {
			t.Fatalf("malformed cat log line %q", line)
		}
		reads = append(reads, fishCatRead{mode: parts[0], path: parts[1]})
	}
	return reads
}

func fishMode(t *testing.T, path string) os.FileMode {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat %s: %v", path, err)
	}
	return info.Mode().Perm()
}

func fishContent(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	return string(data)
}

func fishRequireSuccess(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func fishCountLines(content string, pattern *regexp.Regexp) int {
	count := 0
	for _, line := range strings.Split(content, "\n") {
		if pattern.MatchString(line) {
			count++
		}
	}
	return count
}

func fishHasLine(content string, want string) bool {
	for _, line := range strings.Split(content, "\n") {
		if line == want {
			return true
		}
	}
	return false
}

func fishContainsSequence(args []string, sequence ...string) bool {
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

func fishHasCall(calls []deploytest.CallRecord, command string, sequence ...string) bool {
	for _, call := range calls {
		if call.Command == command && fishContainsSequence(call.Args, sequence...) {
			return true
		}
	}
	return false
}

func fishRequireEmptyTemp(t *testing.T, dir string) {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("read temp dir %s: %v", dir, err)
	}
	if len(entries) != 0 {
		names := make([]string, 0, len(entries))
		for _, entry := range entries {
			names = append(names, entry.Name())
		}
		t.Errorf("temp directory %s not empty: %v", dir, names)
	}
}

func TestFishWriteSystemConfigRendersHeaderPromptAndModes(t *testing.T) {
	fixture := newFishFixture(t)
	promptFile := filepath.Join(fixture.session.Root, "prompt_login.fish")
	writeFishFile(t, promptFile, "set -gx PROMPT_REGRESSION_MARKER 1\n", 0o644)
	configFile := filepath.Join(fixture.session.Root, "system", "etc", "fish", "config.fish")
	configDir := filepath.Dir(configFile)

	result := fixture.run(t, "fish_write_system_config", configFile, promptFile, "sudo")
	fishRequireSuccess(t, result, "fish_write_system_config")

	if got := fishMode(t, configDir); got != 0o755 {
		t.Errorf("config directory mode = %04o, want 0755", got)
	}
	if got := fishMode(t, configFile); got != 0o644 {
		t.Errorf("config file mode = %04o, want 0644", got)
	}
	content := fishContent(t, configFile)
	if got := fishCountLines(content, regexp.MustCompile(`^if status is-interactive$`)); got != 1 {
		t.Errorf("header line count = %d, want 1", got)
	}
	if got := fishCountLines(content, regexp.MustCompile(`^set -gx fish_color_host_remote brcyan$`)); got != 1 {
		t.Errorf("host color header count = %d, want 1", got)
	}
	if !fishHasLine(content, "set -gx PROMPT_REGRESSION_MARKER 1") {
		t.Errorf("prompt body is missing from %q", content)
	}
	if got := fishCountLines(content, regexp.MustCompile(`^[[:space:]]*fish_vi_key_bindings$`)); got != 1 {
		t.Errorf("fish_vi_key_bindings count = %d, want 1", got)
	}

	calls := fixture.calls(t)
	if !fishHasCall(calls, "sudo", "install", "-d", "-m", "0755") {
		t.Errorf("sudo install -d -m 0755 was not recorded: %+v", calls)
	}
	if !fishHasCall(calls, "sudo", "install", "-m", "0644") {
		t.Errorf("sudo install -m 0644 was not recorded: %+v", calls)
	}
	reads := fixture.catReads(t)
	promptRead := false
	for _, read := range reads {
		if read.path == configFile {
			t.Errorf("unprivileged cat read the config file %s", configFile)
		}
		if read.path == promptFile {
			promptRead = true
		}
	}
	if !promptRead {
		t.Errorf("prompt file %s was never read", promptFile)
	}
	fishRequireEmptyTemp(t, fixture.session.TempDir)
}

func TestFishWriteSystemShellsCreatesOriginalAndShells(t *testing.T) {
	fixture := newFishFixture(t)
	fishShell := "/usr/local/bin/fish"
	root := filepath.Join(fixture.session.Root, "shells", "absent")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", root, err)
	}
	original := filepath.Join(root, "shells.original")
	shells := filepath.Join(root, "shells")
	writeFishFile(t, shells, "/bin/bash\n/bin/sh\n", 0o644)

	result := fixture.run(t, "fish_write_system_shells", fishShell, original, shells, "sudo")
	fishRequireSuccess(t, result, "fish_write_system_shells absent original")

	if got := fishMode(t, original); got != 0o644 {
		t.Errorf("original mode = %04o, want 0644", got)
	}
	if got := fishMode(t, shells); got != 0o644 {
		t.Errorf("shells mode = %04o, want 0644", got)
	}
	lines := strings.Split(strings.TrimSuffix(fishContent(t, shells), "\n"), "\n")
	if len(lines) == 0 || lines[0] != fishShell {
		t.Errorf("first shells entry = %q, want %q", lines[0], fishShell)
	}
	if got := strings.Join(lines[1:], "\n"); got != "/bin/bash\n/bin/sh" {
		t.Errorf("remaining shells entries = %q, want %q", got, "/bin/bash\n/bin/sh")
	}
	if got := fishCountLines(fishContent(t, shells), regexp.MustCompile(`^`+regexp.QuoteMeta(fishShell)+`$`)); got != 1 {
		t.Errorf("fish shell count = %d, want 1", got)
	}
	calls := fixture.calls(t)
	if !fishHasCall(calls, "sudo", "chmod", "0644", original) {
		t.Errorf("sudo chmod 0644 %s was not recorded: %+v", original, calls)
	}
	if !fishHasCall(calls, "sudo", "install", "-m", "0644", shells, original) {
		t.Errorf("sudo install -m 0644 %s %s was not recorded: %+v", shells, original, calls)
	}
	fishRequireEmptyTemp(t, fixture.session.TempDir)
}

func TestFishWriteSystemShellsRepairsModeBeforeReading(t *testing.T) {
	fixture := newFishFixture(t)
	fishShell := "/usr/local/bin/fish"
	root := filepath.Join(fixture.session.Root, "shells", "repair")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", root, err)
	}
	original := filepath.Join(root, "shells.original")
	shells := filepath.Join(root, "shells")
	writeFishFile(t, original, "/bin/bash\n/usr/bin/zsh\n", 0o600)
	writeFishFile(t, shells, "/bin/sh\n", 0o644)

	result := fixture.run(t, "fish_write_system_shells", fishShell, original, shells, "sudo")
	fishRequireSuccess(t, result, "fish_write_system_shells repair")

	if got := fishMode(t, original); got != 0o644 {
		t.Errorf("original mode = %04o, want 0644", got)
	}
	if got := fishMode(t, shells); got != 0o644 {
		t.Errorf("shells mode = %04o, want 0644", got)
	}
	if got := fishContent(t, shells); got != fishShell+"\n/bin/bash\n/usr/bin/zsh\n" {
		t.Errorf("shells content = %q, want fish + existing entries", got)
	}
	if !fishHasCall(fixture.calls(t), "sudo", "chmod", "0644", original) {
		t.Errorf("sudo chmod 0644 %s was not recorded", original)
	}
	readOriginal := false
	for _, read := range fixture.catReads(t) {
		if read.path == original {
			readOriginal = true
			if read.mode != "644" {
				t.Errorf("original was read with mode %s, want 644 before cat", read.mode)
			}
		}
	}
	if !readOriginal {
		t.Errorf("original %s was never read", original)
	}
	fishRequireEmptyTemp(t, fixture.session.TempDir)
}

func TestFishWriteSystemShellsRepeatInvocationIsIdempotent(t *testing.T) {
	fixture := newFishFixture(t)
	fishShell := "/usr/local/bin/fish"
	root := filepath.Join(fixture.session.Root, "shells", "repeat")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", root, err)
	}
	original := filepath.Join(root, "shells.original")
	shells := filepath.Join(root, "shells")
	writeFishFile(t, original, "/bin/bash\n/usr/bin/zsh\n", 0o600)
	writeFishFile(t, shells, "/bin/sh\n", 0o644)

	first := fixture.run(t, "fish_write_system_shells", fishShell, original, shells, "sudo")
	fishRequireSuccess(t, first, "fish_write_system_shells first pass")
	firstShells := fishContent(t, shells)
	firstOriginal := fishContent(t, original)

	second := fixture.run(t, "fish_write_system_shells", fishShell, original, shells, "sudo")
	fishRequireSuccess(t, second, "fish_write_system_shells second pass")

	if got := fishContent(t, shells); got != firstShells {
		t.Errorf("repeat content changed:\nfirst:\n%s\nsecond:\n%s", firstShells, got)
	}
	if got := fishContent(t, original); got != firstOriginal {
		t.Errorf("repeat original changed: %q, want %q", got, firstOriginal)
	}
	if got := fishCountLines(fishContent(t, shells), regexp.MustCompile(`^`+regexp.QuoteMeta(fishShell)+`$`)); got != 1 {
		t.Errorf("fish shell count after repeat = %d, want 1", got)
	}
	if fishMode(t, original) != 0o644 || fishMode(t, shells) != 0o644 {
		t.Errorf("modes after repeat = %04o/%04o, want 0644/0644", fishMode(t, original), fishMode(t, shells))
	}
	fishRequireEmptyTemp(t, fixture.session.TempDir)
}
