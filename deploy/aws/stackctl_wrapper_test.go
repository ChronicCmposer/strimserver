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

func TestExtractVerb(t *testing.T) {
	cases := []struct {
		name string
		args []string
		want string
	}{
		{"no args", nil, ""},
		{"verb only", []string{"deploy"}, "deploy"},
		{"project before verb", []string{"--project", "other", "deploy"}, "deploy"},
		{"region before verb", []string{"--region", "us-east-1", "deploy"}, "deploy"},
		{"lock timeout before verb", []string{"--lock-timeout", "30", "deploy"}, "deploy"},
		{"project equals form before verb", []string{"--project=other", "deploy"}, "deploy"},
		{"region equals form before verb", []string{"--region=us-east-1", "deploy"}, "deploy"},
		{"lock timeout equals form before verb", []string{"--lock-timeout=30", "deploy"}, "deploy"},
		{"global between flags", []string{"--project", "other", "--json", "--region", "us-east-1", "deploy"}, "deploy"},
		{"json equals form", []string{"--json=true", "deploy"}, "deploy"},
		{"short yes flag", []string{"-y", "deploy"}, "deploy"},
		{"long yes flag", []string{"--yes", "deploy"}, "deploy"},
		{"dry run flag", []string{"--dry-run", "deploy"}, "deploy"},
		{"flags after verb", []string{"deploy", "--project", "other", "--json"}, "deploy"},
		{"help short flag", []string{"-h"}, ""},
		{"help long flag", []string{"--help"}, ""},
		{"version flag", []string{"--version"}, ""},
		{"help flag before verb", []string{"--help", "deploy"}, ""},
		{"short help flag before verb", []string{"-h", "terminate"}, ""},
		{"version flag before verb", []string{"--version", "deploy"}, ""},
		{"help flag after verb", []string{"deploy", "--help"}, ""},
		{"short help flag after verb", []string{"-y", "launch", "-h"}, ""},
		{"version flag after verb", []string{"deploy", "--version"}, ""},
		{"help flag after verb and flag value", []string{"deploy", "--allow-dirty", "--help"}, ""},
		{"help flag as unconsumed option value", []string{"deploy", "--tag", "--help"}, ""},
		{"help verb", []string{"help"}, "help"},
		{"version verb", []string{"version"}, "version"},
		{"status verb", []string{"status"}, "status"},
		{"refresh-ami verb", []string{"--yes", "refresh-ami"}, "refresh-ami"},
		{"project missing value", []string{"--project"}, ""},
		{"boolean flag only", []string{"-y"}, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := extractVerb(tc.args); got != tc.want {
				t.Fatalf("extractVerb(%v) = %q, want %q", tc.args, got, tc.want)
			}
		})
	}
}

