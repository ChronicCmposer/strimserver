package pins

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// thisNpmBinaryPin is one platform-specific native binary package recorded
// under an npm package's pin.json `binaries` map.
type thisNpmBinaryPin struct {
	Package  string `json:"package"`
	Version  string `json:"version"`
	Upstream string `json:"upstream"`
	Sha256   string `json:"sha256"`
}

// thisNpmPin mirrors third_party/<package>/pin.json for the vendored npm
// packages (esbuild and @opencode/plugin).
type thisNpmPin struct {
	Name        string                      `json:"name"`
	Version     string                      `json:"version"`
	Upstream    string                      `json:"upstream"`
	Sha256      string                      `json:"sha256"`
	License     string                      `json:"license"`
	StripPrefix string                      `json:"strip_prefix"`
	Binaries    map[string]thisNpmBinaryPin `json:"binaries"`
}

func thisReadNpmPin(t *testing.T, root, rel string) thisNpmPin {
	t.Helper()
	path := filepath.Join(root, filepath.FromSlash(rel))
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", rel, err)
	}
	var pin thisNpmPin
	if err := json.Unmarshal(data, &pin); err != nil {
		t.Fatalf("parse %s: %v", rel, err)
	}
	if pin.Name == "" || pin.Version == "" || pin.Upstream == "" {
		t.Fatalf("%s is missing name/version/upstream: %+v", rel, pin)
	}
	if !isLowerHex64(pin.Sha256) {
		t.Errorf("%s sha256 = %q, want 64 lowercase hex digits", rel, pin.Sha256)
	}
	if !strings.HasPrefix(pin.Upstream, "https://registry.npmjs.org/") {
		t.Errorf("%s upstream = %q, want an npm registry archive URL", rel, pin.Upstream)
	}
	if pin.StripPrefix != "package" {
		t.Errorf("%s strip_prefix = %q, want package", rel, pin.StripPrefix)
	}
	if pin.License != "MIT" {
		t.Errorf("%s license = %q, want MIT", rel, pin.License)
	}
	return pin
}

// TestThirdPartyNpmPins is the offline drift guard for the JavaScript
// third_party dependencies. esbuild's main package and its two Linux native
// binary packages come from one pin.json via the esbuild module extension;
// @opencode/plugin is a pinned http_archive whose fields must agree with its
// pin.json. No version, URL or sha256 may be duplicated for esbuild outside
// pin.json.
func TestThirdPartyNpmPins(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	moduleData, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	module := string(moduleData)

	t.Run("esbuild", func(t *testing.T) {
		const rel = "third_party/esbuild/pin.json"
		pin := thisReadNpmPin(t, root, rel)
		if pin.Name != "esbuild" {
			t.Errorf("%s name = %q, want esbuild", rel, pin.Name)
		}
		if len(pin.Binaries) != 2 {
			t.Fatalf("%s binaries = %d, want 2 (linux-arm64, linux-x64)", rel, len(pin.Binaries))
		}
		for _, platform := range []string{"linux-arm64", "linux-x64"} {
			bin, ok := pin.Binaries[platform]
			if !ok {
				t.Errorf("%s is missing binaries[%q]", rel, platform)
				continue
			}
			if bin.Package != "@esbuild/"+platform {
				t.Errorf("%s binaries[%q].package = %q, want @esbuild/%s", rel, platform, bin.Package, platform)
			}
			if bin.Version != pin.Version {
				t.Errorf("%s binaries[%q].version = %q, want %q", rel, platform, bin.Version, pin.Version)
			}
			if !strings.HasPrefix(bin.Upstream, "https://registry.npmjs.org/") {
				t.Errorf("%s binaries[%q].upstream = %q, want an npm registry archive URL", rel, platform, bin.Upstream)
			}
			if !isLowerHex64(bin.Sha256) {
				t.Errorf("%s binaries[%q].sha256 = %q, want 64 lowercase hex digits", rel, platform, bin.Sha256)
			}
		}

		// MODULE.bazel names the extension repos/tags only; all pins live in
		// pin.json (no upstream URL, sha256 or version duplicated here).
		for _, want := range []string{
			`esbuild = use_extension("//third_party/esbuild:esbuild.bzl", "esbuild")`,
			`esbuild.package(name = "esbuild")`,
			`esbuild.binary(name = "esbuild_linux_arm64", platform = "linux-arm64")`,
			`esbuild.binary(name = "esbuild_linux_x64", platform = "linux-x64")`,
			`use_repo(esbuild, "esbuild", "esbuild_linux_arm64", "esbuild_linux_x64")`,
		} {
			if !strings.Contains(module, want) {
				t.Errorf("MODULE.bazel is missing esbuild wiring %q", want)
			}
		}
		for _, forbidden := range []string{
			pin.Version,
			pin.Upstream,
			pin.Sha256,
			pin.Binaries["linux-arm64"].Upstream,
			pin.Binaries["linux-arm64"].Sha256,
			pin.Binaries["linux-x64"].Upstream,
			pin.Binaries["linux-x64"].Sha256,
		} {
			if strings.Contains(module, forbidden) {
				t.Errorf("MODULE.bazel repeats esbuild pin value %q; it belongs in %s", forbidden, rel)
			}
		}
		for _, want := range []string{
			"third_party/esbuild/BUILD.esbuild",
			"third_party/esbuild/BUILD.esbuild_binary",
		} {
			if _, err := os.Stat(filepath.Join(root, filepath.FromSlash(want))); err != nil {
				t.Errorf("missing esbuild overlay %s: %v", want, err)
			}
		}
	})

	t.Run("opencode-plugin-sdk", func(t *testing.T) {
		const rel = "third_party/opencode-plugin-sdk/pin.json"
		pin := thisReadNpmPin(t, root, rel)
		if pin.Name != "@opencode/plugin" {
			t.Errorf("%s name = %q, want @opencode/plugin", rel, pin.Name)
		}

		block, err := thisFindRuleBlock(module, "http_archive", "opencode_plugin_sdk")
		if err != nil {
			t.Fatalf("%v", err)
		}
		for attr, want := range map[string]string{
			"url":          pin.Upstream,
			"sha256":       pin.Sha256,
			"strip_prefix": pin.StripPrefix,
			"build_file":   "//third_party/opencode-plugin-sdk:BUILD.opencode_plugin_sdk",
		} {
			got, ok := thisArchiveAttr(block, attr)
			if !ok {
				t.Fatalf("http_archive(opencode_plugin_sdk): missing %s attribute", attr)
			}
			if got != want {
				t.Errorf("http_archive(opencode_plugin_sdk) %s = %q, want %q", attr, got, want)
			}
		}
		for _, want := range []string{
			"third_party/opencode-plugin-sdk/BUILD.opencode_plugin_sdk",
			"third_party/opencode-plugin-sdk/LICENSE",
		} {
			if _, err := os.Stat(filepath.Join(root, filepath.FromSlash(want))); err != nil {
				t.Errorf("missing opencode-plugin-sdk file %s: %v", want, err)
			}
		}
	})
}
