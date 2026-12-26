package extractorimpl

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"strimserver-check-deps/common"
)

// TestExtractVendoredPinsValid covers the happy path: one well-formed pin.json
// yields exactly one tool-binary dependency whose Source prefers owner_repo and
// whose Note carries the sha256.
func TestExtractVendoredPinsValid(t *testing.T) {
	root := t.TempDir()
	writeFixture(t, filepath.Join(root, "third_party", "foo", "pin.json"), `{
  "name": "foo",
  "version": "1.2.3",
  "upstream": "https://example.com/foo-1.2.3.tar.gz",
  "sha256": "abc123",
  "owner_repo": "acme/foo"
}`)

	deps, unknowns := ExtractVendoredPins(root)
	if len(unknowns) != 0 {
		t.Fatalf("unknowns = %v, want none", unknowns)
	}
	if len(deps) != 1 {
		t.Fatalf("deps = %v, want exactly one", deps)
	}

	dep := deps[0]
	if dep.Category != common.CategoryToolBinary {
		t.Errorf("Category = %q, want %q", dep.Category, common.CategoryToolBinary)
	}
	if dep.Name != "foo" {
		t.Errorf("Name = %q, want %q", dep.Name, "foo")
	}
	if dep.Version != "1.2.3" {
		t.Errorf("Version = %q, want %q", dep.Version, "1.2.3")
	}
	if dep.Source != "acme/foo" {
		t.Errorf("Source = %q, want owner_repo %q", dep.Source, "acme/foo")
	}
	if dep.File != "third_party/foo/pin.json" {
		t.Errorf("File = %q, want %q", dep.File, "third_party/foo/pin.json")
	}
	if !strings.Contains(dep.Note, "abc123") {
		t.Errorf("Note = %q, want it to carry the sha256", dep.Note)
	}
}

// TestExtractVendoredPinsOwnerRepoNull covers the nullable fields: owner_repo
// null falls back to the upstream URL as Source, and a null sha256 is noted
// rather than silently dropped.
func TestExtractVendoredPinsOwnerRepoNull(t *testing.T) {
	root := t.TempDir()
	writeFixture(t, filepath.Join(root, "third_party", "bar", "pin.json"), `{
  "name": "bar",
  "version": "9.9",
  "upstream": "https://ftp.example.org/bar/bar-9.9.tar.gz",
  "sha256": null,
  "owner_repo": null
}`)

	deps, unknowns := ExtractVendoredPins(root)
	if len(unknowns) != 0 {
		t.Fatalf("unknowns = %v, want none", unknowns)
	}
	if len(deps) != 1 {
		t.Fatalf("deps = %v, want exactly one", deps)
	}

	dep := deps[0]
	if dep.Source != "https://ftp.example.org/bar/bar-9.9.tar.gz" {
		t.Errorf("Source = %q, want the upstream URL", dep.Source)
	}
	if !strings.Contains(strings.ToLower(dep.Note), "sha256") {
		t.Errorf("Note = %q, want it to mention the absent sha256", dep.Note)
	}
}

// TestExtractVendoredPinsMalformed covers fail-closed parsing: unparseable
// JSON becomes an ExtractionUnknown, never a silent drop.
func TestExtractVendoredPinsMalformed(t *testing.T) {
	root := t.TempDir()
	const pinFile = "third_party/bad/pin.json"
	writeFixture(t, filepath.Join(root, pinFile), `{ this is not valid json`)

	deps, unknowns := ExtractVendoredPins(root)
	if len(deps) != 0 {
		t.Fatalf("deps = %v, want none for malformed pin", deps)
	}
	if len(unknowns) != 1 {
		t.Fatalf("unknowns = %v, want exactly one", unknowns)
	}
	if unknowns[0].File != pinFile {
		t.Errorf("unknown File = %q, want %q", unknowns[0].File, pinFile)
	}
	if unknowns[0].Reason == "" {
		t.Errorf("unknown Reason is empty, want a descriptive reason")
	}
}

// TestExtractVendoredPinsMissing covers coverage gaps: a vendored library
// directory without a pin.json is surfaced as an ExtractionUnknown. Plain files
// directly under third_party (README, BUILD.bazel) are not libraries and are
// ignored.
func TestExtractVendoredPinsMissing(t *testing.T) {
	root := t.TempDir()
	const libDir = "third_party/nopin"
	if err := os.MkdirAll(filepath.Join(root, libDir), 0o755); err != nil {
		t.Fatalf("creating lib dir: %v", err)
	}
	writeFixture(t, filepath.Join(root, "third_party", "README.md"), "not a library")

	deps, unknowns := ExtractVendoredPins(root)
	if len(deps) != 0 {
		t.Fatalf("deps = %v, want none when no pin.json exists", deps)
	}
	if len(unknowns) != 1 {
		t.Fatalf("unknowns = %v, want exactly one for the unpinned lib", unknowns)
	}
	if unknowns[0].File != "third_party/nopin/pin.json" {
		t.Errorf("unknown File = %q, want %q", unknowns[0].File, "third_party/nopin/pin.json")
	}
}

