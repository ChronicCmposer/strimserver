package main

import (
	"bytes"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func TestStripLeadingParentDirs(t *testing.T) {
	cases := []struct {
		in, want string
	}{
		{"stackctl-tool", "stackctl-tool"},
		{"../stackctl-tool", "stackctl-tool"},
		{"../../repo/bin", "repo/bin"},
		{"a/../b", "a/../b"},
		{"./bin", "./bin"},
	}
	for _, tc := range cases {
		if got := stripLeadingParentDirs(tc.in); got != tc.want {
			t.Errorf("stripLeadingParentDirs(%q) = %q, want %q", tc.in, got, tc.want)
		}
	}
}

func TestBuildArgv(t *testing.T) {
	args := []string{"-y", "deploy", "--flag=value"}
	got := buildArgv("/rf/stackctl-tool", args)
	want := []string{"/rf/stackctl-tool", "--project", "deploy/aws", "-y", "deploy", "--flag=value"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("buildArgv = %v, want %v", got, want)
	}
}

func TestBuildArgvNoArgs(t *testing.T) {
	got := buildArgv("/rf/stackctl-tool", nil)
	want := []string{"/rf/stackctl-tool", "--project", "deploy/aws"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("buildArgv = %v, want %v", got, want)
	}
}

func TestLocateRunfilesPrefersRunfilesDir(t *testing.T) {
	tmp := t.TempDir()
	sibling := filepath.Join(tmp, "bin.runfiles")
	if err := os.MkdirAll(sibling, 0o755); err != nil {
		t.Fatal(err)
	}
	dir, ok := locateRunfiles("/explicit/runfiles", filepath.Join(tmp, "bin"))
	if !ok || dir != "/explicit/runfiles" {
		t.Fatalf("locateRunfiles = (%q, %v), want (/explicit/runfiles, true)", dir, ok)
	}
}

func TestLocateRunfilesSiblingFallback(t *testing.T) {
	tmp := t.TempDir()
	invoked := filepath.Join(tmp, "bin")
	sibling := invoked + ".runfiles"
	if err := os.MkdirAll(sibling, 0o755); err != nil {
		t.Fatal(err)
	}
	dir, ok := locateRunfiles("", invoked)
	if !ok || dir != sibling {
		t.Fatalf("locateRunfiles = (%q, %v), want (%q, true)", dir, ok, sibling)
	}
}

func TestLocateRunfilesSiblingNotDir(t *testing.T) {
	tmp := t.TempDir()
	invoked := filepath.Join(tmp, "bin")
	if err := os.WriteFile(invoked+".runfiles", []byte("not a dir"), 0o644); err != nil {
		t.Fatal(err)
	}
	if dir, ok := locateRunfiles("", invoked); ok {
		t.Fatalf("locateRunfiles = (%q, true), want not found", dir)
	}
}

func TestPlanExecRunfilesDirAndExportedEnv(t *testing.T) {
	env := []string{
		"PATH=/usr/bin",
		"STACKCTL_BIN=stackctl-tool",
		"RUNFILES_DIR=/rf",
	}
	plan, errMsg, ok := planExec(env, "/unused/bin", []string{"--version"})
	if !ok {
		t.Fatalf("planExec failed: %q", errMsg)
	}
	if plan.path != "/rf/stackctl-tool" {
		t.Fatalf("path = %q, want /rf/stackctl-tool", plan.path)
	}
	wantArgv := []string{"/rf/stackctl-tool", "--project", "deploy/aws", "--version"}
	if !reflect.DeepEqual(plan.argv, wantArgv) {
		t.Fatalf("argv = %v, want %v", plan.argv, wantArgv)
	}
	if !containsEntry(plan.env, "RUNFILES_DIR=/rf") {
		t.Fatalf("env missing RUNFILES_DIR=/rf: %v", plan.env)
	}
	if !containsEntry(plan.env, "PATH=/usr/bin") {
		t.Fatalf("env lost PATH: %v", plan.env)
	}
}

func TestPlanExecStripsParentDirAndUsesSibling(t *testing.T) {
	tmp := t.TempDir()
	invoked := filepath.Join(tmp, "stackctl")
	runfiles := invoked + ".runfiles"
	if err := os.MkdirAll(runfiles, 0o755); err != nil {
		t.Fatal(err)
	}
	env := []string{"STACKCTL_BIN=../stackctl/stackctl-tool"}
	plan, errMsg, ok := planExec(env, invoked, nil)
	if !ok {
		t.Fatalf("planExec failed: %q", errMsg)
	}
	wantPath := filepath.Join(runfiles, "stackctl/stackctl-tool")
	if plan.path != wantPath {
		t.Fatalf("path = %q, want %q", plan.path, wantPath)
	}
	if !containsEntry(plan.env, "RUNFILES_DIR="+runfiles) {
		t.Fatalf("env missing exported sibling RUNFILES_DIR: %v", plan.env)
	}
}

func TestPlanExecReplacesExistingRunfilesEnv(t *testing.T) {
	tmp := t.TempDir()
	invoked := filepath.Join(tmp, "stackctl")
	runfiles := invoked + ".runfiles"
	if err := os.MkdirAll(runfiles, 0o755); err != nil {
		t.Fatal(err)
	}
	env := []string{
		"RUNFILES_DIR=",
		"STACKCTL_BIN=stackctl-tool",
	}
	plan, errMsg, ok := planExec(env, invoked, nil)
	if !ok {
		t.Fatalf("planExec failed: %q", errMsg)
	}
	count := 0
	for _, e := range plan.env {
		if strings.HasPrefix(e, "RUNFILES_DIR=") {
			count++
			if e != "RUNFILES_DIR="+runfiles {
				t.Fatalf("RUNFILES_DIR entry = %q, want %q", e, "RUNFILES_DIR="+runfiles)
			}
		}
	}
	if count != 1 {
		t.Fatalf("RUNFILES_DIR entries = %d, want 1: %v", count, plan.env)
	}
}

func TestMissingStackctlBin(t *testing.T) {
	var stderr bytes.Buffer
	executed := false
	code := run([]string{"RUNFILES_DIR=/rf"}, "/bin", nil, &stderr, func(string, []string, []string) error {
		executed = true
		return nil
	})
	if code != 1 {
		t.Fatalf("exit code = %d, want 1", code)
	}
	if executed {
		t.Fatal("exec was called despite missing STACKCTL_BIN")
	}
	if stderr.String() != missingBinMessage {
		t.Fatalf("stderr = %q, want %q", stderr.String(), missingBinMessage)
	}
	if !strings.Contains(stderr.String(), "bazel run") {
		t.Fatalf("stderr lacks bazel run guidance: %q", stderr.String())
	}
}

func TestMissingRunfiles(t *testing.T) {
	tmp := t.TempDir()
	var stderr bytes.Buffer
	executed := false
	code := run(
		[]string{"STACKCTL_BIN=stackctl-tool"},
		filepath.Join(tmp, "stackctl"),
		nil,
		&stderr,
		func(string, []string, []string) error {
			executed = true
			return nil
		},
	)
	if code != 1 {
		t.Fatalf("exit code = %d, want 1", code)
	}
	if executed {
		t.Fatal("exec was called despite missing runfiles")
	}
	if stderr.String() != runfilesMissingMessage {
		t.Fatalf("stderr = %q, want exactly %q", stderr.String(), runfilesMissingMessage)
	}
}

func TestRunExecsPlannedChild(t *testing.T) {
	var stderr bytes.Buffer
	var gotPath string
	var gotArgv, gotEnv []string
	code := run(
		[]string{"STACKCTL_BIN=../stackctl-tool", "RUNFILES_DIR=/rf"},
		"/bin/irrelevant",
		[]string{"deploy"},
		&stderr,
		func(argv0 string, argv []string, envv []string) error {
			gotPath, gotArgv, gotEnv = argv0, argv, envv
			return nil
		},
	)
	if code != 0 {
		t.Fatalf("exit code = %d, want 0 (stderr=%q)", code, stderr.String())
	}
	if gotPath != "/rf/stackctl-tool" {
		t.Fatalf("exec path = %q", gotPath)
	}
	wantArgv := []string{"/rf/stackctl-tool", "--project", "deploy/aws", "deploy"}
	if !reflect.DeepEqual(gotArgv, wantArgv) {
		t.Fatalf("exec argv = %v, want %v", gotArgv, wantArgv)
	}
	if !containsEntry(gotEnv, "RUNFILES_DIR=/rf") {
		t.Fatalf("exec env missing RUNFILES_DIR: %v", gotEnv)
	}
}

func containsEntry(env []string, want string) bool {
	for _, e := range env {
		if e == want {
			return true
		}
	}
	return false
}
