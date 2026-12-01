package pins

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// thisCudaManifestArch is one component/arch entry in the CUDA redistrib
// manifest.
type thisCudaManifestArch struct {
	RelativePath string `json:"relative_path"`
	Sha256       string `json:"sha256"`
}

// thisCudaComponents lists the four vendored CUDA components. Each is fetched
// as a pair of repos, one per architecture.
var thisCudaComponents = []string{"cuda_nvcc", "cuda_cudart", "cuda_crt", "libnvvm"}

// thisCudaArchs maps the MODULE.bazel repo suffix to the manifest's arch key.
var thisCudaArchs = []struct {
	repoSuffix string
	manifest   string
}{
	{repoSuffix: "linux_x86_64", manifest: "linux-x86_64"},
	{repoSuffix: "linux_sbsa", manifest: "linux-sbsa"},
}

// TestThirdPartyCudaPins is the offline drift guard for the one-to-many CUDA
// bundle pin: a single manifest (the redistrib manifest) authenticates eight
// repos (four components x two architectures) that are instantiated by the
// cuda_redist module extension. It verifies the committed manifest's sha256
// against pin.json, that each component/arch entry is complete, that
// MODULE.bazel wires the extension's tag lists and use_repo names exactly, that
// no CUDA http_archive blocks remain, and that every BUILD.<component> exists.
func TestThirdPartyCudaPins(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}

	manifestPath := filepath.Join(root, "third_party", "cuda", "manifest.json")
	manifestData, err := os.ReadFile(manifestPath)
	if err != nil {
		t.Fatalf("read %s: %v", manifestPath, err)
	}

	pin, err := thisReadArchivePin(filepath.Join(root, "third_party", "cuda", "pin.json"))
	if err != nil {
		t.Fatalf("%v", err)
	}

	if pin.Name != "cuda" {
		t.Errorf("third_party/cuda/pin.json name = %q, want %q", pin.Name, "cuda")
	}

	sum := sha256.Sum256(manifestData)
	gotManifestSha := hex.EncodeToString(sum[:])
	if gotManifestSha != pin.Sha256 {
		t.Errorf("third_party/cuda/manifest.json sha256 = %q, pin.json sha256 = %q", gotManifestSha, pin.Sha256)
	}

	const wantUpstream = "https://developer.download.nvidia.com/compute/cuda/redist/redistrib_13.5.0.json"
	if pin.Upstream != wantUpstream {
		t.Errorf("third_party/cuda/pin.json upstream = %q, want %q", pin.Upstream, wantUpstream)
	}

	var raw map[string]json.RawMessage
	if err := json.Unmarshal(manifestData, &raw); err != nil {
		t.Fatalf("parse %s: %v", manifestPath, err)
	}

	var releaseLabel string
	if err := json.Unmarshal(raw["release_label"], &releaseLabel); err != nil {
		t.Fatalf("parse manifest release_label: %v", err)
	}
	if pin.Version != releaseLabel {
		t.Errorf("third_party/cuda/pin.json version = %q, manifest release_label = %q", pin.Version, releaseLabel)
	}

	module, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	moduleText := string(module)

	// The extension derives every URL and strip_prefix from the manifest, so
	// guard the derivation constants and mirror `_strip_archive_suffix` without
	// invoking Bazel.
	bzlData, err := os.ReadFile(filepath.Join(root, "third_party", "cuda", "cuda_redist.bzl"))
	if err != nil {
		t.Fatalf("read cuda_redist.bzl: %v", err)
	}
	bzl := string(bzlData)

	const wantURLPrefix = "https://developer.download.nvidia.com/compute/cuda/redist/"
	urlPrefix, ok := thisArchiveAttr(bzl, "_URL_PREFIX")
	if !ok {
		t.Fatalf("cuda_redist.bzl has no _URL_PREFIX")
	}
	if urlPrefix != wantURLPrefix {
		t.Errorf("cuda_redist.bzl _URL_PREFIX = %q, want %q", urlPrefix, wantURLPrefix)
	}
	const wantArchiveSuffix = ".tar.xz"
	archiveSuffix, ok := thisArchiveAttr(bzl, "_ARCHIVE_SUFFIX")
	if !ok {
		t.Fatalf("cuda_redist.bzl has no _ARCHIVE_SUFFIX")
	}
	if archiveSuffix != wantArchiveSuffix {
		t.Errorf("cuda_redist.bzl _ARCHIVE_SUFFIX = %q, want %q", archiveSuffix, wantArchiveSuffix)
	}

	// The manifest itself must carry a relative_path and sha256 for each of the
	// eight (component, arch) pairs the extension will request.
	for _, component := range thisCudaComponents {
		archRaw, ok := raw[component]
		if !ok {
			t.Errorf("manifest is missing component %q", component)
			continue
		}
		// The component object mixes metadata strings (name, license,
		// version, ...) with per-arch entry objects, so decode the arch keys
		// individually rather than into a map of structs.
		var arches map[string]json.RawMessage
		if err := json.Unmarshal(archRaw, &arches); err != nil {
			t.Errorf("parse manifest component %q: %v", component, err)
			continue
		}

		for _, arch := range thisCudaArchs {
			archEntryRaw, ok := arches[arch.manifest]
			if !ok {
				t.Errorf("manifest component %q missing arch %q", component, arch.manifest)
				continue
			}
			var entry thisCudaManifestArch
			if err := json.Unmarshal(archEntryRaw, &entry); err != nil {
				t.Errorf("parse manifest %q/%q: %v", component, arch.manifest, err)
				continue
			}
			if entry.RelativePath == "" {
				t.Errorf("manifest %q/%q: missing relative_path", component, arch.manifest)
			}
			if entry.Sha256 == "" {
				t.Errorf("manifest %q/%q: missing sha256", component, arch.manifest)
			}
			if entry.RelativePath == "" {
				continue
			}
			if !strings.HasSuffix(entry.RelativePath, archiveSuffix) {
				t.Errorf("manifest %q/%q relative_path = %q, want a %s archive", component, arch.manifest, entry.RelativePath, archiveSuffix)
				continue
			}
			// Mirror the extension: URL = _URL_PREFIX + relative_path, and
			// strip_prefix = the basename with _ARCHIVE_SUFFIX removed.
			wantURL := wantURLPrefix + entry.RelativePath
			gotURL := urlPrefix + entry.RelativePath
			if gotURL != wantURL {
				t.Errorf("manifest %q/%q derived URL = %q, want %q", component, arch.manifest, gotURL, wantURL)
			}
			base := entry.RelativePath[strings.LastIndex(entry.RelativePath, "/")+1:]
			wantStrip := strings.TrimSuffix(base, archiveSuffix)
			if wantStrip == "" || strings.Contains(wantStrip, "/") {
				t.Errorf("manifest %q/%q derived strip_prefix = %q from %q", component, arch.manifest, wantStrip, entry.RelativePath)
			}
		}
	}

	// The extension must be loaded from the expected file and bound to the
	// expected apparent name.
	var extensionOK bool
	for _, body := range cudaCallBodies(moduleText, "use_extension") {
		args := cudaQuotedStrings(body)
		if cudaContains(args, "//third_party/cuda:cuda_redist.bzl") && cudaContains(args, "cuda_redist") {
			extensionOK = true
		}
	}
	if !extensionOK {
		t.Errorf("MODULE.bazel is missing use_extension(\"//third_party/cuda:cuda_redist.bzl\", \"cuda_redist\")")
	}

	// The archives tag must declare exactly the four components and two arches.
	var gotComponents, gotArches []string
	tagCalls := cudaCallBodies(moduleText, "cuda_redist.archives")
	if len(tagCalls) == 0 {
		t.Errorf("MODULE.bazel is missing cuda_redist.archives(...)")
	}
	for _, body := range tagCalls {
		components, ok := cudaStringList(body, "components")
		if !ok {
			t.Errorf("cuda_redist.archives(...) is missing the components list")
		}
		arches, ok := cudaStringList(body, "arches")
		if !ok {
			t.Errorf("cuda_redist.archives(...) is missing the arches list")
		}
		gotComponents = append(gotComponents, components...)
		gotArches = append(gotArches, arches...)
	}
	cudaAssertStringSet(t, "cuda_redist.archives components", gotComponents, thisCudaComponents)
	var wantArches []string
	for _, arch := range thisCudaArchs {
		wantArches = append(wantArches, arch.manifest)
	}
	cudaAssertStringSet(t, "cuda_redist.archives arches", gotArches, wantArches)

	// use_repo(cuda_redist, ...) must import every derived repo name.
	useRepoArgs := cudaUseRepoArgs(moduleText, "cuda_redist")
	if useRepoArgs == nil {
		t.Errorf("MODULE.bazel is missing use_repo(cuda_redist, ...)")
	}
	for _, component := range thisCudaComponents {
		for _, arch := range thisCudaArchs {
			name := component + "_" + arch.repoSuffix
			if !cudaContains(useRepoArgs, name) {
				t.Errorf("use_repo(cuda_redist, ...) is missing derived repo %q", name)
			}
		}
	}

	// The old mechanism must be gone: no CUDA-related http_archive blocks.
	for _, body := range cudaCallBodies(moduleText, "http_archive") {
		name, ok := thisArchiveAttr(body, "name")
		if !ok {
			continue
		}
		if strings.HasPrefix(name, "cuda_") || strings.HasPrefix(name, "libnvvm_") {
			t.Errorf("MODULE.bazel still has an http_archive named %q; CUDA archives must come from cuda_redist", name)
		}
	}

	// Every in-repo overlay referenced by the extension must exist.
	for _, component := range thisCudaComponents {
		buildFile := filepath.Join(root, "third_party", "cuda", "BUILD."+component)
		if _, err := os.Stat(buildFile); err != nil {
			t.Errorf("missing in-repo overlay %s: %v", buildFile, err)
		}
	}

	// The check-deps extractor must build URLs from the same NVIDIA base so the
	// extension and the audit cannot silently drift apart.
	extractorData, err := os.ReadFile(filepath.Join(root, "tools", "check-deps", "extractorimpl", "cuda.go"))
	if err != nil {
		t.Fatalf("read cuda extractor: %v", err)
	}
	if !strings.Contains(string(extractorData), `"`+urlPrefix+`"`) {
		t.Errorf("tools/check-deps/extractorimpl/cuda.go is missing URL prefix %q", urlPrefix)
	}
}

