package main

import (
	"os"
	"path/filepath"
	"testing"
)

func TestAssembleCreatesBundleLayout(t *testing.T) {
	dir := t.TempDir()
	binary := filepath.Join(dir, "strimserver-output")
	if err := os.WriteFile(binary, []byte("binary"), 0o644); err != nil {
		t.Fatal(err)
	}
	info := filepath.Join(dir, "Info.plist")
	if err := os.WriteFile(info, []byte("plist"), 0o644); err != nil {
		t.Fatal(err)
	}
	out := filepath.Join(dir, "strimserver-output.plugin")
	if err := assemble(out, binary, info); err != nil {
		t.Fatal(err)
	}
	gotBinary := filepath.Join(out, "Contents", "MacOS", "strimserver-output")
	data, err := os.ReadFile(gotBinary)
	if err != nil {
		t.Fatal(err)
	}
	if string(data) != "binary" {
		t.Fatalf("binary content = %q, want binary", data)
	}
	infoOut, err := os.ReadFile(filepath.Join(out, "Contents", "Info.plist"))
	if err != nil {
		t.Fatal(err)
	}
	if string(infoOut) != "plist" {
		t.Fatalf("Info.plist content = %q, want plist", infoOut)
	}
	stat, err := os.Stat(gotBinary)
	if err != nil {
		t.Fatal(err)
	}
	if stat.Mode().Perm() != 0o755 {
		t.Fatalf("binary mode = %o, want 755", stat.Mode().Perm())
	}
}
