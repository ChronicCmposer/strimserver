package nvidiaversiontest

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"strimserver/tools/deploytest"
)

const floorVersion = "620.70.06"

type versionFixture struct {
	session  *deploytest.Session
	nvidiaSh string
	runRoot  string
	procFile string
}

func shellQuote(value string) string {
	return "'" + strings.ReplaceAll(value, "'", "'\"'\"'") + "'"
}

func writeVersionFile(t *testing.T, path string, content string, mode os.FileMode) {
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

func newVersionFixture(t *testing.T, scenario deploytest.Scenario) *versionFixture {
	t.Helper()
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
	if err := os.MkdirAll(runRoot, 0o777); err != nil {
		t.Fatalf("mkdir %s: %v", runRoot, err)
	}
	if err := os.Chmod(runRoot, 0o777); err != nil {
		t.Fatalf("chmod %s: %v", runRoot, err)
	}
	return &versionFixture{
		session:  session,
		nvidiaSh: filepath.Join(layout.WorkspaceDir, "deploy", "aws", "lib", "nvidia.sh"),
		runRoot:  runRoot,
		procFile: filepath.Join(runRoot, "proc-version"),
	}
}

func (fixture *versionFixture) run(t *testing.T, script string, env map[string]string) deploytest.RunResult {
	t.Helper()
	file, err := os.CreateTemp(fixture.runRoot, "script-*.sh")
	if err != nil {
		t.Fatalf("create script: %v", err)
	}
	content := "#!/usr/bin/env bash\nset -uo pipefail\nsource " + shellQuote(fixture.nvidiaSh) + "\n" + script + "\n"
	if _, err := file.WriteString(content); err != nil {
		t.Fatalf("write script: %v", err)
	}
	if err := file.Close(); err != nil {
		t.Fatalf("close script: %v", err)
	}
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: file.Name(),
		Dir:    fixture.runRoot,
		Env:    env,
	})
	if err != nil {
		t.Fatalf("run script: %v", err)
	}
	return result
}

func (fixture *versionFixture) runValue(t *testing.T, script string, env map[string]string) string {
	t.Helper()
	result := fixture.run(t, script, env)
	if result.ExitCode != 0 {
		t.Fatalf("script exited %d stderr=%s", result.ExitCode, result.Stderr)
	}
	return strings.TrimSpace(result.Stdout)
}

func (fixture *versionFixture) calls(t *testing.T) []deploytest.CallRecord {
	t.Helper()
	calls, err := fixture.session.Calls()
	if err != nil {
		t.Fatalf("Calls: %v", err)
	}
	return calls
}

func TestNvidiaDriverVersionCompare(t *testing.T) {
	fixture := newVersionFixture(t, deploytest.Scenario{})
	cases := []struct {
		name      string
		installed string
		minimum   string
		want      int
	}{
		{"below major", "595.112.07", "610", 1},
		{"below second minor", "609.99.99", "610", 1},
		{"equal major", "610", "610", 0},
		{"patch greater", "610.0.1", "610", 0},
		{"floor above minimum", floorVersion, "610", 0},
		{"equal full", floorVersion, floorVersion, 0},
		{"two component below", "609.5", "610", 1},
		{"two component equal", "610.0", "610", 0},
		{"leading zeros greater", "0610.070.006", "610.70.6", 0},
		{"leading zeros below", "0609.099.099", "610", 1},
		{"garbage installed", "not-a-version", "610", 2},
		{"garbage minimum", "610", "six-ten", 2},
		{"empty installed", "", "610", 2},
		{"empty minimum", "610", "", 2},
	}
	for _, testCase := range cases {
		t.Run(testCase.name, func(t *testing.T) {
			script := "nvidia_driver_ge " + shellQuote(testCase.installed) + " " + shellQuote(testCase.minimum)
			result := fixture.run(t, script, nil)
			if result.ExitCode != testCase.want {
				t.Fatalf("nvidia_driver_ge(%q, %q) exit=%d want %d stderr=%s",
					testCase.installed, testCase.minimum, result.ExitCode, testCase.want, result.Stderr)
			}
		})
	}
}

