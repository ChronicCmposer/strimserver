package deploytest

import (
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

func newSessionForTest(t *testing.T, scenario Scenario) *Session {
	t.Helper()
	session, err := NewSession(SessionOptions{BaseDir: t.TempDir(), Scenario: scenario})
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

func TestNewSessionLayoutAndEnvironment(t *testing.T) {
	t.Setenv("HOST_SECRET", "must-not-leak")
	session := newSessionForTest(t, Scenario{})
	for _, dir := range []string{session.Root, session.HomeDir, session.TempDir, session.StateDir, session.FakeBinDir, session.WorkDir} {
		info, err := os.Stat(dir)
		if err != nil || !info.IsDir() {
			t.Fatalf("session directory %s missing: %v", dir, err)
		}
	}
	if !isWithin(session.Root, session.HomeDir) || !isWithin(session.Root, session.StateDir) {
		t.Fatalf("session subdirectories escaped root %s", session.Root)
	}
	environment, err := session.Environment()
	if err != nil {
		t.Fatalf("Environment: %v", err)
	}
	if _, leaked := environment["HOST_SECRET"]; leaked {
		t.Fatal("sanitized environment leaked HOST_SECRET")
	}
	wantPath := session.FakeBinDir + string(os.PathListSeparator) + session.Layout.ShellBinDir
	if environment["PATH"] != wantPath {
		t.Fatalf("PATH = %q, want %q", environment["PATH"], wantPath)
	}
	if environment[StateDirEnv] != session.StateDir {
		t.Fatalf("state dir = %q, want %q", environment[StateDirEnv], session.StateDir)
	}
	for _, key := range []string{"HOME", "TMPDIR", "TMP", "TEMP"} {
		if !isWithin(session.Root, environment[key]) {
			t.Fatalf("%s = %q escaped session root", key, environment[key])
		}
	}
	if environment["LANG"] != "C" || environment["LC_ALL"] != "C" || environment["TZ"] != "UTC" {
		t.Fatalf("locale environment = LANG=%q LC_ALL=%q TZ=%q", environment["LANG"], environment["LC_ALL"], environment["TZ"])
	}
	if _, err := session.Environment(); err != nil {
		t.Fatal(err)
	}
	if err := session.Validate(); err != nil {
		t.Fatalf("Validate: %v", err)
	}
}

func TestNewSessionRejectsReservedEnvironment(t *testing.T) {
	_, err := NewSession(SessionOptions{BaseDir: t.TempDir(), Env: map[string]string{"PATH": "/bin"}})
	if err == nil || !strings.Contains(err.Error(), "reserved") {
		t.Fatalf("NewSession PATH override error = %v", err)
	}
	session := newSessionForTest(t, Scenario{})
	if _, err := session.Run(RunOptions{Script: filepath.Join(session.WorkDir, "missing.sh"), Env: map[string]string{"HOME": "/tmp"}}); err == nil || !strings.Contains(err.Error(), "reserved") {
		t.Fatalf("Run reserved env error = %v", err)
	}
}

func TestSessionCloseRemovesRoot(t *testing.T) {
	session, err := NewSession(SessionOptions{BaseDir: t.TempDir()})
	if err != nil {
		t.Fatalf("NewSession: %v", err)
	}
	root := session.Root
	if err := session.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if _, err := os.Stat(root); !os.IsNotExist(err) {
		t.Fatalf("session root still exists: %v", err)
	}
	if err := session.Close(); err != nil {
		t.Fatalf("second Close: %v", err)
	}
}

func TestSessionWriteScenarioUpdatesFakeInput(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	if err := session.WriteScenario(Scenario{Responses: map[string]Response{"aws": {Stdout: "changed\n"}}}); err != nil {
		t.Fatalf("WriteScenario: %v", err)
	}
	scenario, err := ReadScenarioFile(session.ScenarioPath)
	if err != nil {
		t.Fatalf("ReadScenarioFile: %v", err)
	}
	if scenario.Responses["aws"].Stdout != "changed\n" {
		t.Fatalf("scenario response = %+v", scenario.Responses["aws"])
	}
	if err := session.WriteScenario(Scenario{Version: 99}); err == nil {
		t.Fatal("WriteScenario accepted unsupported version")
	}
}

func TestSessionStartReturnsProcessAndWait(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	script := filepath.Join(session.WorkDir, "start.sh")
	content := "#!/bin/bash\nprintf 'out\\n'\nprintf 'err\\n' >&2\nexit 7\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	process, err := session.Start(RunOptions{Script: script})
	if err != nil {
		t.Fatalf("Start: %v", err)
	}
	if process.Pid() == 0 {
		t.Fatal("Pid = 0")
	}
	result, err := process.Wait()
	if err != nil {
		t.Fatalf("Wait: %v", err)
	}
	if result.ExitCode != 7 || result.Stdout != "out\n" || result.Stderr != "err\n" {
		t.Fatalf("result = %+v", result)
	}
	second, secondErr := process.Wait()
	if secondErr != nil || second != result {
		t.Fatalf("second Wait = (%+v, %v)", second, secondErr)
	}
}

func TestSessionStartSignalReachesScript(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	ready := filepath.Join(session.WorkDir, "ready")
	release := filepath.Join(session.WorkDir, "release")
	script := filepath.Join(session.WorkDir, "signal.sh")
	content := "#!/bin/bash\ntrap 'exit 143' TERM\n: > \"$1\"\nwhile [ ! -f \"$2\" ]; do :; done\nexit 0\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	process, err := session.Start(RunOptions{Script: script, Args: []string{ready, release}})
	if err != nil {
		t.Fatalf("Start: %v", err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		if _, err := os.Stat(ready); err == nil {
			break
		}
		if time.Now().After(deadline) {
			process.Kill()
			t.Fatal("signal script did not become ready")
		}
		time.Sleep(5 * time.Millisecond)
	}
	if err := process.Signal(syscall.SIGTERM); err != nil {
		t.Fatalf("Signal: %v", err)
	}
	if err := os.WriteFile(release, []byte("1\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	result, err := process.Wait()
	if err != nil {
		t.Fatalf("Wait: %v", err)
	}
	if result.ExitCode != 143 {
		t.Fatalf("exit = %d, want 143\nstdout=%q\nstderr=%q", result.ExitCode, result.Stdout, result.Stderr)
	}
}
