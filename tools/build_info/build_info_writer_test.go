package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestResolveProvenanceValid(t *testing.T) {
	p := resolveProvenance(parseStatus("STABLE_GIT_TAG v2.1.2\nSTABLE_GIT_COMMIT abc123\n"))
	if p.version != "2.1.2" {
		t.Fatalf("version = %q, want 2.1.2", p.version)
	}
	if p.manifestVersion != "2.1.2.0" {
		t.Fatalf("manifestVersion = %q, want 2.1.2.0", p.manifestVersion)
	}
	if p.commit != "abc123" {
		t.Fatalf("commit = %q, want abc123", p.commit)
	}
}

func TestResolveProvenancePlaceholders(t *testing.T) {
	cases := []struct {
		name       string
		status     string
		wantCommit string
	}{
		{"empty", "", placeholderCommit},
		{"missing keys", "BUILD_TIMESTAMP 123\nSTABLE_OTHER value\n", placeholderCommit},
		{"blank values", "STABLE_GIT_TAG \nSTABLE_GIT_COMMIT \n", placeholderCommit},
		{"tag without v", "STABLE_GIT_TAG 9.9.9\nSTABLE_GIT_COMMIT deadbeef\n", "deadbeef"},
		{"short tag", "STABLE_GIT_TAG v9.9\nSTABLE_GIT_COMMIT deadbeef\n", "deadbeef"},
		{"prerelease tag", "STABLE_GIT_TAG v9.9.9-rc1\nSTABLE_GIT_COMMIT deadbeef\n", "deadbeef"},
		{"four segments", "STABLE_GIT_TAG v9.9.9.9\nSTABLE_GIT_COMMIT deadbeef\n", "deadbeef"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			p := resolveProvenance(parseStatus(tc.status))
			if p.version != placeholderVersion {
				t.Fatalf("version = %q, want %q", p.version, placeholderVersion)
			}
			if p.manifestVersion != "0.0.0.0" {
				t.Fatalf("manifestVersion = %q, want 0.0.0.0", p.manifestVersion)
			}
			if p.commit != tc.wantCommit {
				t.Fatalf("commit = %q, want %q", p.commit, tc.wantCommit)
			}
			if len(placeholderCommit) != 40 {
				t.Fatalf("placeholder commit length = %d, want 40", len(placeholderCommit))
			}
		})
	}
}

func TestParseStatusIgnoresMalformedLines(t *testing.T) {
	status := strings.Join([]string{
		"",
		"# a comment line",
		"STABLE_GIT_TAG",
		"NO_VALUE ",
		"leading key value",
		"STABLE_GIT_TAG\tv3.4.5",
		"STABLE_GIT_COMMIT 0123456789abcdef",
	}, "\n")
	values := parseStatus(status)
	if values["STABLE_GIT_COMMIT"] != "0123456789abcdef" {
		t.Fatalf("commit = %q", values["STABLE_GIT_COMMIT"])
	}
	p := resolveProvenance(values)
	if p.version != "3.4.5" {
		t.Fatalf("version = %q, want 3.4.5", p.version)
	}
}

func TestRenderAllModesAgree(t *testing.T) {
	p := resolveProvenance(parseStatus("STABLE_GIT_TAG v2.1.2\nSTABLE_GIT_COMMIT abcdef0123456789\n"))

	goOut := renderGo(p)
	cOut := renderC(p)
	rustOut := renderRust(p)
	tsOut := renderStreamDeckTS(p)

	for name, out := range map[string]string{"go": goOut, "c": cOut, "rust": rustOut, "ts": tsOut} {
		if !strings.Contains(out, "2.1.2") {
			t.Errorf("%s output missing version 2.1.2:\n%s", name, out)
		}
		if !strings.Contains(out, "abcdef0123456789") {
			t.Errorf("%s output missing commit:\n%s", name, out)
		}
		if strings.Contains(out, "unknown") {
			t.Errorf("%s output contains 'unknown':\n%s", name, out)
		}
	}

	if !strings.Contains(goOut, "package main") || !strings.Contains(goOut, `const Version = "2.1.2"`) {
		t.Errorf("Go output shape:\n%s", goOut)
	}
	if !strings.Contains(cOut, `#define BUILD_VERSION "2.1.2"`) || !strings.Contains(cOut, "#define BUILD_COMMIT \"abcdef0123456789\"") {
		t.Errorf("C output shape:\n%s", cOut)
	}
	if !strings.Contains(rustOut, `pub const VERSION: &str = "2.1.2";`) || !strings.Contains(rustOut, `pub const COMMIT: &str = "abcdef0123456789";`) {
		t.Errorf("Rust output shape:\n%s", rustOut)
	}
}

