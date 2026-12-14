package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// writeFile creates a file (and any parents) under dir and returns its path.
func writeFile(t *testing.T, dir, rel, content string) string {
	t.Helper()
	p := filepath.Join(dir, rel)
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
		t.Fatalf("write %s: %v", p, err)
	}
	return p
}

func TestRun(t *testing.T) {
	tests := []struct {
		name string
		// setup populates root and returns the manifest path.
		setup     func(t *testing.T, root string) string
		wantCode  int
		wantOut   []string
		wantErr   []string
		notInOut  []string
		notInErr  []string
	}{
		{
			name: "all clean",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "0\n")
				writeFile(t, root, "l/a.log", "")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 0,
			wantOut:  []string{"checked 1 files, 0 violations"},
			notInOut: []string{"comments are not allowed"},
		},
		{
			name: "one comment",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "1\n")
				writeFile(t, root, "l/a.log", "a.rs:1:1: comments are not allowed\n")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 1,
			wantOut:  []string{"a.rs:1:1: comments are not allowed", "checked 1 files, 1 violations"},
		},
		{
			name: "one read error",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "2\n")
				writeFile(t, root, "l/a.log", "invalid utf-8\n")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 1,
			wantOut:  []string{"invalid utf-8", "checked 1 files, 1 violations"},
		},
		{
			name: "mixed",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/clean.verdict", "0\n")
				writeFile(t, root, "l/clean.log", "")
				writeFile(t, root, "v/comment.verdict", "1\n")
				writeFile(t, root, "l/comment.log", "c.rs:2:3: comments are not allowed\n")
				writeFile(t, root, "v/err.verdict", "2\n")
				writeFile(t, root, "l/err.log", "boom\n")
				return writeFile(t, root, "manifest",
					"v/clean.verdict\tl/clean.log\n"+
						"v/comment.verdict\tl/comment.log\n"+
						"v/err.verdict\tl/err.log\n")
			},
			wantCode: 1,
			wantOut:  []string{"c.rs:2:3: comments are not allowed", "boom", "checked 3 files, 2 violations"},
			notInOut: []string{"clean.log"},
		},
		{
			name: "missing manifest",
			setup: func(t *testing.T, root string) string {
				return filepath.Join(root, "does-not-exist")
			},
			wantCode: 2,
			wantErr:  []string{"cannot read manifest"},
		},
		{
			name: "malformed manifest line",
			setup: func(t *testing.T, root string) string {
				return writeFile(t, root, "manifest", "only-one-column\n")
			},
			wantCode: 2,
			wantErr:  []string{"malformed manifest line"},
		},
		{
			name: "missing verdict file",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "l/a.log", "")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 2,
			wantErr:  []string{"cannot read verdict"},
		},
		{
			name: "missing log for failure verdict",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "1\n")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 2,
			wantErr:  []string{"cannot read log"},
		},
		{
			name: "unknown verdict value",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "7\n")
				writeFile(t, root, "l/a.log", "")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 2,
			wantErr:  []string{"unknown verdict"},
		},
		{
			name: "whitespace padded verdict",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "  1 \n")
				writeFile(t, root, "l/a.log", "a.rs:1:1: comments are not allowed\n")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 1,
			wantOut:  []string{"comments are not allowed"},
		},
		{
			name: "empty verdict file",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "\n")
				writeFile(t, root, "l/a.log", "")
				return writeFile(t, root, "manifest", "v/a.verdict\tl/a.log\n")
			},
			wantCode: 2,
			wantErr:  []string{"unknown verdict"},
		},
		{
			name: "blank manifest lines ignored",
			setup: func(t *testing.T, root string) string {
				writeFile(t, root, "v/a.verdict", "0\n")
				writeFile(t, root, "l/a.log", "")
				return writeFile(t, root, "manifest", "\n v/a.verdict\tl/a.log \n\n")
			},
			wantCode: 0,
			wantOut:  []string{"checked 1 files, 0 violations"},
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			root := t.TempDir()
			manifestPath := tc.setup(t, root)
			var out, errBuf bytes.Buffer
			got := run(manifestPath, root, &out, &errBuf)
			if got != tc.wantCode {
				t.Fatalf("exit = %d, want %d (stdout=%q stderr=%q)", got, tc.wantCode, out.String(), errBuf.String())
			}
			for _, s := range tc.wantOut {
				if !strings.Contains(out.String(), s) {
					t.Errorf("stdout %q does not contain %q", out.String(), s)
				}
			}
			for _, s := range tc.wantErr {
				if !strings.Contains(errBuf.String(), s) {
					t.Errorf("stderr %q does not contain %q", errBuf.String(), s)
				}
			}
			for _, s := range tc.notInOut {
				if strings.Contains(out.String(), s) {
					t.Errorf("stdout %q unexpectedly contains %q", out.String(), s)
				}
			}
			for _, s := range tc.notInErr {
				if strings.Contains(errBuf.String(), s) {
					t.Errorf("stderr %q unexpectedly contains %q", errBuf.String(), s)
				}
			}
		})
	}
}