// TestExtractVendoredPinsMissingRequiredField covers parse-time validation: a
// pin.json that omits a required field is malformed, not a half-populated dep.
func TestExtractVendoredPinsMissingRequiredField(t *testing.T) {
	root := t.TempDir()
	const pinFile = "third_party/half/pin.json"
	writeFixture(t, filepath.Join(root, pinFile), `{
  "name": "half",
  "upstream": "https://example.com/half.tar.gz",
  "sha256": null,
  "owner_repo": null
}`)

	deps, unknowns := ExtractVendoredPins(root)
	if len(deps) != 0 {
		t.Fatalf("deps = %v, want none when version is absent", deps)
	}
	if len(unknowns) != 1 {
		t.Fatalf("unknowns = %v, want exactly one", unknowns)
	}
	if !strings.Contains(unknowns[0].Reason, "version") {
		t.Errorf("Reason = %q, want it to name the missing field", unknowns[0].Reason)
	}
}

// TestExtractVendoredPinsNoThirdPartyDir covers a repo with no vendored layer:
// the missing directory is one unknown, not a crash.
func TestExtractVendoredPinsNoThirdPartyDir(t *testing.T) {
	deps, unknowns := ExtractVendoredPins(t.TempDir())
	if len(deps) != 0 {
		t.Fatalf("deps = %v, want none", deps)
	}
	if len(unknowns) != 1 {
		t.Fatalf("unknowns = %v, want exactly one", unknowns)
	}
}

// TestExtractVendoredPinsMixed aggregates a valid, a malformed, and a missing
// library in one walk so the per-entry fail-closed behavior composes.
func TestExtractVendoredPinsMixed(t *testing.T) {
	root := t.TempDir()
	writeFixture(t, filepath.Join(root, "third_party", "good", "pin.json"), `{
  "name": "good", "version": "1", "upstream": "https://x/good.tar.gz",
  "sha256": "d", "owner_repo": "o/good"
}`)
	writeFixture(t, filepath.Join(root, "third_party", "bad", "pin.json"), `{`)
	if err := os.MkdirAll(filepath.Join(root, "third_party", "absent"), 0o755); err != nil {
		t.Fatalf("creating absent dir: %v", err)
	}

	deps, unknowns := ExtractVendoredPins(root)
	if len(deps) != 1 || deps[0].Name != "good" {
		t.Fatalf("deps = %v, want just the good pin", deps)
	}
	if len(unknowns) != 2 {
		t.Fatalf("unknowns = %v, want two (malformed + missing)", unknowns)
	}
}

// TestExtractVendoredPinsManagedRustDirs covers the central-manifest model: a
// crate directory listed in third_party/rust/pins.json has no per-crate
// pin.json. Its pin is emitted from the manifest, and the directory is skipped
// (not reported as a coverage gap); the manifest package itself is not a
// library. The managed dir contains no pin.json, so a broken skip branch would
// surface an ExtractionUnknown and fail this test.
func TestExtractVendoredPinsManagedRustDirs(t *testing.T) {
	root := t.TempDir()
	writeFixture(t, filepath.Join(root, "third_party", "rust", "pins.json"), `{
  "schema": "rust_crate_pins/v1",
  "crates": [
    {"name": "foo", "crate": "foo", "version": "2.3.4",
     "url": "https://crates.io/foo-2.3.4.crate",
     "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
     "dir": "third_party/foo"}
  ]
}`)
	if err := os.MkdirAll(filepath.Join(root, "third_party", "foo"), 0o755); err != nil {
		t.Fatalf("creating managed dir: %v", err)
	}
	writeFixture(t, filepath.Join(root, "third_party", "foo", "BUILD.bazel"), "alias(name = \"foo\")\n")
	writeFixture(t, filepath.Join(root, "third_party", "good", "pin.json"), `{
  "name": "good", "version": "1", "upstream": "https://x/good.tar.gz",
  "sha256": "d", "owner_repo": "o/good"
}`)

	deps, unknowns := ExtractVendoredPins(root)
	if len(unknowns) != 0 {
		t.Fatalf("unknowns = %v, want none (managed dirs are not gaps)", unknowns)
	}
	if len(deps) != 2 {
		t.Fatalf("deps = %v, want the manifest pin plus the good pin", deps)
	}
	byName := map[string]common.Dependency{}
	for _, dep := range deps {
		byName[dep.Name] = dep
	}
	foo, ok := byName["foo"]
	if !ok {
		t.Fatalf("manifest pin foo was not emitted: %v", deps)
	}
	if foo.Version != "2.3.4" || foo.File != "third_party/rust/pins.json" {
		t.Errorf("manifest pin foo = %+v, want version 2.3.4 from third_party/rust/pins.json", foo)
	}
	if !strings.Contains(foo.Note, "aaaaaaaa") {
		t.Errorf("manifest pin foo Note = %q, want it to carry the sha256", foo.Note)
	}
	if got, ok := byName["good"]; !ok || got.Version != "1" {
		t.Errorf("good pin missing or wrong: %+v", deps)
	}
}

