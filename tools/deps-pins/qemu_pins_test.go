package pins

import (
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

type qemuPinDoc struct {
	Name        string  `json:"name"`
	Version     string  `json:"version"`
	Upstream    string  `json:"upstream"`
	SHA256      string  `json:"sha256"`
	StripPrefix string  `json:"strip_prefix"`
	OwnerRepo   *string `json:"owner_repo"`
}

var qemuPatchNames = []string{
	"0001-linux-user-have-execve-call-qemu-via-proc-self-exe-t.patch",
	"0002-linux-user-lookup-user-program-in-PATH.patch",
	"0003-linux-user-path-in-execve-should-be-relative-to-work.patch",
	"0004-linux-user-support-loading-scripts-with-shebang.patch",
	"0005-set-script-path-as-argv0-in-shebang-handler.patch",
	"0006-linux-user-use-GLib-to-remember-the-program-name.patch",
	"0007-fix-execvp-PATH-handling.patch",
}

func TestQemuPins(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	raw, err := os.ReadFile(filepath.Join(root, "third_party", "qemu", "pin.json"))
	if err != nil {
		t.Fatalf("read pin.json: %v", err)
	}
	var doc qemuPinDoc
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatalf("parse pin.json: %v", err)
	}
	if doc.Name != "qemu" {
		t.Errorf("name = %q, want qemu", doc.Name)
	}
	if doc.Version != "11.0.4" {
		t.Errorf("version = %q, want 11.0.4", doc.Version)
	}
	if doc.Upstream != "https://download.qemu.org/qemu-11.0.4.tar.xz" {
		t.Errorf("upstream = %q, want download.qemu.org archive", doc.Upstream)
	}
	if doc.SHA256 != "b099a10abe4a98ac1a53a4f52cb2367651ad9fcd1c0531beb14921f1524ca9ae" {
		t.Errorf("sha256 = %q, want pinned 11.0.4 hash", doc.SHA256)
	}
	if doc.StripPrefix != "qemu-11.0.4" {
		t.Errorf("strip_prefix = %q, want qemu-11.0.4", doc.StripPrefix)
	}
	if len(doc.SHA256) != 64 || strings.Trim(doc.SHA256, "0123456789abcdef") != "" {
		t.Errorf("sha256 %q is not 64 lowercase hex digits", doc.SHA256)
	}

	module, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	moduleText := string(module)
	for _, needle := range []string{
		`qemu_archive = use_repo_rule("//third_party/qemu:qemu.bzl", "qemu_archive")`,
		`name = "qemu"`,
		`build_file = "//third_party/qemu:BUILD.qemu"`,
		`patch_strip = 1`,
	} {
		if !strings.Contains(moduleText, needle) {
			t.Errorf("MODULE.bazel is missing %q", needle)
		}
	}
	for _, forbidden := range []string{"qemu_x86_64_patched", "tools/bazel/qemu_x86_64.bzl"} {
		if strings.Contains(moduleText, forbidden) {
			t.Errorf("MODULE.bazel still references retired fetch-time qemu rule %q", forbidden)
		}
	}
	if _, err := os.Stat(filepath.Join(root, "tools", "bazel", "qemu_x86_64.bzl")); !os.IsNotExist(err) {
		t.Errorf("retired tools/bazel/qemu_x86_64.bzl still exists (stat err: %v)", err)
	}
	for _, rel := range []string{"core/BUILD.bazel", "core/controller/c/BUILD.bazel"} {
		data, err := os.ReadFile(filepath.Join(root, filepath.FromSlash(rel)))
		if err != nil {
			t.Fatalf("read %s: %v", rel, err)
		}
		text := string(data)
		if !strings.Contains(text, `"//third_party/qemu:qemu-x86-64"`) {
			t.Errorf("%s does not point at //third_party/qemu:qemu-x86-64", rel)
		}
		if strings.Contains(text, "@qemu_x86_64_patched") {
			t.Errorf("%s still references retired @qemu_x86_64_patched", rel)
		}
	}
	for _, patch := range qemuPatchNames {
		label := "//third_party/qemu:patches/" + patch
		if !strings.Contains(moduleText, label) {
			t.Errorf("MODULE.bazel is missing patch %q", label)
		}
		p := filepath.Join(root, "third_party", "qemu", "patches", patch)
		data, err := os.ReadFile(p)
		if err != nil {
			t.Fatalf("read %s: %v", patch, err)
		}
		text := string(data)
		if !strings.HasPrefix(text, "diff --git a/") {
			t.Errorf("%s is not a git unified diff", patch)
		}
		if strings.Contains(text, "\nFrom: ") || strings.Contains(text, "\nSubject: ") {
			t.Errorf("%s still carries mail headers", patch)
		}
		if !strings.Contains(text, "\n--- a/") || !strings.Contains(text, "\n+++ b/") {
			t.Errorf("%s is missing unified diff file headers", patch)
		}
	}

	rule, err := os.ReadFile(filepath.Join(root, "third_party", "qemu", "qemu.bzl"))
	if err != nil {
		t.Fatalf("read qemu.bzl: %v", err)
	}
	ruleText := string(rule)
	if strings.Contains(ruleText, "ctx.execute") {
		t.Error("qemu.bzl uses host command execution via ctx.execute")
	}
	for _, forbidden := range []string{"pkg-config", "pkg_config", "/usr/bin/", "/usr/include/", "curl", "tar -"} {
		if strings.Contains(ruleText, forbidden) {
			t.Errorf("qemu.bzl references forbidden host tool %q", forbidden)
		}
	}
	for _, needle := range []string{
		"ctx.download_and_extract(",
		"ctx.patch(",
		"QEMU_OVERLAYS.items()",
		"ctx.file(",
		"ctx.read(",
		`"build_file": attr.label`,
		`"patches": attr.label_list`,
		`"patch_strip": attr.int`,
	} {
		if !strings.Contains(ruleText, needle) {
			t.Errorf("qemu.bzl is missing %q", needle)
		}
	}

	overlays, err := os.ReadFile(filepath.Join(root, "third_party", "qemu", "overlays.bzl"))
	if err != nil {
		t.Fatalf("read overlays.bzl: %v", err)
	}
	overlayText := string(overlays)
	for _, dest := range []string{
		"config-host.h",
		"config-poison.h",
		"qemu-version.h",
		"x86_64-linux-user-config-target.h",
		"decode-insns.c.inc",
		"syscall_64_nr.h",
		"vdso.c.inc",
		"gdbstub/gdbstub-xml.c",
		"qapi/qapi-types.h",
		"qapi/qapi-types.c",
		"trace/trace-root.h",
		"trace/trace-root.c",
		"sources.bzl",
	} {
		needle := `"` + dest + `": `
		if !strings.Contains(overlayText, needle) {
			t.Errorf("overlays.bzl is missing %q", dest)
		}
	}
	labelRE := regexp.MustCompile(`"([^"]+)": "//third_party/qemu:([^"]+)"`)
	for _, m := range labelRE.FindAllStringSubmatch(overlayText, -1) {
		dest, rel := m[1], m[2]
		p := filepath.Join(root, "third_party", "qemu", filepath.FromSlash(rel))
		if _, err := os.Stat(p); err != nil {
			t.Errorf("overlay %q -> %q points at missing file: %v", dest, rel, err)
		}
	}

	sources, err := os.ReadFile(filepath.Join(root, "third_party", "qemu", "sources.bzl"))
	if err != nil {
		t.Fatalf("read sources.bzl: %v", err)
	}
	sourceText := string(sources)
	for _, key := range []string{`"common":`, `"event_loop":`, `"hwcore":`, `"qemuutil":`, `"qom":`, `"target":`, `"user":`} {
		if !strings.Contains(sourceText, key) {
			t.Errorf("sources.bzl is missing library group %q", key)
		}
	}
	for _, src := range []string{
		"linux-user/syscall.c",
		"linux-user/linuxload.c",
		"target/i386/tcg/translate.c",
		"qapi/qapi-types.c",
		"trace/trace-root.c",
		"gdbstub/gdbstub-xml.c",
	} {
		if !strings.Contains(sourceText, `"`+src+`"`) {
			t.Errorf("sources.bzl is missing %q", src)
		}
		if strings.HasPrefix(src, "qapi/") || strings.HasPrefix(src, "trace/") || src == "gdbstub/gdbstub-xml.c" {
			p := filepath.Join(root, "third_party", "qemu", "gen", filepath.FromSlash(src))
			if _, err := os.Stat(p); err != nil {
				t.Errorf("generated source %q is missing under gen/: %v", src, err)
			}
		}
	}

	build, err := os.ReadFile(filepath.Join(root, "third_party", "qemu", "BUILD.qemu"))
	if err != nil {
		t.Fatalf("read BUILD.qemu: %v", err)
	}
	buildText := string(build)
	for _, forbidden := range []string{"genrule(", "ctx.execute", "pkg-config", "/usr/bin/", "/usr/include/", "meson", "ninja"} {
		if strings.Contains(buildText, forbidden) {
			t.Errorf("BUILD.qemu references forbidden host tool %q", forbidden)
		}
	}
	for _, needle := range []string{
		`name = "qemu-x86-64"`,
		`linkopts = ["-static"]`,
		`linkstatic = True`,
		`"@//third_party/glib:glib"`,
		`"@//tools/bazel:arm64_sysroot"`,
		`"@llvm//constraints/libc:gnu.2.41"`,
		`load(":sources.bzl", "QEMU_SOURCES")`,
	} {
		if !strings.Contains(buildText, needle) {
			t.Errorf("BUILD.qemu is missing %q", needle)
		}
	}

	mainBuild, err := os.ReadFile(filepath.Join(root, "third_party", "qemu", "BUILD.bazel"))
	if err != nil {
		t.Fatalf("read third_party/qemu/BUILD.bazel: %v", err)
	}
	mainBuildText := string(mainBuild)
	for _, needle := range []string{
		`target = "@qemu//:qemu-x86-64"`,
		`name = "qemu-x86-64"`,
		`name = "qemu_smoke_test"`,
		`:guest-fixture`,
		`:qemu-x86-64`,
	} {
		if !strings.Contains(mainBuildText, needle) {
			t.Errorf("third_party/qemu/BUILD.bazel is missing %q", needle)
		}
	}
	for _, rel := range []string{"guest-fixture", "guest-fixture.S", "qemu_smoke_test.go", "NOTICE", "README.md"} {
		if _, err := os.Stat(filepath.Join(root, "third_party", "qemu", rel)); err != nil {
			t.Errorf("third_party/qemu/%s is missing: %v", rel, err)
		}
	}
}