func TestNvidiaPinnedNevra(t *testing.T) {
	fixture := newVersionFixture(t, deploytest.Scenario{})
	t.Run("amd64", func(t *testing.T) {
		result := fixture.run(t, "nvidia__pinned_nevra x86_64", nil)
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if got := strings.TrimSpace(result.Stdout); got != "nvidia-open-3:"+floorVersion+"-1.el9" {
			t.Fatalf("nevra=%q", got)
		}
	})
	t.Run("arm64 warns gate g2", func(t *testing.T) {
		result := fixture.run(t, "nvidia__pinned_nevra aarch64", nil)
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if got := strings.TrimSpace(result.Stdout); got != "nvidia-open-"+floorVersion+"-1.amzn2023.noarch" {
			t.Fatalf("nevra=%q", got)
		}
		if !strings.Contains(result.Stderr, "Gate G2") {
			t.Fatalf("missing gate warning: %s", result.Stderr)
		}
	})
	t.Run("unsupported machine fails", func(t *testing.T) {
		result := fixture.run(t, "nvidia__pinned_nevra riscv64", nil)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
	})
}

func TestNvidiaSmiCsvParsing(t *testing.T) {
	fixture := newVersionFixture(t, deploytest.Scenario{})
	driverCases := []struct {
		name string
		raw  string
		want string
	}{
		{"header with comma", "driver_version, 620.70.06", "620.70.06"},
		{"padded value", "  620.70.06  ", "620.70.06"},
		{"header plus value", "driver_version\n620.70.06", "620.70.06"},
	}
	for _, testCase := range driverCases {
		t.Run("driver "+testCase.name, func(t *testing.T) {
			got := fixture.runValue(t, "nvidia_driver_of_smi "+shellQuote(testCase.raw), nil)
			if got != testCase.want {
				t.Fatalf("driver=%q want %q", got, testCase.want)
			}
		})
	}
	t.Run("driver N/A fails", func(t *testing.T) {
		result := fixture.run(t, "nvidia_driver_of_smi "+shellQuote("[N/A]"), nil)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
	})
	t.Run("compute cap header", func(t *testing.T) {
		got := fixture.runValue(t, "nvidia_compute_cap_of_smi "+shellQuote("compute_cap, 7.5"), nil)
		if got != "7.5" {
			t.Fatalf("compute=%q want 7.5", got)
		}
	})
	t.Run("compute cap N/A fails", func(t *testing.T) {
		result := fixture.run(t, "nvidia_compute_cap_of_smi "+shellQuote("[N/A]"), nil)
		if result.ExitCode == 0 {
			t.Fatalf("expected failure")
		}
	})
}

func TestNvidiaProcVersionReader(t *testing.T) {
	fixture := newVersionFixture(t, deploytest.Scenario{})
	cases := []struct {
		name    string
		content *string
		want    string
		fails   bool
	}{
		{
			name:    "nvrm line",
			content: stringPtr("NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  " + floorVersion + "  Release Build\n"),
			want:    floorVersion,
		},
		{
			name:    "prefixed line selects nvrm token",
			content: stringPtr("GCC version: gcc 13\nNVRM version: NVIDIA UNIX Open Kernel Module for x86_64  595.112.07  Release Build\n"),
			want:    "595.112.07",
		},
		{
			name:    "malformed payload rejected",
			content: stringPtr("no version here\n"),
			fails:   true,
		},
		{
			name:    "non numeric nvrm token rejected",
			content: stringPtr("NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  not.a.version  Release Build\n"),
			fails:   true,
		},
		{
			name:  "missing file rejected",
			fails: true,
		},
	}
	for index, testCase := range cases {
		t.Run(testCase.name, func(t *testing.T) {
			path := filepath.Join(fixture.runRoot, fmt.Sprintf("proc-%d", index))
			if testCase.content != nil {
				writeVersionFile(t, path, *testCase.content, 0o644)
			}
			result := fixture.run(t, "nvidia__proc_version", map[string]string{"NVIDIA_PROC_VERSION_FILE": path})
			if testCase.fails {
				if result.ExitCode == 0 {
					t.Fatalf("expected failure, stdout=%q", result.Stdout)
				}
				return
			}
			if result.ExitCode != 0 {
				t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
			}
			if got := strings.TrimSpace(result.Stdout); got != testCase.want {
				t.Fatalf("version=%q want %q", got, testCase.want)
			}
		})
	}
}