// TestExtractVendoredPinsRealRepo is the integration guard: every vendored
// library directory that ships a pin.json parses, every managed Rust crate in
// third_party/rust/pins.json is emitted, and the managed crate dirs themselves
// are not reported as coverage gaps. It locates the repo root by walking up
// from the test working directory and skips when third_party is absent (e.g. a
// hermetic sandbox).
func TestExtractVendoredPinsRealRepo(t *testing.T) {
	root := findRepoRoot(t)

	deps, unknowns := ExtractVendoredPins(root)
	if len(unknowns) != 0 {
		t.Fatalf("real repo unknowns = %v, want none", unknowns)
	}

	want := map[string]string{
		"ca-certificates":  "bc977a80f4fcf465681209d431c9dfe549f224cf",
		"libmicrohttpd":    "1.0.10",
		"wslay":            "1.1.1",
		"yyjson":           "0.13.0",
		"libwebsockets":    "5.1.0",
		"protobuf-c":       "1.5.2",
		"curl":             "8.23.0",
		"mbedtls":          "3.6.7",
		"c-ares":           "1.34.9",
		"containerd-api":   "1.12.0",
		"srt":              "1.5.7",
		"fdk-aac":          "3.0.0",
		"nv-codec-headers": "n13.1.15.0",
		"cuda":             "13.5.0",
		"FFmpeg":           "1a748fe2cd43e3ead22fafb1b5b7d77f153898a8",
		"debian-donors":    "20261104T000000Z",
		"glib":             "2.84.4-3~deb13u5",
		"qemu":             "11.0.4",
		"esbuild":          "0.28.2",
		"@opencode/plugin": "2.6.7",
		// Every managed crate from third_party/rust/pins.json must be emitted
		// too; managed directories themselves are skipped (they have no
		// per-crate pin.json), so no unknowns may be produced above.
		"anyhow":               "1.0.100",
		"bitflags":             "2.9.4",
		"bytes":                "1.10.1",
		"crossbeam_channel":    "0.5.15",
		"fastrand":             "2.3.0",
		"httparse":             "1.10.1",
		"libc":                 "0.2.177",
		"log":                  "0.4.28",
		"nix":                  "0.30.1",
		"rand":                 "0.9.2",
		"signal_hook":          "0.3.18",
		"thiserror":            "2.0.17",
		"thiserror_impl":       "2.0.17",
		"tungstenite":          "0.27.0",
		"zeroize":              "1.8.1",
		"crossbeam_utils":      "0.8.21",
		"cfg_if":               "1.0.4",
		"rand_core":            "0.9.3",
		"rand_chacha":          "0.9.0",
		"ppv_lite86":           "0.2.17",
		"getrandom":            "0.3.3",
		"signal_hook_registry": "1.4.6",
		"data_encoding":        "2.4.0",
		"http":                 "1.3.1",
		"sha1":                 "0.10.6",
		"utf_8":                "0.7.6",
		"fnv":                  "1.0.7",
		"itoa":                 "1.0.19",
		"digest":               "0.10.7",
		"cpufeatures":          "0.2.17",
		"crypto_common":        "0.1.6",
		"block_buffer":         "0.10.4",
		"generic_array":        "0.14.7",
		"typenum":              "1.20.1",
		"syn2":                 "2.0.119",
		"serde":                "1.0.229",
		"serde_core":           "1.0.229",
		"serde_derive":         "1.0.229",
		"serde_json":           "1.0.154",
		"proc_macro2":          "1.0.107",
		"quote":                "1.0.47",
		"syn3":                 "3.0.10",
		"unicode_ident":        "1.0.27",
		"memchr":               "2.8.3",
		"zmij":                 "1.0.23",
		"flate2":               "1.1.4",
		"miniz_oxide":          "0.8.9",
		"crc32fast":            "1.5.0",
		"adler2":               "2.0.1",
		"ra_ap_rustc_lexer":    "0.100.0",
		"unicode_properties":   "0.1.5",
		"unicode_xid":          "0.2.6",
	}
	got := make(map[string]string, len(deps))
	for _, dep := range deps {
		got[dep.Name] = dep.Version
	}
	for name, version := range want {
		if got[name] != version {
			t.Errorf("pin %q version = %q, want %q", name, got[name], version)
		}
	}
	if len(deps) != len(want) {
		t.Errorf("got %d pins, want %d", len(deps), len(want))
	}
}

// findRepoRoot walks up from the test working directory to the directory that
// contains third_party, skipping the test when none is found.
func findRepoRoot(t *testing.T) string {
	t.Helper()
	dir, err := os.Getwd()
	if err != nil {
		t.Fatalf("getwd: %v", err)
	}
	for {
		if info, statErr := os.Stat(filepath.Join(dir, "third_party")); statErr == nil && info.IsDir() {
			return dir
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			t.Skip("no third_party directory above test working directory; skipping repo integration test")
		}
		dir = parent
	}
}
