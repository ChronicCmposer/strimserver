package extractorimpl

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"

	"strimserver-check-deps/common"
)

// vendoredPin is the machine-readable schema of a vendored library pin:
// third_party/<lib>/pin.json. It is the boundary type for ExtractVendoredPins;
// parseVendoredPin turns it into the trusted common.Dependency the rest of the
// tool consumes. sha256 and owner_repo are pointers so a JSON null is
// distinguishable from an empty string.
type vendoredPin struct {
	Name      string  `json:"name"`
	Version   string  `json:"version"`
	Upstream  string  `json:"upstream"`
	SHA256    *string `json:"sha256"`
	OwnerRepo *string `json:"owner_repo"`
}

const (
	// vendoredThirdPartyDir is the repo-relative directory that holds every
	// vendored library.
	vendoredThirdPartyDir = "third_party"
	// vendoredPinFileName is the machine-readable pin file inside each library
	// directory.
	vendoredPinFileName = "pin.json"
	// rustManifestDir is the central single-source manifest directory. Its
	// pins.json owns the pin data for every Rust crate, including the serde
	// closure, so those crate directories intentionally carry no per-crate
	// pin.json.
	rustManifestDir = "rust"
	// rustManifestFileName is the authoritative Rust pin manifest.
	rustManifestFileName = "pins.json"
)

// rustCratePin is one entry of third_party/rust/pins.json. The extractor only
// needs the identity and integrity fields; the build metadata is irrelevant to
// freshness tracking.
type rustCratePin struct {
	Name     string `json:"name"`
	Crate    string `json:"crate"`
	Version  string `json:"version"`
	URL      string `json:"url"`
	Sha256   string `json:"sha256"`
	Dir      string `json:"dir"`
	MaxMajor int    `json:"max_major"`
}

type rustCrateManifest struct {
	Crates []rustCratePin `json:"crates"`
}

// rustManifest is the trusted, parsed view of third_party/rust/pins.json: the
// crate pins to emit plus the third_party directory names whose per-crate
// pin.json was replaced by the central manifest. Parsing happens once at this
// boundary; injection is never silently skipped.
type rustManifest struct {
	crates  []rustCratePin
	managed map[string]bool
}

// loadRustManifest reads and validates the central Rust manifest. A missing
// manifest (e.g. a small unit-test fixture) means no managed crates; a
// present-but-malformed manifest is an ExtractionUnknown so the coverage gap
// stays visible. Every emitted crate must have the identity/integrity fields
// the dependency contract needs.
func loadRustManifest(root string) (rustManifest, []common.ExtractionUnknown) {
	manifest := rustManifest{managed: map[string]bool{}}
	manifestFile := filepath.ToSlash(filepath.Join(vendoredThirdPartyDir, rustManifestDir, rustManifestFileName))
	data, err := os.ReadFile(filepath.Join(root, filepath.FromSlash(manifestFile)))
	if err != nil {
		if os.IsNotExist(err) {
			return manifest, nil
		}
		return manifest, []common.ExtractionUnknown{{
			File:   manifestFile,
			Reason: "cannot read Rust pin manifest: " + err.Error(),
		}}
	}
	var parsed rustCrateManifest
	if err := json.Unmarshal(data, &parsed); err != nil {
		return manifest, []common.ExtractionUnknown{{
			File:   manifestFile,
			Reason: "malformed Rust pin manifest: " + err.Error(),
		}}
	}
	for _, crate := range parsed.Crates {
		if crate.Name == "" || crate.Version == "" || crate.URL == "" || crate.Sha256 == "" {
			return manifest, []common.ExtractionUnknown{{
				File:   manifestFile,
				Reason: fmt.Sprintf("Rust pin %q is missing name/version/url/sha256", crate.Name),
			}}
		}
		manifest.crates = append(manifest.crates, crate)
		if crate.Dir != "" {
			manifest.managed[filepath.Base(filepath.FromSlash(crate.Dir))] = true
		}
	}
	return manifest, nil
}

// rustCrateDependency maps one central-manifest pin onto the shared dependency
// contract. Source is the pinned archive URL and the note records the sha256,
// mirroring how the per-library pin.json extractor reports vendored crates.
func rustCrateDependency(crate rustCratePin, manifestFile string) common.Dependency {
	return common.Dependency{
		Category: common.CategoryToolBinary,
		Name:     crate.Name,
		Version:  crate.Version,
		Source:   crate.URL,
		File:     manifestFile,
		Note:     "vendored; sha256 " + crate.Sha256,
		MaxMajor: crate.MaxMajor,
	}
}

