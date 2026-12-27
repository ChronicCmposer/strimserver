package stackctlrendertest

import (
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const renderBaseEnv = `# fixture env
CONTAINERD_SOCKET="/containerd.sock"
EGRESS_SNAPSHOT_ID="fixture-egress-xyz"
TWITCH_STREAM_KEY=""
BANDWIDTH_TEST="false"
`

const failChmodOnTemp = `chmod() {
  for arg in "$@"; do
    case "$arg" in
      *.strimserver.env.*) return 1 ;;
    esac
  done
  command chmod "$@"
}
`

const failChownOnTemp = `chown() {
  for arg in "$@"; do
    case "$arg" in
      *.strimserver.env.*) return 1 ;;
    esac
  done
  command chown "$@"
}
`

const failEscapeSed = `sed() {
  for arg in "$@"; do
    case "$arg" in
      *'s/['*) return 1 ;;
    esac
  done
  command sed "$@"
}
`

const failRenderSed = `sed() {
  for arg in "$@"; do
    case "$arg" in
      *'^TWITCH_STREAM_KEY='*) return 1 ;;
    esac
  done
  command sed "$@"
}
`

const failGrepUnreadable = `grep() {
  for arg in "$@"; do
    case "$arg" in
      */strimserver.env) return 2 ;;
    esac
  done
  command grep "$@"
}
`

type renderFixture struct {
	session   *deploytest.Session
	layout    deploytest.Layout
	nvmeMount string
	packaged  string
	rendered  string
	configDir string
	stackctl  string
	env       map[string]string
}

func writeRenderFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func newRenderFixture(t *testing.T, serviceUser string) renderFixture {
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
	nvmeMount := filepath.Join(session.Root, "nvme")
	if err := os.MkdirAll(nvmeMount, 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", nvmeMount, err)
	}
	configDir := filepath.Join(nvmeMount, "config")
	return renderFixture{
		session:   session,
		layout:    layout,
		nvmeMount: nvmeMount,
		packaged:  filepath.Join(nvmeMount, "strimserver.env"),
		rendered:  filepath.Join(configDir, "strimserver.env"),
		configDir: configDir,
		stackctl:  filepath.Join(layout.WorkspaceDir, "deploy", "aws", "stackctl-setup.sh"),
		env: map[string]string{
			"NVME_MOUNT":               nvmeMount,
			"STACKCTL_REGION":          "us-east-1",
			"STRIMSERVER_SERVICE_USER": serviceUser,
		},
	}
}

func renderShellQuote(value string) string {
	return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'"
}

func (fixture renderFixture) run(t *testing.T, key string, overrides string, action string) deploytest.RunResult {
	t.Helper()
	content := "set -uo pipefail\n" +
		"source " + renderShellQuote(fixture.stackctl) + "\n" +
		"fetch_ssm_securestring() {\n  printf '%s' " + renderShellQuote(key) + "\n}\n" +
		overrides +
		action + "\n"
	script := filepath.Join(fixture.session.WorkDir, "render_env.sh")
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatalf("write wrapper: %v", err)
	}
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: script,
		Dir:    fixture.session.WorkDir,
		Env:    fixture.env,
	})
	if err != nil {
		t.Fatalf("run render_env wrapper: %v", err)
	}
	return result
}

func (fixture renderFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func renderRequireSuccess(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func renderRequireFailure(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode == 0 {
		t.Fatalf("%s succeeded, want failure\nstdout:\n%s\nstderr:\n%s", context, result.Stdout, result.Stderr)
	}
}

func renderMode(t *testing.T, path string) os.FileMode {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat %s: %v", path, err)
	}
	return info.Mode().Perm()
}

func renderContent(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	return string(data)
}

func renderFileHash(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func renderFilterWithoutTwitchKey(content string) string {
	var lines []string
	for _, line := range strings.Split(content, "\n") {
		if strings.HasPrefix(line, "TWITCH_STREAM_KEY=") {
			continue
		}
		lines = append(lines, line)
	}
	return strings.Join(lines, "\n")
}

func renderHasLine(content string, want string) bool {
	for _, line := range strings.Split(content, "\n") {
		if line == want {
			return true
		}
	}
	return false
}

func renderCountLines(content string, pattern *regexp.Regexp) int {
	count := 0
	for _, line := range strings.Split(content, "\n") {
		if pattern.MatchString(line) {
			count++
		}
	}
	return count
}

func renderTempFiles(t *testing.T, dir string) []string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		t.Fatalf("read dir %s: %v", dir, err)
	}
	var temps []string
	for _, entry := range entries {
		if strings.HasPrefix(entry.Name(), ".strimserver.env.") {
			temps = append(temps, entry.Name())
		}
	}
	return temps
}