func TestRenderStreamDeckTSHasNoCommentsAndExportsConstants(t *testing.T) {
	p := resolveProvenance(parseStatus("STABLE_GIT_TAG v1.2.3\nSTABLE_GIT_COMMIT cafebabe\n"))
	out := renderStreamDeckTS(p)
	if strings.Contains(out, "//") || strings.Contains(out, "/*") {
		t.Fatalf("streamdeck-ts output contains comments:\n%s", out)
	}
	if !strings.Contains(out, `export const BUILD_VERSION: string = "1.2.3";`) {
		t.Errorf("missing BUILD_VERSION export:\n%s", out)
	}
	if !strings.Contains(out, `export const BUILD_COMMIT: string = "cafebabe";`) {
		t.Errorf("missing BUILD_COMMIT export:\n%s", out)
	}
}

func TestRenderStreamDeckManifest(t *testing.T) {
	template := `{"Version": "__VERSION__", "Name": "Strimserver"}`
	got := renderStreamDeckManifest(template, resolveProvenance(parseStatus("STABLE_GIT_TAG v1.2.3\nSTABLE_GIT_COMMIT cafebabe\n")))
	want := `{"Version": "1.2.3.0", "Name": "Strimserver"}`
	if got != want {
		t.Fatalf("manifest = %q, want %q", got, want)
	}

	placeholder := renderStreamDeckManifest(template, resolveProvenance(parseStatus("")))
	if !strings.Contains(placeholder, `"Version": "0.0.0.0"`) {
		t.Fatalf("placeholder manifest = %q", placeholder)
	}
}

func TestExecuteWritesFilesForEveryMode(t *testing.T) {
	dir := t.TempDir()
	statusPath := filepath.Join(dir, "stable-status.txt")
	if err := os.WriteFile(statusPath, []byte("STABLE_GIT_TAG v4.5.6\nSTABLE_GIT_COMMIT abc123def456\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	templatePath := filepath.Join(dir, "manifest.json.tpl")
	if err := os.WriteFile(templatePath, []byte(`"Version": "__VERSION__"`), 0o644); err != nil {
		t.Fatal(err)
	}

	cases := []struct {
		mode     string
		args     []string
		contains string
	}{
		{"go", nil, `const Version = "4.5.6"`},
		{"c", nil, `#define BUILD_VERSION "4.5.6"`},
		{"rust", nil, `pub const VERSION: &str = "4.5.6";`},
		{"streamdeck-ts", nil, `export const BUILD_VERSION: string = "4.5.6";`},
		{"streamdeck-manifest", nil, `"Version": "4.5.6.0"`},
	}
	for _, tc := range cases {
		t.Run(tc.mode, func(t *testing.T) {
			outPath := filepath.Join(dir, tc.mode+".out")
			args := []string{statusPath, tc.mode, outPath}
			if tc.mode == "streamdeck-manifest" {
				args = append(args, templatePath)
			}
			if err := execute(args); err != nil {
				t.Fatalf("execute: %v", err)
			}
			data, err := os.ReadFile(outPath)
			if err != nil {
				t.Fatal(err)
			}
			if !strings.Contains(string(data), tc.contains) {
				t.Fatalf(outputMismatch(tc.contains, string(data)))
			}
		})
	}
}

func outputMismatch(want, got string) string {
	return "output missing " + want + ": " + got
}

func TestRunReportsInvalidCLIOnStderr(t *testing.T) {
	var stderr bytes.Buffer
	if code := run([]string{"only"}, &stderr); code == 0 {
		t.Fatalf("run returned 0, want nonzero")
	}
	if !strings.Contains(stderr.String(), "build_info_writer:") {
		t.Fatalf("stderr diagnostic = %q", stderr.String())
	}
}

func TestExecuteRejectsInvalidCLI(t *testing.T) {
	dir := t.TempDir()
	statusPath := filepath.Join(dir, "status.txt")
	if err := os.WriteFile(statusPath, nil, 0o644); err != nil {
		t.Fatal(err)
	}
	outPath := filepath.Join(dir, "out")

	cases := []struct {
		name string
		args []string
	}{
		{"no args", nil},
		{"too few args", []string{statusPath, "go"}},
		{"too many args", []string{statusPath, "go", outPath, "extra"}},
		{"unknown mode", []string{statusPath, "bogus", outPath}},
		{"manifest missing template", []string{statusPath, "streamdeck-manifest", outPath}},
		{"non-manifest with template", []string{statusPath, "go", outPath, statusPath}},
		{"missing status file", []string{filepath.Join(dir, "missing"), "go", outPath}},
		{"missing template file", []string{statusPath, "streamdeck-manifest", outPath, filepath.Join(dir, "missing.tpl")}},
		{"unwritable output", []string{statusPath, "go", filepath.Join(dir, "missing-dir", "out")}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if err := execute(tc.args); err == nil {
				t.Fatalf("execute(%v) succeeded, want error", tc.args)
			}
		})
	}
}
