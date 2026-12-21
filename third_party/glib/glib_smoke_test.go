package glib

import (
	"debug/elf"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func smokeBinaryPath(t *testing.T) string {
	t.Helper()
	raw := os.Getenv("GLIB_SMOKE_BINARY")
	if raw == "" {
		t.Fatal("GLIB_SMOKE_BINARY is not set")
	}
	candidates := []string{raw}
	if srcdir, workspace := os.Getenv("TEST_SRCDIR"), os.Getenv("TEST_WORKSPACE"); srcdir != "" && workspace != "" {
		rel := "third_party/glib/" + filepath.Base(raw)
		candidates = append(candidates, filepath.Join(srcdir, workspace, rel))
	}
	for _, candidate := range candidates {
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	t.Fatalf("glib smoke binary not found; tried %v", candidates)
	return ""
}

func TestGlibSmokeRunsStaticallyOnAArch64(t *testing.T) {
	path := smokeBinaryPath(t)
	f, err := elf.Open(path)
	if err != nil {
		t.Fatalf("open glib smoke binary as ELF: %v", err)
	}
	defer f.Close()
	if f.Machine != elf.EM_AARCH64 {
		t.Fatalf("glib smoke machine = %v, want %v", f.Machine, elf.EM_AARCH64)
	}
	for _, p := range f.Progs {
		if p.Type == elf.PT_INTERP {
			t.Fatalf("glib smoke binary has a PT_INTERP segment; want static link")
		}
	}
	out, err := exec.Command(path).CombinedOutput()
	if err != nil {
		t.Fatalf("run glib smoke binary: %v: %s", err, out)
	}
	if got, want := strings.TrimSpace(string(out)), "glib-smoke:35:1:1"; got != want {
		t.Fatalf("glib smoke output = %q, want %q", got, want)
	}
}