func renderRequireNoLeftovers(t *testing.T, fixture renderFixture) {
	t.Helper()
	temps := renderTempFiles(t, fixture.configDir)
	if len(temps) != 0 {
		t.Errorf("leftover render temp files: %v", temps)
	}
}

func renderRequireTargetAbsent(t *testing.T, fixture renderFixture) {
	t.Helper()
	if _, err := os.Stat(fixture.rendered); err == nil {
		t.Errorf("rendered target %s exists, want absent", fixture.rendered)
	} else if !os.IsNotExist(err) {
		t.Errorf("stat rendered target %s: %v", fixture.rendered, err)
	}
}

func renderChownCalls(calls []deploytest.CallRecord) []deploytest.CallRecord {
	var matched []deploytest.CallRecord
	for _, call := range calls {
		if call.Command == "chown" {
			matched = append(matched, call)
		}
	}
	return matched
}

func TestRenderEnvOverlaysSSMKeyAndPreservesPackagedSource(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)
	key := "pinned-fake-key"
	sourceHash := renderFileHash(t, fixture.packaged)

	result := fixture.run(t, key, "", "render_env")
	renderRequireSuccess(t, result, "render_env")

	if _, err := os.Stat(fixture.rendered); err != nil {
		t.Fatalf("rendered output %s missing: %v", fixture.rendered, err)
	}
	rendered := renderContent(t, fixture.rendered)
	if renderFilterWithoutTwitchKey(rendered) != renderFilterWithoutTwitchKey(renderBaseEnv) {
		t.Errorf("non-TWITCH lines changed:\nrendered:\n%s\npackaged:\n%s", rendered, renderBaseEnv)
	}
	if !renderHasLine(rendered, `EGRESS_SNAPSHOT_ID="fixture-egress-xyz"`) {
		t.Errorf("distinctive packaged value missing from %q", rendered)
	}
	if !renderHasLine(rendered, `TWITCH_STREAM_KEY="pinned-fake-key"`) {
		t.Errorf("TWITCH_STREAM_KEY was not overlaid: %q", rendered)
	}
	if got := renderMode(t, fixture.rendered); got != 0o600 {
		t.Errorf("rendered mode = %04o, want 0600", got)
	}
	renderRequireNoLeftovers(t, fixture)
	if got := renderFileHash(t, fixture.packaged); got != sourceHash {
		t.Errorf("packaged source changed: %s != %s", got, sourceHash)
	}
	chowns := renderChownCalls(fixture.calls(t))
	if len(chowns) < 2 {
		t.Fatalf("chown calls = %d, want config dir and staged temp: %+v", len(chowns), chowns)
	}
	sawConfig := false
	sawTemp := false
	for _, call := range chowns {
		if len(call.Args) != 2 || call.Args[0] != "root:root" {
			t.Errorf("unexpected chown args %v, want root:root <path>", call.Args)
			continue
		}
		path := call.Args[1]
		if path == fixture.configDir {
			sawConfig = true
		}
		if filepath.Dir(path) == fixture.configDir && strings.HasPrefix(filepath.Base(path), ".strimserver.env.") {
			sawTemp = true
		}
	}
	if !sawConfig {
		t.Errorf("chown did not target config dir %s: %+v", fixture.configDir, chowns)
	}
	if !sawTemp {
		t.Errorf("chown did not target staged temp: %+v", chowns)
	}
}

func TestRenderEnvSkipsChownWhenServiceUserMissing(t *testing.T) {
	fixture := newRenderFixture(t, "strimserver-no-such-user-xyz")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "pinned-fake-key", "", "render_env")
	renderRequireSuccess(t, result, "render_env missing service user")
	if _, err := os.Stat(fixture.rendered); err != nil {
		t.Fatalf("rendered output %s missing: %v", fixture.rendered, err)
	}
	if chowns := renderChownCalls(fixture.calls(t)); len(chowns) != 0 {
		t.Errorf("chown calls = %+v, want none when service user is missing", chowns)
	}
}