// ExtractVendoredPins reads every machine-readable vendored-library pin under
// third_party/<lib>/pin.json and emits one tool-binary dependency per pin. It
// also emits every crate in the central third_party/rust/pins.json manifest, so
// the managed Rust crates stay visible to freshness tracking. Their directories
// have no per-crate pin.json, so those directories are skipped rather than
// reported as missing. A library directory without a pin.json, and a pin.json
// that cannot be parsed, both become ExtractionUnknown records: coverage gaps
// and malformed pins stay visible rather than silent.
func ExtractVendoredPins(root string) ([]common.Dependency, []common.ExtractionUnknown) {
	entries, err := os.ReadDir(filepath.Join(root, vendoredThirdPartyDir))
	if err != nil {
		return nil, []common.ExtractionUnknown{{
			File:   vendoredThirdPartyDir,
			Reason: "cannot read vendored library directory: " + err.Error(),
		}}
	}

	manifest, unknowns := loadRustManifest(root)
	manifestFile := filepath.ToSlash(filepath.Join(vendoredThirdPartyDir, rustManifestDir, rustManifestFileName))
	deps := make([]common.Dependency, 0, len(manifest.crates))
	for _, crate := range manifest.crates {
		deps = append(deps, rustCrateDependency(crate, manifestFile))
	}

	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		if entry.Name() == rustManifestDir {
			// The manifest package itself is not a vendored library.
			continue
		}
		if manifest.managed[entry.Name()] {
			// Pin data lives in third_party/rust/pins.json and was emitted
			// above; there is deliberately no per-crate pin.json to parse, so
			// do not report it as a coverage gap.
			continue
		}
		pinFile := filepath.ToSlash(filepath.Join(vendoredThirdPartyDir, entry.Name(), vendoredPinFileName))
		pinDeps, pinUnknowns := common.ReadAndParse(root, pinFile, parseVendoredPin)
		deps, unknowns = common.MergeExtract(deps, unknowns, pinDeps, pinUnknowns)
	}
	return deps, unknowns
}

// ExtractVendoredPins must keep satisfying the common.Extractor contract.
var _ common.Extractor = ExtractVendoredPins

// parseVendoredPin parses one pin.json into a tool-binary dependency. It fails
// closed: unparseable JSON or a missing required field yields an
// ExtractionUnknown with a descriptive reason rather than a half-populated
// dependency.
func parseVendoredPin(data []byte, file string) ([]common.Dependency, []common.ExtractionUnknown) {
	var pin vendoredPin
	if err := json.Unmarshal(data, &pin); err != nil {
		return nil, unknownPin(file, "malformed pin.json: "+err.Error())
	}
	if reason := missingVendoredField(pin); reason != "" {
		return nil, unknownPin(file, reason)
	}
	return []common.Dependency{vendoredDependency(pin, file)}, nil
}

// missingVendoredField names the first required field the pin omits, or "" when
// every required field is present.
func missingVendoredField(pin vendoredPin) string {
	switch {
	case pin.Name == "":
		return "pin.json missing required field: name"
	case pin.Version == "":
		return "pin.json missing required field: version"
	case pin.Upstream == "":
		return "pin.json missing required field: upstream"
	default:
		return ""
	}
}

// vendoredDependency maps the parsed pin onto the shared dependency contract.
// Source prefers the human-facing owner/repo when present, falling back to the
// upstream URL; the Note records the sha256 (or its absence).
func vendoredDependency(pin vendoredPin, file string) common.Dependency {
	return common.Dependency{
		Category: common.CategoryToolBinary,
		Name:     pin.Name,
		Version:  pin.Version,
		Source:   vendoredSource(pin),
		File:     file,
		Note:     vendoredNote(pin),
	}
}

// vendoredSource returns owner_repo when the pin records one, otherwise the
// upstream URL.
func vendoredSource(pin vendoredPin) string {
	if pin.OwnerRepo != nil && *pin.OwnerRepo != "" {
		return *pin.OwnerRepo
	}
	return pin.Upstream
}

// vendoredNote describes the pin's integrity, naming the sha256 when present
// and explicitly noting when the pin records none.
func vendoredNote(pin vendoredPin) string {
	if pin.SHA256 == nil || *pin.SHA256 == "" {
		return "vendored; sha256 not recorded"
	}
	return "vendored; sha256 " + *pin.SHA256
}

// unknownPin wraps one descriptive reason into the single-element unknown slice
// every fail-closed branch returns.
func unknownPin(file, reason string) []common.ExtractionUnknown {
	return []common.ExtractionUnknown{{File: file, Reason: reason}}
}
