package qemu

import (
	"bytes"
	"debug/elf"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func smokePath(t *testing.T, env, rel string) string {
	t.Helper()
	raw := os.Getenv(env)
	if raw == "" {
		t.Fatalf("%s is not set", env)
	}
	var candidates []string
	if srcdir := os.Getenv("TEST_SRCDIR"); srcdir != "" && !filepath.IsAbs(raw) {
		candidates = append(candidates, filepath.Join(srcdir, raw))
	}
	candidates = append(candidates, raw)
	if srcdir, workspace := os.Getenv("TEST_SRCDIR"), os.Getenv("TEST_WORKSPACE"); srcdir != "" && workspace != "" {
		candidates = append(candidates, filepath.Join(srcdir, workspace, rel))
	}
	for _, candidate := range candidates {
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	t.Fatalf("%s not found; tried %v", env, candidates)
	return ""
}

func qemuSmokeBinary(t *testing.T) string {
	return smokePath(t, "QEMU_SMOKE_BINARY", "third_party/qemu/qemu-x86-64")
}

func qemuGuestFixture(t *testing.T) string {
	return smokePath(t, "QEMU_GUEST_FIXTURE", "third_party/qemu/guest-fixture")
}

func TestQemuIsStaticAArch64WithSafeExecve(t *testing.T) {
	path := qemuSmokeBinary(t)
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read qemu binary: %v", err)
	}
	if !bytes.Contains(data, []byte("safe_execve")) {
		t.Fatal("qemu binary is missing the safe_execve marker")
	}
	f, err := elf.Open(path)
	if err != nil {
		t.Fatalf("open qemu binary as ELF: %v", err)
	}
	defer f.Close()
	if f.Machine != elf.EM_AARCH64 {
		t.Fatalf("qemu machine = %v, want %v", f.Machine, elf.EM_AARCH64)
	}
	for _, p := range f.Progs {
		if p.Type == elf.PT_INTERP {
			t.Fatal("qemu binary has a PT_INTERP segment; want static link")
		}
	}
}

func TestQemuReportsVersion(t *testing.T) {
	path := qemuSmokeBinary(t)
	out, err := exec.Command(path, "--version").CombinedOutput()
	if err != nil {
		t.Fatalf("qemu --version: %v: %s", err, out)
	}
	text := string(out)
	if !strings.Contains(text, "version 11.0.4") {
		t.Fatalf("qemu --version output = %q, want version 11.0.4", text)
	}
}

func TestQemuExecutesX86_64Fixture(t *testing.T) {
	qemu := qemuSmokeBinary(t)
	fixture := qemuGuestFixture(t)
	f, err := elf.Open(fixture)
	if err != nil {
		t.Fatalf("open guest fixture: %v", err)
	}
	if f.Machine != elf.EM_X86_64 {
		f.Close()
		t.Fatalf("guest fixture machine = %v, want %v", f.Machine, elf.EM_X86_64)
	}
	f.Close()
	out, err := exec.Command(qemu, fixture).CombinedOutput()
	if err != nil {
		t.Fatalf("run guest fixture: %v: %s", err, out)
	}
	if got, want := string(out), "qemu-guest-fixture-ok\n"; got != want {
		t.Fatalf("guest fixture output = %q, want %q", got, want)
	}
}
