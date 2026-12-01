package extractorimpl

import (
	"encoding/json"
	"strings"

	"strimserver-check-deps/common"
)

// cudaManifestFile is the committed CUDA redistrib manifest, the single source
// of truth for the cuda_redist module extension and therefore for these pins.
const cudaManifestFile = "third_party/cuda/manifest.json"

// cudaManifestComponents are the four vendored CUDA components, each fetched
// for the two linux architectures below.
var cudaManifestComponents = []string{"cuda_nvcc", "cuda_cudart", "cuda_crt", "libnvvm"}

var cudaManifestArches = []string{"linux-x86_64", "linux-sbsa"}

// cudaManifestEntry is the subset of a manifest component/arch object this
// extractor needs.
type cudaManifestEntry struct {
	RelativePath string `json:"relative_path"`
	Sha256       string `json:"sha256"`
}

// ExtractCudaManifestPins reads third_party/cuda/manifest.json and emits one
// tool-binary dependency per CUDA redistributable repo (four components x two
// arches), mirroring the repos the cuda_redist module extension instantiates.
// The Note carries the sha256 in the same `sha256=<hash>` form parseHTTPArchive
// uses, so the existing integrity-injection adapter can derive the :sha256
// rows. It fails closed: malformed JSON or a missing field yields an
// ExtractionUnknown rather than a partial dependency.
func ExtractCudaManifestPins(root string) ([]common.Dependency, []common.ExtractionUnknown) {
	return common.ReadAndParse(root, cudaManifestFile, parseCudaManifest)
}

// ExtractCudaManifestPins must keep satisfying the common.Extractor contract.
var _ common.Extractor = ExtractCudaManifestPins

// parseCudaManifest parses the manifest into tool-binary dependencies. The
// component object mixes metadata strings (name, license, version, ...) with
// per-arch entry objects, so each arch key is decoded individually.
func parseCudaManifest(data []byte, file string) ([]common.Dependency, []common.ExtractionUnknown) {
	var manifest map[string]json.RawMessage
	if err := json.Unmarshal(data, &manifest); err != nil {
		return nil, cudaUnknown(file, "malformed manifest JSON: "+err.Error())
	}

	var deps []common.Dependency
	var unknowns []common.ExtractionUnknown
	for _, component := range cudaManifestComponents {
		componentRaw, ok := manifest[component]
		if !ok {
			unknowns = append(unknowns, common.ExtractionUnknown{
				File:   file,
				Reason: "CUDA manifest missing component: " + component,
			})
			continue
		}
		var componentFields map[string]json.RawMessage
		if err := json.Unmarshal(componentRaw, &componentFields); err != nil {
			unknowns = append(unknowns, common.ExtractionUnknown{
				File:   file,
				Reason: "CUDA manifest component " + component + " is malformed: " + err.Error(),
			})
			continue
		}

		var version string
		if rawVersion, ok := componentFields["version"]; ok {
			if err := json.Unmarshal(rawVersion, &version); err != nil {
				unknowns = append(unknowns, common.ExtractionUnknown{
					File:   file,
					Reason: "CUDA manifest component " + component + " has a non-string version: " + err.Error(),
				})
				continue
			}
		}
		if version == "" {
			unknowns = append(unknowns, common.ExtractionUnknown{
				File:   file,
				Reason: "CUDA manifest component " + component + " is missing version",
			})
			continue
		}

		for _, arch := range cudaManifestArches {
			archRaw, ok := componentFields[arch]
			if !ok {
				unknowns = append(unknowns, common.ExtractionUnknown{
					File:   file,
					Reason: "CUDA manifest component " + component + " missing arch: " + arch,
				})
				continue
			}
			var entry cudaManifestEntry
			if err := json.Unmarshal(archRaw, &entry); err != nil {
				unknowns = append(unknowns, common.ExtractionUnknown{
					File:   file,
					Reason: "CUDA manifest " + component + "/" + arch + " is malformed: " + err.Error(),
				})
				continue
			}
			if entry.RelativePath == "" {
				unknowns = append(unknowns, common.ExtractionUnknown{
					File:   file,
					Reason: "CUDA manifest " + component + "/" + arch + " is missing relative_path",
				})
				continue
			}
			if entry.Sha256 == "" {
				unknowns = append(unknowns, common.ExtractionUnknown{
					File:   file,
					Reason: "CUDA manifest " + component + "/" + arch + " is missing sha256",
				})
				continue
			}

			deps = append(deps, common.Dependency{
				Category: common.CategoryToolBinary,
				Name:     component + "_" + strings.ReplaceAll(arch, "-", "_"),
				Version:  version,
				Source:   "https://developer.download.nvidia.com/compute/cuda/redist/" + entry.RelativePath,
				File:     file,
				Note:     "sha256=" + entry.Sha256,
			})
		}
	}
	return deps, unknowns
}

// cudaUnknown wraps one descriptive reason into a single-element unknown slice.
func cudaUnknown(file, reason string) []common.ExtractionUnknown {
	return []common.ExtractionUnknown{{File: file, Reason: reason}}
}
