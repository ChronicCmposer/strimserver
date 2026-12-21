package hermetic_probe

import (
	"debug/elf"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func probePath(t *testing.T) string {
	t.Helper()
	raw := os.Getenv("HERMETIC_PROBE_BINARY")
	if raw == "" {
		t.Fatal("HERMETIC_PROBE_BINARY is not set")
	}
	candidates := []string{raw}
	if srcdir, workspace := os.Getenv("TEST_SRCDIR"), os.Getenv("TEST_WORKSPACE"); srcdir != "" && workspace != "" {
		rel := "tools/bazel/hermetic_probe/" + filepath.Base(raw)
		candidates = append(candidates, filepath.Join(srcdir, workspace, rel))
	}
	for _, candidate := range candidates {
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	t.Fatalf("probe binary not found; tried %v", candidates)
	return ""
}

func TestProbeRunsAndIsAArch64(t *testing.T) {
	path := probePath(t)
	f, err := elf.Open(path)
	if err != nil {
		t.Fatalf("open probe as ELF: %v", err)
	}
	defer f.Close()
	if f.Machine != elf.EM_AARCH64 {
		t.Fatalf("probe machine = %v, want %v", f.Machine, elf.EM_AARCH64)
	}
	out, err := exec.Command(path).CombinedOutput()
	if err != nil {
		t.Fatalf("run probe: %v: %s", err, out)
	}
	if got, want := strings.TrimSpace(string(out)), "hermetic-llvm-probe:48"; got != want {
		t.Fatalf("probe output = %q, want %q", got, want)
	}
}
