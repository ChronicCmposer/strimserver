package pins

import (
	"encoding/json"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"
)

type debianArchSpec struct {
	URL    string `json:"url"`
	SHA256 string `json:"sha256"`
}

type debianPackageSpec struct {
	Version string          `json:"version"`
	AMD64   debianArchSpec `json:"amd64"`
	ARM64   debianArchSpec `json:"arm64"`
}

type debianPinDoc struct {
	Name     string                       `json:"name"`
	Version  string                       `json:"version"`
	Snapshot string                       `json:"snapshot"`
	Upstream string                       `json:"upstream"`
	Packages map[string]debianPackageSpec `json:"packages"`
}

var debianExpectedPackages = []string{
	"binutils-x86-64-linux-gnu",
	"busybox-static",
	"coreutils",
	"dash",
	"libatomic1",
	"libbinutils",
	"libc6",
	"libfdk-aac2t64",
	"libgcc-s1",
	"libsframe1",
	"libstdc++6",
	"libzstd1",
	"zlib1g",
}

func TestDebianDonorPins(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}

	raw, err := os.ReadFile(filepath.Join(root, "third_party", "debian", "pin.json"))
	if err != nil {
		t.Fatalf("read pin.json: %v", err)
	}
	var doc debianPinDoc
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatalf("parse pin.json: %v", err)
	}
	if doc.Name != "debian-donors" {
		t.Errorf("name = %q, want debian-donors", doc.Name)
	}
	if doc.Snapshot != "20261104T000000Z" || doc.Version != doc.Snapshot {
		t.Errorf("version/snapshot = %q/%q, want 20261104T000000Z", doc.Version, doc.Snapshot)
	}
	if want := "https://snapshot.debian.org/archive/debian/" + doc.Snapshot; doc.Upstream != want {
		t.Errorf("upstream = %q, want %q", doc.Upstream, want)
	}

	var gotPackages []string
	for name := range doc.Packages {
		gotPackages = append(gotPackages, name)
	}
	sort.Strings(gotPackages)
	if strings.Join(gotPackages, ",") != strings.Join(debianExpectedPackages, ",") {
		t.Errorf("packages = %v, want %v", gotPackages, debianExpectedPackages)
	}

	for name, pkg := range doc.Packages {
		if pkg.Version == "" {
			t.Errorf("%s: missing version", name)
		}
		for arch, spec := range map[string]debianArchSpec{"amd64": pkg.AMD64, "arm64": pkg.ARM64} {
			prefix := "https://snapshot.debian.org/archive/debian/" + doc.Snapshot + "/"
			if !strings.HasPrefix(spec.URL, prefix) {
				t.Errorf("%s/%s: url %q is not under snapshot %s", name, arch, spec.URL, doc.Snapshot)
			}
			wantBase := name + "_" + pkg.Version + "_" + arch + ".deb"
			if filepath.Base(spec.URL) != wantBase {
				t.Errorf("%s/%s: url basename = %q, want %q", name, arch, filepath.Base(spec.URL), wantBase)
			}
			if len(spec.SHA256) != 64 || strings.Trim(spec.SHA256, "0123456789abcdef") != "" {
				t.Errorf("%s/%s: sha256 %q is not 64 lowercase hex digits", name, arch, spec.SHA256)
			}
		}
	}

	module, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	moduleText := string(module)
	for _, needle := range []string{
		`use_repo_rule("//third_party/debian:debian_donors.bzl", "debian_donors")`,
		`debian_donors(name = "debian_donors")`,
	} {
		if !strings.Contains(moduleText, needle) {
			t.Errorf("MODULE.bazel is missing %q", needle)
		}
	}
	if strings.Contains(moduleText, "rules_distroless") {
		t.Error("MODULE.bazel still references rules_distroless")
	}

	for _, rel := range []string{
		"core/BUILD.bazel",
		"core/controller/BUILD.bazel",
		"core/controller/c/BUILD.bazel",
		"core/v2/BUILD.bazel",
		"tools/bazel/deb_file.bzl",
	} {
		data, err := os.ReadFile(filepath.Join(root, filepath.FromSlash(rel)))
		if err != nil {
			t.Errorf("read %s: %v", rel, err)
			continue
		}
		if strings.Contains(string(data), "@trixie") {
			t.Errorf("%s still references @trixie", rel)
		}
	}

	for _, rel := range []string{
		"third_party/debian/debian_donors.bzl",
		"tools/bazel/deb_extract.bzl",
		"tools/bazel/deb_file.bzl",
		"tools/bazel/amd64_sysroot.bzl",
		"tools/bazel/tarball_strip_symlinks.bzl",
	} {
		data, err := os.ReadFile(filepath.Join(root, filepath.FromSlash(rel)))
		if err != nil {
			t.Errorf("read %s: %v", rel, err)
			continue
		}
		if strings.Contains(string(data), "ctx.execute") {
			t.Errorf("%s uses host command execution via ctx.execute", rel)
		}
	}
}
