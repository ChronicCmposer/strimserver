package deploytest

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestValidateExecutableRejectsHostPaths(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	if err := ValidateExecutable("/bin/sh", session.Layout.RunfilesDir); err == nil || !strings.Contains(err.Error(), "outside allowed roots") {
		t.Fatalf("host /bin/sh error = %v", err)
	}
	if err := ValidateExecutable(session.Layout.FakeBinary, session.Root); err == nil || !strings.Contains(err.Error(), "outside allowed roots") {
		t.Fatalf("fake binary outside root error = %v", err)
	}
	if err := ValidateExecutable(session.Layout.FakeBinary, session.Layout.RunfilesDir); err != nil {
		t.Fatalf("fake binary validation: %v", err)
	}
}

func TestValidateExecutableRejectsBadModesAndDirectories(t *testing.T) {
	dir := t.TempDir()
	file := filepath.Join(dir, "tool")
	if err := os.WriteFile(file, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := ValidateExecutable(file, dir); err == nil || !strings.Contains(err.Error(), "not executable") {
		t.Fatalf("non-executable error = %v", err)
	}
	if err := ValidateExecutable(dir, dir); err == nil || !strings.Contains(err.Error(), "is a directory") {
		t.Fatalf("directory error = %v", err)
	}
	if err := ValidateExecutable("relative/tool", dir); err == nil || !strings.Contains(err.Error(), "not absolute") {
		t.Fatalf("relative error = %v", err)
	}
}

func TestSessionValidateRejectsTamperedFakeCommand(t *testing.T) {
	t.Run("wrong target", func(t *testing.T) {
		session := newSessionForTest(t, Scenario{})
		link := filepath.Join(session.FakeBinDir, "systemctl")
		if err := os.Remove(link); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink("/bin/true", link); err != nil {
			t.Fatal(err)
		}
		err := session.Validate()
		if err == nil || !strings.Contains(err.Error(), "points to") {
			t.Fatalf("Validate error = %v", err)
		}
	})
	t.Run("unexpected entry", func(t *testing.T) {
		session := newSessionForTest(t, Scenario{})
		evil := filepath.Join(session.FakeBinDir, "evil")
		if err := os.WriteFile(evil, []byte("#!/bin/sh\n"), 0o755); err != nil {
			t.Fatal(err)
		}
		err := session.Validate()
		if err == nil || !strings.Contains(err.Error(), "unexpected executable") {
			t.Fatalf("Validate error = %v", err)
		}
	})
	t.Run("missing entry", func(t *testing.T) {
		session := newSessionForTest(t, Scenario{})
		if err := os.Remove(filepath.Join(session.FakeBinDir, "sudo")); err != nil {
			t.Fatal(err)
		}
		err := session.Validate()
		if err == nil || !strings.Contains(err.Error(), "missing") {
			t.Fatalf("Validate error = %v", err)
		}
	})
}

func TestSessionRunFailsBeforeExecutingWhenGuardFails(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	script := filepath.Join(session.WorkDir, "probe.sh")
	if err := os.WriteFile(script, []byte("#!/bin/bash\nprintf ran\\n\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(session.FakeBinDir, "systemctl")
	if err := os.Remove(link); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("/bin/true", link); err != nil {
		t.Fatal(err)
	}
	result, err := session.RunScript(script)
	if err == nil || !strings.Contains(err.Error(), "hermetic guard") {
		t.Fatalf("RunScript error = %v result=%+v", err, result)
	}
}

func TestSessionRunRejectsHostToolLookupAndAcceptsRunfilesCommands(t *testing.T) {
	session := newSessionForTest(t, Scenario{})
	script := filepath.Join(session.WorkDir, "lookup.sh")
	content := "#!/bin/bash\ncommand -v sha1sum >/dev/null\nprintf 'lookup=%s\\n' \"$?\"\nsha1sum </dev/null\nprintf 'run=%s\\n' \"$?\"\nsystemctl restart demo.service\nprintf 'systemctl=%s\\n' \"$?\"\nbusybox echo pinned-ok\nprintf 'path=%s\\n' \"$PATH\"\n"
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	result, err := session.RunScript(script)
	if err != nil {
		t.Fatalf("RunScript: %v", err)
	}
	wantPath := session.FakeBinDir + string(os.PathListSeparator) + session.Layout.ShellBinDir
	want := "lookup=1\nrun=127\nsystemctl=0\npinned-ok\npath=" + wantPath + "\n"
	if result.ExitCode != 0 || result.Stdout != want {
		t.Fatalf("result = %+v, want stdout %q", result, want)
	}
	if !strings.Contains(result.Stderr, "sha1sum: command not found") {
		t.Fatalf("stderr = %q, want clear host-tool lookup failure", result.Stderr)
	}
}
