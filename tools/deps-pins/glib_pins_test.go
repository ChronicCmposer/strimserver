package pins

import (
	"encoding/json"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"
)

type glibPackageSpec struct {
	Version string `json:"version"`
	URL     string `json:"url"`
	SHA256  string `json:"sha256"`
}

type glibPinDoc struct {
	Name     string                     `json:"name"`
	Version  string                     `json:"version"`
	Snapshot string                     `json:"snapshot"`
	Upstream string                     `json:"upstream"`
	Arch     string                     `json:"arch"`
	Packages map[string]glibPackageSpec `json:"packages"`
}

var glibExpectedPackages = map[string]string{
	"libgio-2.0-dev":           "2.84.4-3~deb13u5",
	"libpcre2-dev":             "10.46-1~deb13u2",
	"libsysprof-capture-4-dev": "48.0-2",
}

func TestGlibPins(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}

	raw, err := os.ReadFile(filepath.Join(root, "third_party", "glib", "pin.json"))
	if err != nil {
		t.Fatalf("read pin.json: %v", err)
	}
	var doc glibPinDoc
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatalf("parse pin.json: %v", err)
	}
	if doc.Name != "glib" {
		t.Errorf("name = %q, want glib", doc.Name)
	}
	if doc.Version != "2.84.4-3~deb13u5" {
		t.Errorf("version = %q, want 2.84.4-3~deb13u5", doc.Version)
	}
	if doc.Snapshot != "20261104T000000Z" {
		t.Errorf("snapshot = %q, want 20261104T000000Z", doc.Snapshot)
	}
	if want := "https://snapshot.debian.org/archive/debian/" + doc.Snapshot; doc.Upstream != want {
		t.Errorf("upstream = %q, want %q", doc.Upstream, want)
	}
	if doc.Arch != "arm64" {
		t.Errorf("arch = %q, want arm64", doc.Arch)
	}

	var gotNames []string
	for name := range doc.Packages {
		gotNames = append(gotNames, name)
	}
	sort.Strings(gotNames)
	var wantNames []string
	for name := range glibExpectedPackages {
		wantNames = append(wantNames, name)
	}
	sort.Strings(wantNames)
	if strings.Join(gotNames, ",") != strings.Join(wantNames, ",") {
		t.Errorf("packages = %v, want %v", gotNames, wantNames)
	}

	for name, spec := range doc.Packages {
		wantVersion, ok := glibExpectedPackages[name]
		if !ok {
			t.Errorf("%s: unexpected package", name)
			continue
		}
		if spec.Version != wantVersion {
			t.Errorf("%s: version = %q, want %q", name, spec.Version, wantVersion)
		}
		prefix := "https://snapshot.debian.org/archive/debian/" + doc.Snapshot + "/"
		if !strings.HasPrefix(spec.URL, prefix) {
			t.Errorf("%s: url %q is not under snapshot %s", name, spec.URL, doc.Snapshot)
		}
		wantBase := name + "_" + spec.Version + "_arm64.deb"
		if filepath.Base(spec.URL) != wantBase {
			t.Errorf("%s: url basename = %q, want %q", name, filepath.Base(spec.URL), wantBase)
		}
		if len(spec.SHA256) != 64 || strings.Trim(spec.SHA256, "0123456789abcdef") != "" {
			t.Errorf("%s: sha256 %q is not 64 lowercase hex digits", name, spec.SHA256)
		}
	}

	module, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	moduleText := string(module)
	for _, needle := range []string{
		`use_repo_rule("//third_party/glib:glib.bzl", "glib")`,
		`glib(name = "glib_arm64")`,
	} {
		if !strings.Contains(moduleText, needle) {
			t.Errorf("MODULE.bazel is missing %q", needle)
		}
	}

	rule, err := os.ReadFile(filepath.Join(root, "third_party", "glib", "glib.bzl"))
	if err != nil {
		t.Fatalf("read glib.bzl: %v", err)
	}
	ruleText := string(rule)
	if strings.Contains(ruleText, "ctx.execute") {
		t.Error("glib.bzl uses host command execution via ctx.execute")
	}
	for _, forbidden := range []string{"pkg-config", "pkg_config", "/usr/bin/", "/usr/include/"} {
		if strings.Contains(ruleText, forbidden) {
			t.Errorf("glib.bzl references forbidden host probe %q", forbidden)
		}
	}
	for _, needle := range []string{
		"libglib-2.0.a",
		"libpcre2-8.a",
		"libsysprof-capture-4.a",
		"GLIB_STATIC_COMPILATION",
		`"-latomic"`,
		`"-lm"`,
		`"-pthread"`,
	} {
		if !strings.Contains(ruleText, needle) {
			t.Errorf("glib.bzl is missing %q", needle)
		}
	}

	build, err := os.ReadFile(filepath.Join(root, "third_party", "glib", "BUILD.bazel"))
	if err != nil {
		t.Fatalf("read third_party/glib/BUILD.bazel: %v", err)
	}
	buildText := string(build)
	for _, needle := range []string{
		`actual = "@glib_arm64//:glib"`,
		`name = "glib_smoke"`,
		`name = "glib_smoke_test"`,
		`"//tools/bazel:arm64_sysroot"`,
	} {
		if !strings.Contains(buildText, needle) {
			t.Errorf("third_party/glib/BUILD.bazel is missing %q", needle)
		}
	}
	if !strings.Contains(ruleText, `"@platforms//cpu:aarch64"`) {
		t.Error("glib.bzl generated targets are not restricted to aarch64")
	}
}