func TestRenderEnvRepeatedCallWorksAndCleansUp(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "repeat-key", "", "render_env\nrender_env")
	renderRequireSuccess(t, result, "repeated render_env")
	rendered := renderContent(t, fixture.rendered)
	if !renderHasLine(rendered, `TWITCH_STREAM_KEY="repeat-key"`) {
		t.Errorf("repeated render output missing key: %q", rendered)
	}
	renderRequireNoLeftovers(t, fixture)
}

func TestRenderEnvChmodFailureLeavesNoTargetOrTemp(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "pinned-fake-key", failChmodOnTemp, "render_env")
	renderRequireFailure(t, result, "render_env chmod failure")
	if !strings.Contains(result.Stderr, "failed to chmod 600") {
		t.Errorf("stderr missing chmod diagnostic: %s", result.Stderr)
	}
	if !regexp.MustCompile(`failed to chmod 600 .*\.strimserver\.env\.`).MatchString(result.Stderr) {
		t.Errorf("chmod diagnostic does not name the staged temp: %s", result.Stderr)
	}
	renderRequireTargetAbsent(t, fixture)
	renderRequireNoLeftovers(t, fixture)
}

func TestRenderEnvChownFailureLeavesNoTargetOrTemp(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "pinned-fake-key", failChownOnTemp, "render_env")
	renderRequireFailure(t, result, "render_env chown failure")
	if !strings.Contains(result.Stderr, "failed to chown") {
		t.Errorf("stderr missing chown diagnostic: %s", result.Stderr)
	}
	if !regexp.MustCompile(`failed to chown .*\.strimserver\.env\.`).MatchString(result.Stderr) {
		t.Errorf("chown diagnostic does not name the staged temp: %s", result.Stderr)
	}
	renderRequireTargetAbsent(t, fixture)
	renderRequireNoLeftovers(t, fixture)
}

func TestRenderEnvMissingPackagedEnvFails(t *testing.T) {
	fixture := newRenderFixture(t, "root")

	result := fixture.run(t, "pinned-fake-key", "", "render_env")
	renderRequireFailure(t, result, "render_env missing packaged env")
	if !strings.Contains(result.Stderr, "is missing from the release bundle") {
		t.Errorf("stderr missing packaged-env diagnostic: %s", result.Stderr)
	}
	renderRequireTargetAbsent(t, fixture)
}

func TestRenderEnvMissingTwitchKeyLineFails(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, "CONTAINERD_SOCKET=\"/containerd.sock\"\nEGRESS_SNAPSHOT_ID=\"fixture-egress-xyz\"\n", 0o644)

	result := fixture.run(t, "pinned-fake-key", "", "render_env")
	renderRequireFailure(t, result, "render_env missing key line")
	if !strings.Contains(result.Stderr, "TWITCH_STREAM_KEY") {
		t.Errorf("stderr does not name TWITCH_STREAM_KEY: %s", result.Stderr)
	}
	renderRequireTargetAbsent(t, fixture)
}

func TestRenderEnvUnreadablePackagedEnvReportsGrepFailure(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "pinned-fake-key", failGrepUnreadable, "render_env")
	renderRequireFailure(t, result, "render_env unreadable packaged env")
	if !regexp.MustCompile(`could not read packaged .*strimserver\.env.*grep exit [2-9]`).MatchString(result.Stderr) {
		t.Errorf("stderr missing unreadable diagnostic: %s", result.Stderr)
	}
	if strings.Contains(result.Stderr, "has no TWITCH_STREAM_KEY= line") {
		t.Errorf("unreadable env was mislabelled as missing key line: %s", result.Stderr)
	}
	renderRequireTargetAbsent(t, fixture)
}

