package main

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func TestParseCompileCommands(t *testing.T) {
	out := strings.Join([]string{
		"/usr/bin/clang -I. -o libqemuutil.a.p/util_a.c.o -c ../src/util/a.c",
		"/usr/bin/clang -o qemu-x86_64 libqemuutil.a.p/util_a.c.o",
		"/usr/bin/clang -o libuser.a.p/common-user_safe-syscall.S.o -c ../src/common-user/safe-syscall.S",
	}, "\n")
	got, err := parseCompileCommands(out)
	if err != nil {
		t.Fatalf("parseCompileCommands: %v", err)
	}
	want := map[string]string{
		"libqemuutil.a.p/util_a.c.o":               "../src/util/a.c",
		"libuser.a.p/common-user_safe-syscall.S.o": "../src/common-user/safe-syscall.S",
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("parseCompileCommands = %v, want %v", got, want)
	}
}

func TestLibraryName(t *testing.T) {
	cases := []struct {
		object  string
		name    string
		skip    bool
		wantErr bool
	}{
		{"libqemuutil.a.p/util_a.c.o", "qemuutil", false, false},
		{"libqemu-x86_64-linux-user.a.p/linux-user_main.c.o", "target", false, false},
		{"linux-user/gen-vdso.p/gen-vdso.c.o", "", true, false},
		{"unknown/x.o", "", false, true},
	}
	for _, tc := range cases {
		name, skip, err := libraryName(tc.object)
		if (err != nil) != tc.wantErr {
			t.Fatalf("libraryName(%q) err = %v, wantErr %v", tc.object, err, tc.wantErr)
		}
		if name != tc.name || skip != tc.skip {
			t.Fatalf("libraryName(%q) = %q,%v want %q,%v", tc.object, name, skip, tc.name, tc.skip)
		}
	}
}

func TestRenderSourcesDeterministic(t *testing.T) {
	sources := map[string][]string{
		"target":   {"linux-user/main.c", "target/i386/cpu.c"},
		"qemuutil": {"util/cutils.c"},
	}
	got := string(renderSources(sources))
	want := "QEMU_SOURCES = {\n" +
		"    \"qemuutil\": [\n" +
		"        \"util/cutils.c\",\n" +
		"    ],\n" +
		"    \"target\": [\n" +
		"        \"linux-user/main.c\",\n" +
		"        \"target/i386/cpu.c\",\n" +
		"    ],\n" +
		"}\n"
	if got != want {
		t.Fatalf("renderSources =\n%s\nwant\n%s", got, want)
	}
}

func TestRenderOverlaysAndWrite(t *testing.T) {
	generated := map[string]string{
		"config-host.h": "config-host.h",
		"qapi/types.h":  "qapi/types.h",
		"trace/trace.c": "trace/trace.c",
	}
	overlays := string(renderOverlays(generated))
	for _, needle := range []string{
		`"config-host.h": "//third_party/qemu:gen/config-host.h"`,
		`"qapi/types.h": "//third_party/qemu:gen/qapi/types.h"`,
		`"sources.bzl": "//third_party/qemu:sources.bzl"`,
	} {
		if !strings.Contains(overlays, needle) {
			t.Errorf("overlays missing %s:\n%s", needle, overlays)
		}
	}
	dir := t.TempDir()
	files := map[string][]byte{
		"gen/config-host.h": []byte("host"),
		"overlays.bzl":      []byte(overlays),
		"sources.bzl":       []byte("QEMU_SOURCES = {}\n"),
	}
	if err := writeOutput(dir, files); err != nil {
		t.Fatalf("writeOutput: %v", err)
	}
	if err := checkOutput(dir, files); err != nil {
		t.Fatalf("checkOutput: %v", err)
	}
	got, err := os.ReadFile(filepath.Join(dir, "gen", "config-host.h"))
	if err != nil || string(got) != "host" {
		t.Fatalf("written config-host.h = %q, %v", got, err)
	}
}