func TestRunExecsPlannedChild(t *testing.T) {
	var stderr bytes.Buffer
	var gotPath string
	var gotArgv, gotEnv []string
	code := runWithProvenance(
		[]string{"STACKCTL_BIN=../stackctl-tool", "RUNFILES_DIR=/rf"},
		"/bin/irrelevant",
		[]string{"deploy"},
		&stderr,
		stampedProvenance(),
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

func stampedProvenance() provenance {
	return provenance{
		version: "1.2.3",
		commit:  "0123456789abcdef0123456789abcdef01234567",
	}
}

func unstampedProvenance() provenance {
	return provenance{version: placeholderVersion, commit: placeholderCommit}
}

func TestBlockedMutatingVerbsInUnstampedBuild(t *testing.T) {
	verbs := []string{"provision", "deploy", "refresh-ami", "launch", "terminate", "start", "stop", "reset-ddns"}
	cases := []struct {
		name string
		args []string
	}{
		{"verb only", nil},
		{"with yes flag", []string{"--yes"}},
		{"with short yes flag", []string{"-y"}},
		{"with globals", []string{"--project", "other", "--region", "us-east-1"}},
	}
	for _, verb := range verbs {
		for _, tc := range cases {
			t.Run(verb+"/"+tc.name, func(t *testing.T) {
				args := append(append([]string{}, tc.args...), verb)
				if tc.name == "with globals" {
					args = append(args, "--json")
				}
				var stderr bytes.Buffer
				executed := false
				code := runWithProvenance(
					[]string{"STACKCTL_BIN=stackctl-tool", "RUNFILES_DIR=/rf"},
					"/bin/irrelevant",
					args,
					&stderr,
					unstampedProvenance(),
					func(string, []string, []string) error {
						executed = true
						return nil
					},
				)
				if code != 1 {
					t.Fatalf("exit code = %d, want 1", code)
				}
				if executed {
					t.Fatal("exec was called for blocked mutating verb")
				}
				want := blockedVerbMessage(verb)
				if stderr.String() != want {
					t.Fatalf("stderr = %q, want %q", stderr.String(), want)
				}
				if !strings.Contains(stderr.String(), verb) {
					t.Fatalf("stderr lacks verb %q: %q", verb, stderr.String())
				}
				if !strings.Contains(stderr.String(), "--config=release") {
					t.Fatalf("stderr lacks --config=release guidance: %q", stderr.String())
				}
			})
		}
	}
}

func TestAllowedMutatingVerbsInStampedBuild(t *testing.T) {
	verbs := []string{"provision", "deploy", "refresh-ami", "launch", "terminate", "start", "stop", "reset-ddns"}
	for _, verb := range verbs {
		t.Run(verb, func(t *testing.T) {
			var stderr bytes.Buffer
			executed := false
			code := runWithProvenance(
				[]string{"STACKCTL_BIN=stackctl-tool", "RUNFILES_DIR=/rf"},
				"/bin/irrelevant",
				[]string{verb},
				&stderr,
				stampedProvenance(),
				func(string, []string, []string) error {
					executed = true
					return nil
				},
			)
			if code != 0 {
				t.Fatalf("exit code = %d, want 0 (stderr=%q)", code, stderr.String())
			}
			if !executed {
				t.Fatal("exec was not called for allowed stamped mutating verb")
			}
			if stderr.Len() != 0 {
				t.Fatalf("stderr = %q, want empty", stderr.String())
			}
		})
	}
}

func TestNonMutatingVerbsAllowedInBothBuilds(t *testing.T) {
	builds := []struct {
		name string
		p    provenance
	}{
		{"stamped", stampedProvenance()},
		{"unstamped", unstampedProvenance()},
	}
	argsCases := []struct {
		name string
		args []string
	}{
		{"status", []string{"status"}},
		{"logs", []string{"logs"}},
		{"help verb", []string{"help"}},
		{"version verb", []string{"version"}},
		{"help flag", []string{"--help"}},
		{"help flag before mutating verb", []string{"--help", "deploy"}},
		{"short help flag before mutating verb", []string{"-h", "terminate"}},
		{"help flag after mutating verb", []string{"deploy", "--help"}},
		{"short help flag after mutating verb", []string{"-y", "launch", "-h"}},
		{"version flag", []string{"--version"}},
		{"version flag before mutating verb", []string{"--version", "deploy"}},
		{"version flag after mutating verb", []string{"deploy", "--version"}},
		{"no verb", nil},
	}
	for _, build := range builds {
		for _, tc := range argsCases {
			t.Run(build.name+"/"+tc.name, func(t *testing.T) {
				var stderr bytes.Buffer
				executed := false
				code := runWithProvenance(
					[]string{"STACKCTL_BIN=stackctl-tool", "RUNFILES_DIR=/rf"},
					"/bin/irrelevant",
					tc.args,
					&stderr,
					build.p,
					func(string, []string, []string) error {
						executed = true
						return nil
					},
				)
				if code != 0 {
					t.Fatalf("exit code = %d, want 0 (stderr=%q)", code, stderr.String())
				}
				if !executed {
					t.Fatal("exec was not called for non-mutating invocation")
				}
				if stderr.Len() != 0 {
					t.Fatalf("stderr = %q, want empty", stderr.String())
				}
			})
		}
	}
}

func TestIsStamped(t *testing.T) {
	cases := []struct {
		name string
		p    provenance
		want bool
	}{
		{"stamped", stampedProvenance(), true},
		{"placeholder version", provenance{version: placeholderVersion, commit: "abc"}, false},
		{"placeholder commit", provenance{version: "1.2.3", commit: placeholderCommit}, false},
		{"empty version", provenance{version: "", commit: "abc"}, false},
		{"empty commit", provenance{version: "1.2.3", commit: ""}, false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := isStamped(tc.p); got != tc.want {
				t.Fatalf("isStamped(%+v) = %v, want %v", tc.p, got, tc.want)
			}
		})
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