// cudaCallBodies returns the parenthesised argument text of every call to
// callee, skipping comments and string literals so a call spelled inside a
// comment or heredoc is ignored. callee may contain dots (e.g.
// "cuda_redist.archives").
func cudaCallBodies(content, callee string) []string {
	var bodies []string
	for i := 0; i < len(content); {
		switch content[i] {
		case '#':
			for i < len(content) && content[i] != '\n' {
				i++
			}
			continue
		case '"', '\'':
			n, ok := thisSkipString(content, i)
			if !ok {
				return bodies
			}
			i = n
			continue
		}
		if thisIdentAt(content, i, callee) {
			j := i + len(callee)
			for j < len(content) && (content[j] == ' ' || content[j] == '\t' ||
				content[j] == '\r' || content[j] == '\n') {
				j++
			}
			if j < len(content) && content[j] == '(' {
				close, ok := thisMatchParen(content, j)
				if !ok {
					return bodies
				}
				bodies = append(bodies, content[j+1:close])
				i = close + 1
				continue
			}
		}
		i++
	}
	return bodies
}

// cudaStringList extracts the quoted elements of a `key = ["a", "b"]`
// attribute from a call body.
func cudaStringList(body, key string) ([]string, bool) {
	for i := 0; i < len(body); {
		switch body[i] {
		case '#':
			for i < len(body) && body[i] != '\n' {
				i++
			}
			continue
		case '"', '\'':
			n, ok := thisSkipString(body, i)
			if !ok {
				return nil, false
			}
			i = n
			continue
		}
		if thisIdentAt(body, i, key) {
			j := i + len(key)
			for j < len(body) && (body[j] == ' ' || body[j] == '\t' || body[j] == '\r' || body[j] == '\n') {
				j++
			}
			if j >= len(body) || body[j] != '=' {
				i++
				continue
			}
			j++
			for j < len(body) && (body[j] == ' ' || body[j] == '\t' || body[j] == '\r' || body[j] == '\n') {
				j++
			}
			if j >= len(body) || body[j] != '[' {
				i++
				continue
			}
			j++
			var items []string
			for j < len(body) {
				c := body[j]
				switch c {
				case '#':
					for j < len(body) && body[j] != '\n' {
						j++
					}
				case '"', '\'':
					value, ok := thisStringValue(body[j:])
					if !ok {
						return nil, false
					}
					items = append(items, value)
					j, _ = thisSkipString(body, j)
				case ']':
					return items, true
				default:
					j++
				}
			}
			return nil, false
		}
		i++
	}
	return nil, false
}

