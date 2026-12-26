package main

import (
	"os"
	"path/filepath"
	"testing"
)

func resolveInput(t *testing.T, value string) string {
	t.Helper()
	if filepath.IsAbs(value) {
		return value
	}
	roots := []string{}
	if srcDir := os.Getenv("TEST_SRCDIR"); srcDir != "" {
		if workspace := os.Getenv("TEST_WORKSPACE"); workspace != "" {
			roots = append(roots, filepath.Join(srcDir, workspace))
		}
		roots = append(roots, srcDir)
	}
	roots = append(roots, ".")
	if cwd, err := os.Getwd(); err == nil {
		roots = append(roots, cwd)
	}
	for _, root := range roots {
		candidate := filepath.Join(root, value)
		if _, err := os.Stat(candidate); err == nil {
			return candidate
		}
	}
	t.Fatalf("cannot resolve test input %q", value)
	return ""
}