func TestRenderEnvEscapesSedMetacharactersInKey(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)
	key := `s3cr\et|with/&meta`

	result := fixture.run(t, key, "", "render_env")
	renderRequireSuccess(t, result, "render_env metacharacters")
	rendered := renderContent(t, fixture.rendered)
	if !renderHasLine(rendered, `TWITCH_STREAM_KEY="`+key+`"`) {
		t.Errorf("key did not render literally: %q", rendered)
	}
	checker := filepath.Join(fixture.session.WorkDir, "check_env.sh")
	writeRenderFile(t, checker, "set -a\n. \"$1\"\nset +a\n[[ \"$TWITCH_STREAM_KEY\" == \"$2\" ]]\n", 0o644)
	checkResult, err := fixture.session.Run(deploytest.RunOptions{
		Script: checker,
		Args:   []string{fixture.rendered, key},
		Dir:    fixture.session.WorkDir,
	})
	if err != nil {
		t.Fatalf("run rendered env check: %v", err)
	}
	renderRequireSuccess(t, checkResult, "sourcing rendered env")
}

func TestRenderEnvEscapeFailureDiagnostic(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "pinned-fake-key", failEscapeSed, "render_env")
	renderRequireFailure(t, result, "render_env escape failure")
	if !strings.Contains(result.Stderr, "failed to escape TWITCH_STREAM_KEY") {
		t.Errorf("stderr missing escape diagnostic: %s", result.Stderr)
	}
	renderRequireTargetAbsent(t, fixture)
	renderRequireNoLeftovers(t, fixture)
}

func TestRenderEnvRenderFailureCleansTemp(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, renderBaseEnv, 0o644)

	result := fixture.run(t, "pinned-fake-key", failRenderSed, "render_env")
	renderRequireFailure(t, result, "render_env render failure")
	if !strings.Contains(result.Stderr, "failed to render") {
		t.Errorf("stderr missing render diagnostic: %s", result.Stderr)
	}
	renderRequireNoLeftovers(t, fixture)
	renderRequireTargetAbsent(t, fixture)
}

func TestRenderEnvReplacesExistingPackagedKey(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	writeRenderFile(t, fixture.packaged, "EGRESS_SNAPSHOT_ID=\"fixture-egress-xyz\"\nTWITCH_STREAM_KEY=\"stale-packaged-value\"\nBANDWIDTH_TEST=\"false\"\n", 0o644)

	result := fixture.run(t, "fresh-ssm-key", "", "render_env")
	renderRequireSuccess(t, result, "render_env existing key")
	rendered := renderContent(t, fixture.rendered)
	if !renderHasLine(rendered, `TWITCH_STREAM_KEY="fresh-ssm-key"`) {
		t.Errorf("existing key was not replaced: %q", rendered)
	}
	if got := renderCountLines(rendered, regexp.MustCompile(`^TWITCH_STREAM_KEY=`)); got != 1 {
		t.Errorf("TWITCH_STREAM_KEY line count = %d, want 1", got)
	}
}

func TestRenderEnvPreservesPackagedEnvFromBundle(t *testing.T) {
	fixture := newRenderFixture(t, "root")
	packagedSource := filepath.Join(fixture.layout.WorkspaceDir, "core", "strimserver.env")
	packagedContent := renderContent(t, packagedSource)
	writeRenderFile(t, fixture.packaged, packagedContent, 0o644)
	sourceHash := renderFileHash(t, fixture.packaged)

	result := fixture.run(t, "pinned-fake-key", "", "render_env")
	renderRequireSuccess(t, result, "render_env packaged bundle env")
	rendered := renderContent(t, fixture.rendered)
	if renderFilterWithoutTwitchKey(rendered) != renderFilterWithoutTwitchKey(packagedContent) {
		t.Errorf("packaged non-TWITCH lines changed:\nrendered:\n%s\npackaged:\n%s", rendered, packagedContent)
	}
	if !renderHasLine(rendered, `TWITCH_STREAM_KEY="pinned-fake-key"`) {
		t.Errorf("packaged bundle key was not overlaid: %q", rendered)
	}
	if got := renderMode(t, fixture.rendered); got != 0o600 {
		t.Errorf("rendered mode = %04o, want 0600", got)
	}
	renderRequireNoLeftovers(t, fixture)
	if got := renderFileHash(t, fixture.packaged); got != sourceHash {
		t.Errorf("packaged source changed: %s != %s", got, sourceHash)
	}
}
