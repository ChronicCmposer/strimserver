package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestMakeTbdEmitsArm64TargetsAndSymbols(t *testing.T) {
	data := makeTbd([]string{"_foo", "_bar"}, "/usr/lib/libfoo.dylib", "1.2.3", "1.0.0")
	for _, expected := range []string{
		"targets: [ arm64-macos ]",
		"install-name: '/usr/lib/libfoo.dylib'",
		"current-version: 1.2.3",
		"compatibility-version: 1.0.0",
		"symbols: [ '_foo', '_bar' ]",
	} {
		if !strings.Contains(data, expected) {
			t.Fatalf("expected %q in output:\n%s", expected, data)
		}
	}
}

func TestReadExportsReadsMetadataAndSymbols(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "lib.example.exports")
	content := "# install-name: /usr/lib/libexample.dylib\n# current-version: 2.0.0\n# compatibility-version: 1.0.0\n_one\n_two\n"
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
	symbols, meta, err := readExports(path)
	if err != nil {
		t.Fatal(err)
	}
	if meta["cur"] != "2.0.0" || meta["compat"] != "1.0.0" {
		t.Fatalf("unexpected metadata: %v", meta)
	}
	if len(symbols) != 2 || symbols[0] != "_one" || symbols[1] != "_two" {
		t.Fatalf("unexpected symbols: %v", symbols)
	}
}

func TestReadExportsDefaultsVersions(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "empty.exports")
	if err := os.WriteFile(path, []byte("_only\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	_, meta, err := readExports(path)
	if err != nil {
		t.Fatal(err)
	}
	if meta["cur"] != "1.0.0" || meta["compat"] != "1.0.0" {
		t.Fatalf("unexpected default versions: %v", meta)
	}
}
