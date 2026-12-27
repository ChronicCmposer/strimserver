package securityhygiene

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

func discoverDeployScripts(t *testing.T) (string, string) {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	awsDir := filepath.Join(layout.WorkspaceDir, "deploy", "aws")
	return filepath.Join(awsDir, "deploy.sh"), filepath.Join(awsDir, "lib", "deploy.sh")
}

func readTextFile(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	return string(data)
}

func matchingLines(content string, pattern *regexp.Regexp) []int {
	var lines []int
	for index, line := range strings.Split(content, "\n") {
		if pattern.MatchString(line) {
			lines = append(lines, index+1)
		}
	}
	return lines
}

func TestDeployScriptsDoNotEnableXtrace(t *testing.T) {
	deploySh, deployLib := discoverDeployScripts(t)
	xtrace := regexp.MustCompile(`^[[:space:]]*(set[[:space:]]+-[a-zA-Z]*x[a-zA-Z]*([[:space:]]|$)|set[[:space:]]+-o[[:space:]]+xtrace|(export[[:space:]]+)?(PS4|BASH_XTRACEFD)=|export[[:space:]]+(SHELLOPTS|BASHOPTS)([[:space:]=]|$))`)
	for _, path := range []string{deploySh, deployLib} {
		content := readTextFile(t, path)
		lines := matchingLines(content, xtrace)
		if len(lines) != 0 {
			t.Errorf("%s enables shell xtrace or trace hooks at lines %v", path, lines)
		}
	}
}

func TestDeployScriptSecretSurface(t *testing.T) {
	deploySh, _ := discoverDeployScripts(t)
	content := readTextFile(t, deploySh)
	intended := regexp.MustCompile(`^[[:space:]]*printf "configure-local-encoder\.zsh --strimserver-host %s --passphrase %s\\n\\n" "\$ENCODER_HOST" "\$SRT_READ_PASSPHRASE"$`)
	if got := matchingLines(content, intended); len(got) != 1 {
		t.Errorf("deploy/aws/deploy.sh must print the encoder command exactly once (found %d)", len(got))
	}
	if !strings.Contains(content, `ENCODER_HOST="${DDNS_FQDN:-$PUBLIC_IP}"`) {
		t.Error("deploy/aws/deploy.sh does not prefer the DDNS FQDN for the encoder host")
	}
	printPattern := regexp.MustCompile(`^[[:space:]]*(printf|echo|print)[^#]*\$SRT_READ_PASSPHRASE([^_[:alnum:]]|$)`)
	fileRedirect := regexp.MustCompile(`> *"?\$SRT_READ_PASSPHRASE_FILE`)
	for index, line := range strings.Split(content, "\n") {
		if !printPattern.MatchString(line) || fileRedirect.MatchString(line) {
			continue
		}
		if !intended.MatchString(line) {
			t.Errorf("deploy/aws/deploy.sh line %d prints the SRT passphrase outside the encoder command: %s", index+1, line)
		}
	}
	passphraseMode := regexp.MustCompile(`(chmod[[:space:]]+0?600[^#]*SRT_READ_PASSPHRASE_FILE|install[[:space:]][^#]*-m[[:space:]]*0?600[^#]*SRT_READ_PASSPHRASE_FILE)`)
	umaskPrivate := regexp.MustCompile(`^[[:space:]]*umask[[:space:]]+077([[:space:]]|$)`)
	if len(matchingLines(content, passphraseMode)) == 0 && len(matchingLines(content, umaskPrivate)) == 0 {
		t.Error("deploy/aws/deploy.sh does not pin the SRT passphrase file to 0600")
	}
	envMode := regexp.MustCompile(`(chmod[[:space:]]+0?600[^#]*(strimserver\.env|\$ENV_FILE"?[[:space:]]*$)|install[[:space:]][^#]*-m[[:space:]]*0?600[^#]*strimserver\.env)`)
	if len(matchingLines(content, envMode)) == 0 {
		t.Error("deploy/aws/deploy.sh does not pin the runtime env file to 0600")
	}
}

func TestDeployPrepareLogsDirectoryModes(t *testing.T) {
	_, deployLib := discoverDeployScripts(t)
	session, err := deploytest.NewSession(deploytest.SessionOptions{BaseDir: t.TempDir()})
	if err != nil {
		t.Fatalf("NewSession: %v", err)
	}
	t.Cleanup(func() {
		if err := session.Close(); err != nil {
			t.Errorf("Session.Close: %v", err)
		}
	})
	logsDir := filepath.Join(session.TempDir, "helper-logs")
	script := filepath.Join(session.WorkDir, "logs.sh")
	content := "set +eu\nsource \"$1\"\nmkdir -p \"$2\"\n: >\"$2/sample.log\"\ndeploy_prepare_logs_directory \"$2\" sudo\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	result, err := session.Run(deploytest.RunOptions{
		Script: script,
		Args:   []string{deployLib, logsDir},
		Env:    map[string]string{"DEPLOY_LOGS_ROOT": logsDir},
	})
	if err != nil {
		t.Fatalf("run logs helper: %v", err)
	}
	if result.ExitCode != 0 {
		t.Fatalf("sourcing deploy/aws/lib/deploy.sh / calling deploy_prepare_logs_directory failed (exit %d): %s", result.ExitCode, result.Stderr)
	}
	dirInfo, err := os.Stat(logsDir)
	if err != nil {
		t.Fatalf("stat logs dir: %v", err)
	}
	if !dirInfo.IsDir() || dirInfo.Mode().Perm() != 0o755 {
		t.Errorf("logs directory mode = %04o, want 755 dir", dirInfo.Mode().Perm())
	}
	fileInfo, err := os.Stat(filepath.Join(logsDir, "sample.log"))
	if err != nil {
		t.Fatalf("stat sample.log: %v", err)
	}
	if fileInfo.Mode().Perm() != 0o640 {
		t.Errorf("sample.log mode = %04o, want 640", fileInfo.Mode().Perm())
	}
}
