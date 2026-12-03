package pins

import (
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// rustCratePin mirrors one entry of third_party/rust/pins.json.
type rustCratePin struct {
	Name        string            `json:"name"`
	Crate       string            `json:"crate"`
	Version     string            `json:"version"`
	URL         string            `json:"url"`
	Sha256      string            `json:"sha256"`
	StripPrefix string            `json:"strip_prefix"`
	License     string            `json:"license"`
	Dir         string            `json:"dir"`
	BuildFile   string            `json:"build_file"`
	Build       string            `json:"build_content"`
	Patches     []string          `json:"patches"`
	Overlays    map[string]string `json:"overlays"`
	MaxMajor    int               `json:"max_major"`
}

type rustCrateManifest struct {
	Schema string         `json:"schema"`
	Crates []rustCratePin `json:"crates"`
}

// rustSourceArtifacts are the upstream source/build artefacts that must never
// be committed under a Rust crate directory. Overlays and patches are our own
// metadata and are allowed.
var rustSourceArtifacts = []string{
	"src",
	"benches",
	"examples",
	"tests",
	"test",
	"build.rs",
	"Cargo.toml",
	"Cargo.toml.orig",
	"Cargo.lock",
	".cargo_vcs_info.json",
	"MODULE.snippet",
}

func loadRustCrateManifest(t *testing.T, root string) rustCrateManifest {
	t.Helper()
	path := filepath.Join(root, "third_party", "rust", "pins.json")
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	var manifest rustCrateManifest
	if err := json.Unmarshal(data, &manifest); err != nil {
		t.Fatalf("parse %s: %v", path, err)
	}
	return manifest
}

// TestRustCrateManifestIsComplete validates the single-source manifest itself:
// unique names, every pin field present, and every referenced overlay path
// present in the tree.
func TestRustCrateManifestIsComplete(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	manifest := loadRustCrateManifest(t, root)
	if manifest.Schema == "" {
		t.Error("pins.json schema is empty")
	}
	if len(manifest.Crates) == 0 {
		t.Fatal("pins.json has no crates")
	}

	seen := map[string]bool{}
	for _, crate := range manifest.Crates {
		if crate.Name == "" || crate.Crate == "" || crate.Version == "" ||
			crate.URL == "" || crate.Sha256 == "" || crate.StripPrefix == "" {
			t.Errorf("crate %+v has an empty required pin field", crate)
		}
		if seen[crate.Name] {
			t.Errorf("duplicate crate name %q", crate.Name)
		}
		seen[crate.Name] = true
		if !strings.HasPrefix(crate.URL, "https://") {
			t.Errorf("%s url = %q, want https://", crate.Name, crate.URL)
		}
		if !isLowerHex64(crate.Sha256) {
			t.Errorf("%s sha256 = %q, want 64 lowercase hex digits", crate.Name, crate.Sha256)
		}
		if want := crate.Crate + "-" + crate.Version; crate.StripPrefix != want {
			t.Errorf("%s strip_prefix = %q, want %q", crate.Name, crate.StripPrefix, want)
		}
		if crate.BuildFile == "" && crate.Build == "" {
			t.Errorf("%s has neither build_file nor build_content", crate.Name)
		}
		if crate.BuildFile != "" {
			path, err := repoPathFromLabel(root, crate.BuildFile)
			if err != nil {
				t.Errorf("%s build_file: %v", crate.Name, err)
			} else if _, err := os.Stat(path); err != nil {
				t.Errorf("%s build_file %q points at a missing file: %v", crate.Name, crate.BuildFile, err)
			}
		}
		for _, patch := range crate.Patches {
			path, err := repoPathFromLabel(root, patch)
			if err != nil {
				t.Errorf("%s patch: %v", crate.Name, err)
			} else if _, err := os.Stat(path); err != nil {
				t.Errorf("%s patch %q points at a missing file: %v", crate.Name, patch, err)
			}
		}
		for dest, label := range crate.Overlays {
			if dest == "" {
				t.Errorf("%s has an overlay with an empty destination", crate.Name)
			}
			path, err := repoPathFromLabel(root, label)
			if err != nil {
				t.Errorf("%s overlay: %v", crate.Name, err)
				continue
			}
			data, err := os.ReadFile(path)
			if err != nil {
				t.Errorf("%s overlay %q points at a missing file: %v", crate.Name, label, err)
				continue
			}
			// Version-derived overlays name __private<patch>; that patch must be
			// a token, never a hand-maintained number outside the manifest.
			if strings.Contains(string(data), "__private") && !strings.Contains(string(data), "{{version_patch}}") {
				t.Errorf("%s overlay %q names __private without a {{version_patch}} token", crate.Name, label)
			}
			if ok, _ := regexp.MatchString(`__private[0-9]`, string(data)); ok {
				t.Errorf("%s overlay %q hard-codes a numeric __private patch", crate.Name, label)
			}
		}
	}
}

// TestRustCrateBuildMetadataUsesVersionPlaceholder proves the manifest is the
// only place a crate version lives: every BUILD overlay/build_content carries
// exactly one {{version}} token and no literal version assignment. The repo
// rule (rust_crate.bzl) substitutes the token from the manifest and fails loudly
// on a missing or duplicated token, so a stale literal cannot survive.
func TestRustCrateBuildMetadataUsesVersionPlaceholder(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	manifest := loadRustCrateManifest(t, root)
	const token = "{{version}}"
	literalVersion := regexp.MustCompile(`version\s*=\s*"[0-9]`)

	for _, crate := range manifest.Crates {
		content := crate.Build
		if crate.BuildFile != "" {
			path, err := repoPathFromLabel(root, crate.BuildFile)
			if err != nil {
				t.Errorf("%s build_file: %v", crate.Name, err)
				continue
			}
			data, err := os.ReadFile(path)
			if err != nil {
				t.Errorf("%s read %s: %v", crate.Name, crate.BuildFile, err)
				continue
			}
			content = string(data)
		}
		if got := strings.Count(content, token); got != 1 {
			t.Errorf("%s build metadata has %d %s tokens, want exactly 1", crate.Name, got, token)
		}
		if matches := literalVersion.FindAllString(content, -1); len(matches) != 0 {
			t.Errorf("%s build metadata still has literal version assignment(s) %v", crate.Name, matches)
		}
	}

	bzl, err := os.ReadFile(filepath.Join(root, "third_party", "rust", "rust_crate.bzl"))
	if err != nil {
		t.Fatalf("read rust_crate.bzl: %v", err)
	}
	rule := string(bzl)
	for _, want := range []string{"_VERSION_TOKEN", "_inject_version", "content.count(_VERSION_TOKEN)", "content.replace(_VERSION_TOKEN, version)"} {
		if !strings.Contains(rule, want) {
			t.Errorf("rust_crate.bzl is missing version injection fragment %q", want)
		}
	}
}

// TestRustCrateModuleWiringNamesOnly proves invariant 1: MODULE.bazel wires
// each crate by name only. It must not repeat a Rust crate's url, sha256, or
// version, and every rust_crate(...) call must appear exactly once.
func TestRustCrateModuleWiringNamesOnly(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	manifest := loadRustCrateManifest(t, root)
	moduleData, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	module := string(moduleData)

	wantRepoRule := `rust_crate = use_repo_rule("//third_party/rust:rust_crate.bzl", "rust_crate")`
	if !strings.Contains(module, wantRepoRule) {
		t.Errorf("MODULE.bazel is missing %s", wantRepoRule)
	}

	for _, crate := range manifest.Crates {
		t.Run(crate.Name, func(t *testing.T) {
			block, err := thisFindRuleBlock(module, "rust_crate", crate.Name)
			if err != nil {
				t.Fatalf("%v", err)
			}
			for _, forbidden := range []string{"url", "sha256", "version", "strip_prefix"} {
				if got, ok := thisArchiveAttr(block, forbidden); ok {
					t.Errorf("rust_crate(%q) repeats %s = %q; it belongs in pins.json", crate.Name, forbidden, got)
				}
			}
			if strings.Contains(module, crate.URL) {
				t.Errorf("MODULE.bazel repeats the %s url %q", crate.Name, crate.URL)
			}
			if strings.Contains(module, crate.Sha256) {
				t.Errorf("MODULE.bazel repeats the %s sha256 %q", crate.Name, crate.Sha256)
			}
		})
	}
}

// TestRustCrateDirsHaveNoUpstreamSource enforces invariant 2: the vendored Rust
// directories contain only our build metadata, licenses, and generated
// overlays -- never a copied upstream src/benches/examples/tests tree or Cargo
// build files. Serde is handled by its own generator and is not in this
// manifest.
func TestRustCrateDirsHaveNoUpstreamSource(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	manifest := loadRustCrateManifest(t, root)

	dirs := map[string]bool{}
	for _, crate := range manifest.Crates {
		if crate.Dir != "" {
			dirs[crate.Dir] = true
		}
	}
	if len(dirs) == 0 {
		t.Fatal("manifest names no crate directories")
	}

	for dir := range dirs {
		abs := filepath.Join(root, filepath.FromSlash(dir))
		if _, err := os.Stat(abs); err != nil {
			t.Errorf("manifest dir %q is missing: %v", dir, err)
			continue
		}
		for _, artifact := range rustSourceArtifacts {
			path := filepath.Join(abs, artifact)
			if _, err := os.Stat(path); err == nil {
				t.Errorf("%s contains copied upstream source %q; remove it (pins live in third_party/rust/pins.json)", dir, artifact)
			} else if !os.IsNotExist(err) {
				t.Errorf("stat %s: %v", path, err)
			}
		}
		// No Rust source may be committed either, except our generated overlay
		// directories (overlays/), patches, and two explicitly reviewed,
		// package-specific test files. The allowance is keyed by the full
		// repo-relative path so a copied filename in another crate dir fails.
		allowedTestSources := map[string]bool{
			"third_party/serde/serde_smoke_test.rs":          true,
			"third_party/thiserror/thiserror_derive_test.rs": true,
		}
		err := filepath.Walk(abs, func(path string, info os.FileInfo, walkErr error) error {
			if walkErr != nil {
				return walkErr
			}
			if info.IsDir() {
				return nil
			}
			rel, err := filepath.Rel(abs, path)
			if err != nil {
				return err
			}
			rel = filepath.ToSlash(rel)
			full := filepath.ToSlash(filepath.Join(dir, rel))
			if strings.HasSuffix(rel, ".rs") && !strings.HasPrefix(rel, "overlays/") &&
				!allowedTestSources[full] {
				t.Errorf("%s contains copied Rust source %q", dir, rel)
			}
			return nil
		})
		if err != nil {
			t.Errorf("walk %s: %v", dir, err)
		}
	}
}

// TestSerdeMigratedToCentralManifest proves the serde closure's pins live only
// in third_party/rust/pins.json: the old per-bundle pin.json/deps.json, the
// gen/ generator, the serde_vendor rule, and its version-derived overlay are
// gone, and every closure crate is a normal central-manifest entry. Serde is
// therefore covered by the same no-source and version-token guards above.
func TestSerdeMigratedToCentralManifest(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	manifest := loadRustCrateManifest(t, root)
	byName := map[string]rustCratePin{}
	for _, crate := range manifest.Crates {
		byName[crate.Name] = crate
	}
	for _, name := range []string{
		"serde", "serde_core", "serde_derive", "serde_json",
		"proc_macro2", "quote", "syn3", "unicode_ident", "memchr", "zmij",
	} {
		if _, ok := byName[name]; !ok {
			t.Errorf("central manifest is missing closure crate %q", name)
		}
	}
	for name, dir := range map[string]string{
		"serde":        "third_party/serde",
		"serde_core":   "third_party/serde_core",
		"serde_derive": "third_party/serde_derive",
		"serde_json":   "third_party/serde_json",
	} {
		crate, ok := byName[name]
		if !ok {
			continue
		}
		if crate.Dir != dir {
			t.Errorf("%s dir = %q, want %q", name, crate.Dir, dir)
		}
		if crate.BuildFile == "" {
			t.Errorf("%s must use its own package build_file, got inline content", name)
		}
	}

	for _, rel := range []string{
		"third_party/serde/pin.json",
		"third_party/serde/deps.json",
		"third_party/serde/gen",
		"third_party/serde/serde_vendor.bzl",
		"third_party/serde/overlays/private_229.rs",
	} {
		if _, err := os.Stat(filepath.Join(root, filepath.FromSlash(rel))); err == nil {
			t.Errorf("obsolete serde pin/generator artifact %q still exists", rel)
		} else if !os.IsNotExist(err) {
			t.Errorf("stat %s: %v", rel, err)
		}
	}
	moduleData, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	if strings.Contains(string(moduleData), "serde_vendor") {
		t.Error("MODULE.bazel still references the removed serde_vendor rule")
	}
}

// TestRustCrateMaxMajor pins the manifest's major-version ceilings. syn2 and
// syn3 share the crates.io crate name "syn" but are intentionally different
// majors; the resolver reads max_major so syn2 is never reported as syn 3.x.
func TestRustCrateMaxMajor(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}
	manifest := loadRustCrateManifest(t, root)
	got := map[string]int{}
	for _, crate := range manifest.Crates {
		got[crate.Name] = crate.MaxMajor
	}
	if got["syn2"] != 2 {
		t.Errorf("syn2 max_major = %d, want 2", got["syn2"])
	}
	if got["syn3"] != 3 {
		t.Errorf("syn3 max_major = %d, want 3", got["syn3"])
	}
}

// isLowerHex64 reports whether s is exactly 64 lowercase hexadecimal digits.
func isLowerHex64(s string) bool {
	if len(s) != 64 {
		return false
	}
	for _, r := range s {
		if !((r >= '0' && r <= '9') || (r >= 'a' && r <= 'f')) {
			return false
		}
	}
	return true
}

// repoPathFromLabel converts a //pkg:file or //pkg/sub/file label to a path
// under root. Only main-repository labels are accepted.
func repoPathFromLabel(root, label string) (string, error) {
	trimmed := strings.TrimPrefix(label, "//")
	parts := strings.SplitN(trimmed, ":", 2)
	pkg := parts[0]
	file := ""
	if len(parts) == 2 {
		file = parts[1]
	}
	if file == "" {
		return filepath.Join(root, filepath.FromSlash(pkg)), nil
	}
	return filepath.Join(root, filepath.FromSlash(pkg), filepath.FromSlash(file)), nil
}