// cudaQuotedStrings returns every single- or double-quoted string literal in a
// call body, in order.
func cudaQuotedStrings(body string) []string {
	var values []string
	for i := 0; i < len(body); {
		switch body[i] {
		case '#':
			for i < len(body) && body[i] != '\n' {
				i++
			}
		case '"', '\'':
			value, ok := thisStringValue(body[i:])
			if !ok {
				return values
			}
			values = append(values, value)
			i, _ = thisSkipString(body, i)
		default:
			i++
		}
	}
	return values
}

// cudaUseRepoArgs returns the quoted import names from the first use_repo call
// whose first argument is the given identifier.
func cudaUseRepoArgs(content, repo string) []string {
	for _, body := range cudaCallBodies(content, "use_repo") {
		trimmed := strings.TrimLeft(body, " \t\r\n")
		if !strings.HasPrefix(trimmed, repo) {
			continue
		}
		rest := trimmed[len(repo):]
		if rest != "" && thisIsIdentByte(rest[0]) {
			continue
		}
		return cudaQuotedStrings(rest)
	}
	return nil
}

func cudaContains(values []string, want string) bool {
	for _, value := range values {
		if value == want {
			return true
		}
	}
	return false
}

func cudaAssertStringSet(t *testing.T, label string, got, want []string) {
	t.Helper()
	if len(got) != len(want) {
		t.Errorf("%s = %v, want exactly %v", label, got, want)
		return
	}
	seen := map[string]bool{}
	for _, value := range got {
		seen[value] = true
	}
	for _, value := range want {
		if !seen[value] {
			t.Errorf("%s = %v, missing %q", label, got, value)
		}
	}
	for value := range seen {
		if !cudaContains(want, value) {
			t.Errorf("%s = %v, unexpected %q", label, got, value)
		}
	}
}
