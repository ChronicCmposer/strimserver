package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeFakeExecutable(t *testing.T, dir, name, body string) string {
	t.Helper()
	path := filepath.Join(dir, name)
	if err := os.MkdirAll(filepath.Dir(path), 0755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(body), 0755); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestBuildArgsPrependsStrimserverDefaults(t *testing.T) {
	got := buildArgs([]string{"minor", "--branch", "feature"})
	want := []string{"--branch", "dev", "--message-prefix", "strimserver", "minor", "--branch", "feature"}
	if strings.Join(got, "\x00") != strings.Join(want, "\x00") {
		t.Fatalf("buildArgs() = %v, want %v", got, want)
	}
}

func TestResolveBinaryFromRunfilesDir(t *testing.T) {
	root := t.TempDir()
	path := writeFakeExecutable(t, filepath.Join(root, "_main", "third_party", "workspace-tools"), "bump_version", "#!/bin/sh\nexit 0\n")
	getenv := func(key string) string {
		if key == "RUNFILES_DIR" {
			return root
		}
		return ""
	}
	resolved, err := resolveBinary(getenv)
	if err != nil {
		t.Fatalf("resolveBinary() error = %v", err)
	}
	if resolved != path {
		t.Fatalf("resolveBinary() = %q, want %q", resolved, path)
	}
}

func TestResolveBinaryFromManifest(t *testing.T) {
	root := t.TempDir()
	fake := writeFakeExecutable(t, filepath.Join(root, "bin"), "bump_version", "#!/bin/sh\nexit 0\n")
	manifest := filepath.Join(root, "runfiles.manifest")
	content := "_main/third_party/workspace-tools/bump_version " + fake + "\n"
	if err := os.WriteFile(manifest, []byte(content), 0644); err != nil {
		t.Fatal(err)
	}
	getenv := func(key string) string {
		if key == "RUNFILES_MANIFEST_FILE" {
			return manifest
		}
		return ""
	}
	resolved, err := resolveBinary(getenv)
	if err != nil {
		t.Fatalf("resolveBinary() error = %v", err)
	}
	if resolved != fake {
		t.Fatalf("resolveBinary() = %q, want %q", resolved, fake)
	}
}

func TestRunForwardsArgsToFakeExecutable(t *testing.T) {
	root := t.TempDir()
	script := "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done\n"
	writeFakeExecutable(t, filepath.Join(root, "_main", "third_party", "workspace-tools"), "bump_version", script)
	getenv := func(key string) string {
		if key == "RUNFILES_DIR" {
			return root
		}
		return ""
	}
	var stdout, stderr bytes.Buffer
	code := run([]string{"minor", "--branch", "feature"}, getenv, strings.NewReader(""), &stdout, &stderr)
	if code != 0 {
		t.Fatalf("run() code = %d, stderr = %q", code, stderr.String())
	}
	want := "--branch\ndev\n--message-prefix\nstrimserver\nminor\n--branch\nfeature\n"
	if stdout.String() != want {
		t.Fatalf("run() stdout = %q, want %q", stdout.String(), want)
	}
}

func TestRunPropagatesExitCode(t *testing.T) {
	root := t.TempDir()
	writeFakeExecutable(t, filepath.Join(root, "_main", "third_party", "workspace-tools"), "bump_version", "#!/bin/sh\nexit 7\n")
	getenv := func(key string) string {
		if key == "RUNFILES_DIR" {
			return root
		}
		return ""
	}
	var stdout, stderr bytes.Buffer
	code := run([]string{"patch"}, getenv, strings.NewReader(""), &stdout, &stderr)
	if code != 7 {
		t.Fatalf("run() code = %d, want 7", code)
	}
}