func stringPtr(value string) *string {
	return &value
}

func TestNvidiaDetectionPrecedence(t *testing.T) {
	procPayload := "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  595.112.07  Release Build\n"
	t.Run("proc wins over modinfo", func(t *testing.T) {
		fixture := newVersionFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{DriverVersion: floorVersion, RPMInstalled: true},
		})
		writeVersionFile(t, fixture.procFile, procPayload, 0o644)
		result := fixture.run(t, "nvidia__detect_installed_version", map[string]string{"NVIDIA_PROC_VERSION_FILE": fixture.procFile})
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if got := strings.TrimSpace(result.Stdout); got != "595.112.07" {
			t.Fatalf("version=%q want 595.112.07", got)
		}
		for _, call := range fixture.calls(t) {
			if call.Command == "modinfo" || call.Command == "nvidia-smi" {
				t.Fatalf("unexpected fallback call: %+v", call)
			}
		}
	})

	t.Run("modinfo before rpm", func(t *testing.T) {
		fixture := newVersionFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{DriverVersion: floorVersion, RPMInstalled: true},
			ResponseRules: []deploytest.ResponseRule{
				{
					Command:    "rpm",
					ArgsPrefix: []string{"-q", "--qf", "%{VERSION}"},
					Response:   deploytest.Response{Stdout: "610.0.0\n"},
				},
			},
		})
		result := fixture.run(t, "nvidia__detect_installed_version", map[string]string{"NVIDIA_PROC_VERSION_FILE": fixture.procFile})
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if got := strings.TrimSpace(result.Stdout); got != floorVersion {
			t.Fatalf("version=%q want %q", got, floorVersion)
		}
	})

	t.Run("rpm before nvidia smi", func(t *testing.T) {
		fixture := newVersionFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{DriverVersion: floorVersion, RPMInstalled: true, ModinfoMissing: true},
			ResponseRules: []deploytest.ResponseRule{
				{
					Command:    "rpm",
					ArgsPrefix: []string{"-q", "--qf", "%{VERSION}"},
					Response:   deploytest.Response{Stdout: "619.1.0\n"},
				},
			},
		})
		result := fixture.run(t, "nvidia__detect_installed_version", map[string]string{"NVIDIA_PROC_VERSION_FILE": fixture.procFile})
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if got := strings.TrimSpace(result.Stdout); got != "619.1.0" {
			t.Fatalf("version=%q want 619.1.0", got)
		}
	})

	t.Run("nvidia smi fallback", func(t *testing.T) {
		fixture := newVersionFixture(t, deploytest.Scenario{
			Driver: &deploytest.DriverScenario{DriverVersion: floorVersion, RPMInstalled: false, ModinfoMissing: true},
		})
		result := fixture.run(t, "nvidia__detect_installed_version", map[string]string{"NVIDIA_PROC_VERSION_FILE": fixture.procFile})
		if result.ExitCode != 0 {
			t.Fatalf("exit %d stderr=%s", result.ExitCode, result.Stderr)
		}
		if got := strings.TrimSpace(result.Stdout); got != floorVersion {
			t.Fatalf("version=%q want %q", got, floorVersion)
		}
		for _, call := range fixture.calls(t) {
			if call.Command == "nvidia-smi" {
				return
			}
		}
		t.Fatalf("nvidia-smi was not consulted")
	})
}
