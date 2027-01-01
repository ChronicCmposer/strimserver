package main

import (
	"os"
	"path/filepath"
	"testing"
)

func resolveArchivePath(t *testing.T, value string) string {
	t.Helper()
	if filepath.IsAbs(value) {
		return value
	}
	var roots []string
	if srcDir := os.Getenv("TEST_SRCDIR"); srcDir != "" {
		if workspace := os.Getenv("TEST_WORKSPACE"); workspace != "" {
			roots = append(roots, filepath.Join(srcDir, workspace))
		}
		roots = append(roots, srcDir)
	}
	roots = append(roots, ".")
	for _, root := range roots {
		candidate := filepath.Join(root, value)
		if _, err := os.Stat(candidate); err == nil {
			return candidate
		}
	}
	t.Fatalf("cannot resolve archive %q", value)
	return ""
}

func TestBuiltMacOSArchive(t *testing.T) {
	if len(os.Args) < 2 {
		t.Fatal("missing archive path argument")
	}
	archivePath := resolveArchivePath(t, os.Args[1])
	if err := VerifyArchive(archivePath); err != nil {
		t.Fatalf("verify built archive: %v", err)
	}
	entries, err := readArchive(archivePath)
	if err != nil {
		t.Fatalf("read built archive: %v", err)
	}
	if _, ok := entries[defaultPrefix+"/strimserver-deploy"]; !ok {
		t.Fatal("missing deploy binary")
	}
	if _, ok := entries[defaultPrefix+"/strimserver-output.plugin/Contents/MacOS/strimserver-output"]; !ok {
		t.Fatal("missing OBS plugin binary")
	}
	if _, ok := entries[defaultPrefix+"/cc.cmposer.strimserver.sdPlugin/bin/plugin.js"]; !ok {
		t.Fatal("missing Stream Deck plugin.js")
	}
	for name := range entries {
		if filepath.Ext(name) == ".crt" || filepath.Ext(name) == ".key" || filepath.Ext(name) == ".pem" {
			t.Fatalf("archive unexpectedly contains secret-like file %s", name)
		}
	}
}
