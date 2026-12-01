package pins

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// thisThirdPartyArchiveLib describes one library whose MODULE.bazel
// http_archive pin must agree with its third_party/<name>/pin.json. name is
// the pin directory (third_party/<name>) and, unless archive is set, also the
// http_archive rule name. archive exists for the one library whose repo name
// differs from its directory: nv-codec-headers lives in a hyphenated directory
// but is fetched as @nv_codec_headers (underscored, matching @containerd_api).
// header is the configure-generated file overlaid from the main repo via the
// rule's `files` map; it is empty when the fetched repo needs no overlay.
// rule is the repo-rule call name, defaulting to http_archive; libav uses the
// libav_archive wrapper so its overlay map lives in third_party/libav.
type thisThirdPartyArchiveLib struct {
	name    string
	archive string
	header  string
	rule    string
}

// archiveName returns the http_archive rule name, defaulting to the directory
// name when no explicit archive name is set.
func (lib thisThirdPartyArchiveLib) archiveName() string {
	if lib.archive != "" {
		return lib.archive
	}
	return lib.name
}

// ruleName returns the repo-rule call name, defaulting to http_archive.
func (lib thisThirdPartyArchiveLib) ruleName() string {
	if lib.rule != "" {
		return lib.rule
	}
	return "http_archive"
}

var thisThirdPartyArchiveLibs = []thisThirdPartyArchiveLib{
	{name: "yyjson"},
	{name: "libmicrohttpd", header: "MHD_config.h"},
	{name: "wslay", header: "config.h"},
	{name: "libsrt", header: "version.h"},
	{name: "libfdk_aac"},
	{name: "libav", rule: "libav_archive"},
	{name: "nv-codec-headers", archive: "nv_codec_headers"},
}

// thisThirdPartyArchivePin mirrors the subset of third_party/<lib>/pin.json
// that MODULE.bazel duplicates.
type thisThirdPartyArchivePin struct {
	Name     string `json:"name"`
	Version  string `json:"version"`
	Upstream string `json:"upstream"`
	Sha256   string `json:"sha256"`
}

// TestThirdPartyArchivePins is the offline drift guard between MODULE.bazel's
// http_archive rules and third_party/<lib>/pin.json. Each rule is located by a
// balanced-paren scan (never a whole-file regex) and fails closed on a missing
// block or attribute, so a renamed or malformed rule turns the test red.
func TestThirdPartyArchivePins(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}

	module, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}

	for _, lib := range thisThirdPartyArchiveLibs {
		t.Run(lib.name, func(t *testing.T) {
			block, err := thisFindRuleBlock(string(module), lib.ruleName(), lib.archiveName())
			if err != nil {
				t.Fatalf("%v", err)
			}

			pin, err := thisReadArchivePin(filepath.Join(root, "third_party", lib.name, "pin.json"))
			if err != nil {
				t.Fatalf("%v", err)
			}

			url, ok := thisArchiveAttr(block, "url")
			if !ok {
				t.Fatalf("http_archive(%q): missing url attribute", lib.name)
			}
			if url != pin.Upstream {
				t.Errorf("http_archive(%q) url = %q, pin.json upstream = %q", lib.name, url, pin.Upstream)
			}

			sha, ok := thisArchiveAttr(block, "sha256")
			if !ok {
				t.Fatalf("http_archive(%q): missing sha256 attribute", lib.name)
			}
			if sha != pin.Sha256 {
				t.Errorf("http_archive(%q) sha256 = %q, pin.json sha256 = %q", lib.name, sha, pin.Sha256)
			}

			strip, ok := thisArchiveAttr(block, "strip_prefix")
			if !ok {
				t.Fatalf("http_archive(%q): missing strip_prefix attribute", lib.name)
			}
			wantStrip := fmt.Sprintf("%s-%s", pin.Name, pin.Version)
			if strip != wantStrip {
				t.Errorf("http_archive(%q) strip_prefix = %q, want %q", lib.name, strip, wantStrip)
			}

			if lib.header == "" {
				return
			}
			files, ok := thisBraceBlock(block, "files")
			if !ok {
				t.Fatalf("http_archive(%q): missing files overlay", lib.name)
			}
			got, ok := thisMapValue(files, lib.header)
			if !ok {
				t.Fatalf("http_archive(%q): files overlay missing %q", lib.name, lib.header)
			}
			wantLabel := fmt.Sprintf("//third_party/%s:%s", lib.name, lib.header)
			if got != wantLabel {
				t.Errorf("http_archive(%q) files[%q] = %q, want %q", lib.name, lib.header, got, wantLabel)
			}
		})
	}
}

// TestLibwebsocketsTarballPin is the drift guard for the one vendored library
// fetched by tarball_strip_symlinks rather than http_archive. Its pin is an
// immutable commit archive whose strip_prefix has no x.y.z, so the version is
// read from the explicit `version` attribute instead of derived from
// strip_prefix. url, sha256, and version must all agree with pin.json.
func TestLibwebsocketsTarballPin(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}

	module, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}

	block, err := thisFindRuleBlock(string(module), "tarball_strip_symlinks", "libwebsockets")
	if err != nil {
		t.Fatalf("%v", err)
	}

	pin, err := thisReadArchivePin(filepath.Join(root, "third_party", "libwebsockets", "pin.json"))
	if err != nil {
		t.Fatalf("%v", err)
	}
	if pin.Name != "libwebsockets" {
		t.Errorf("third_party/libwebsockets/pin.json name = %q, want %q", pin.Name, "libwebsockets")
	}

	url, ok := thisArchiveAttr(block, "url")
	if !ok {
		t.Fatalf("tarball_strip_symlinks(%q): missing url attribute", "libwebsockets")
	}
	if url != pin.Upstream {
		t.Errorf("tarball_strip_symlinks(%q) url = %q, pin.json upstream = %q", "libwebsockets", url, pin.Upstream)
	}

	sha, ok := thisArchiveAttr(block, "sha256")
	if !ok {
		t.Fatalf("tarball_strip_symlinks(%q): missing sha256 attribute", "libwebsockets")
	}
	if sha != pin.Sha256 {
		t.Errorf("tarball_strip_symlinks(%q) sha256 = %q, pin.json sha256 = %q", "libwebsockets", sha, pin.Sha256)
	}

	version, ok := thisArchiveAttr(block, "version")
	if !ok {
		t.Fatalf("tarball_strip_symlinks(%q): missing version attribute", "libwebsockets")
	}
	if version != pin.Version {
		t.Errorf("tarball_strip_symlinks(%q) version = %q, pin.json version = %q", "libwebsockets", version, pin.Version)
	}
}

// TestFindRuleBlockSkipsStringsAndComments proves thisFindRuleBlock is
// token-aware: a same-named rule spelled inside a comment or inside the
// triple-quoted heredoc string of another rule must not be mistaken for real
// syntax, and the real rule's attributes must still parse.
func TestFindRuleBlockSkipsStringsAndComments(t *testing.T) {
	content := "# decoy http_archive(name = \"decoy\")\n" +
		"x = \"\"\"\nhttp_archive(name = \"heredoc\")\n( unbalanced in heredoc\n\"\"\"\n" +
		"http_archive(\n    name = \"real\",\n    url = \"https://example\",\n)\n"

	block, err := thisFindRuleBlock(content, "http_archive", "real")
	if err != nil {
		t.Fatalf("thisFindRuleBlock(real): %v", err)
	}
	if got, ok := thisArchiveAttr(block, "url"); !ok || got != "https://example" {
		t.Errorf("real url = %q (ok=%v), want https://example", got, ok)
	}

	for _, decoy := range []string{"decoy", "heredoc"} {
		if _, err := thisFindRuleBlock(content, "http_archive", decoy); err == nil {
			t.Errorf("thisFindRuleBlock(%q) found a decoy inside a comment/string", decoy)
		}
	}
}

// thisFindRuleBlock returns the parenthesised body of the named rule whose
// name attribute equals name. It walks the file token-aware, skipping comments
// and string literals (including the triple-quoted `build_file_content`
// heredoc) so a rule name or a parenthesis appearing inside them cannot be
// mistaken for real syntax, and matches parentheses with thisMatchParen.
func thisFindRuleBlock(content, rule, name string) (string, error) {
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
				return "", fmt.Errorf("MODULE.bazel: unterminated string before %s block %q", rule, name)
			}
			i = n
			continue
		}
		if thisIdentAt(content, i, rule) {
			j := i + len(rule)
			for j < len(content) && (content[j] == ' ' || content[j] == '\t' ||
				content[j] == '\r' || content[j] == '\n') {
				j++
			}
			if j < len(content) && content[j] == '(' {
				close, ok := thisMatchParen(content, j)
				if !ok {
					return "", fmt.Errorf("MODULE.bazel: unbalanced parentheses in %s near %q", rule, content[i:])
				}
				block := content[j+1 : close]
				if thisArchiveAttrEquals(block, "name", name) {
					return block, nil
				}
				i = close + 1
				continue
			}
		}
		i++
	}
	return "", fmt.Errorf("MODULE.bazel: no %s block named %q", rule, name)
}

// thisMatchParen returns the index of the ')' matching the '(' at s[open],
// skipping parentheses inside comments and string literals.
func thisMatchParen(s string, open int) (int, bool) {
	depth := 0
	for i := open; i < len(s); {
		switch s[i] {
		case '#':
			for i < len(s) && s[i] != '\n' {
				i++
			}
		case '"', '\'':
			n, ok := thisSkipString(s, i)
			if !ok {
				return 0, false
			}
			i = n
		case '(':
			depth++
			i++
		case ')':
			depth--
			if depth == 0 {
				return i, true
			}
			i++
		default:
			i++
		}
	}
	return 0, false
}

// thisFindArchiveBlock returns the parenthesised body of the http_archive rule
// whose name attribute equals name.
func thisFindArchiveBlock(content, name string) (string, error) {
	return thisFindRuleBlock(content, "http_archive", name)
}

// thisArchiveAttrEquals reports whether block has a top-level `key = "value"`
// attribute matching value.
func thisArchiveAttrEquals(block, key, value string) bool {
	got, ok := thisArchiveAttr(block, key)
	return ok && got == value
}

// thisArchiveAttr extracts a quoted `key = "..."` attribute from a rule body.
// It walks token-aware, skipping comments and string literals (so a `key` inside
// the build_file_content heredoc is not matched), requires an identifier
// boundary so `name` does not match `strip_prefix`, and returns false for
// non-string values (e.g. the `files = { ... }` map).
func thisArchiveAttr(block, key string) (string, bool) {
	for i := 0; i < len(block); {
		switch block[i] {
		case '#':
			for i < len(block) && block[i] != '\n' {
				i++
			}
			continue
		case '"', '\'':
			n, ok := thisSkipString(block, i)
			if !ok {
				return "", false
			}
			i = n
			continue
		}
		if thisIdentAt(block, i, key) {
			rest := strings.TrimLeft(block[i+len(key):], " \t\r\n")
			if strings.HasPrefix(rest, "=") {
				rest = strings.TrimLeft(rest[1:], " \t\r\n")
				return thisStringValue(rest)
			}
		}
		i++
	}
	return "", false
}

// thisIdentAt reports whether s[i:] begins with key as a whole identifier
// (neither neighbour is an identifier byte).
func thisIdentAt(s string, i int, key string) bool {
	if !strings.HasPrefix(s[i:], key) {
		return false
	}
	if i > 0 && thisIsIdentByte(s[i-1]) {
		return false
	}
	end := i + len(key)
	return end >= len(s) || !thisIsIdentByte(s[end])
}

// thisStringValue parses a leading single- or double-quoted string literal and
// returns its raw contents (no unescaping; pin values never contain escapes).
func thisStringValue(s string) (string, bool) {
	if len(s) == 0 || (s[0] != '"' && s[0] != '\'') {
		return "", false
	}
	n, ok := thisSkipString(s, 0)
	if !ok {
		return "", false
	}
	return s[1 : n-1], true
}

// thisSkipString returns the index just past the string literal beginning at
// s[i] (single, double, or triple quoted), or false if it is unterminated.
func thisSkipString(s string, i int) (int, bool) {
	q := s[i]
	if i+2 < len(s) && s[i+1] == q && s[i+2] == q {
		i += 3
		for i+2 < len(s) {
			if s[i] == q && s[i+1] == q && s[i+2] == q {
				return i + 3, true
			}
			if s[i] == '\\' {
				i += 2
				continue
			}
			i++
		}
		return len(s), false
	}
	i++
	for i < len(s) {
		if s[i] == '\\' {
			i += 2
			continue
		}
		if s[i] == q {
			return i + 1, true
		}
		i++
	}
	return len(s), false
}

// thisBraceBlock returns the body of a `key = { ... }` map attribute.
func thisBraceBlock(block, key string) (string, bool) {
	for offset := 0; ; {
		idx := strings.Index(block[offset:], key)
		if idx < 0 {
			return "", false
		}
		start := offset + idx
		offset = start + len(key)
		if start > 0 && thisIsIdentByte(block[start-1]) {
			continue
		}
		rest := strings.TrimLeft(block[offset:], " \t")
		if !strings.HasPrefix(rest, "=") {
			continue
		}
		rest = strings.TrimLeft(rest[1:], " \t")
		if !strings.HasPrefix(rest, "{") {
			continue
		}
		depth := 0
		for i := 0; i < len(rest); i++ {
			switch rest[i] {
			case '{':
				depth++
			case '}':
				depth--
				if depth == 0 {
					return rest[1:i], true
				}
			}
		}
		return "", false
	}
}

// thisMapValue extracts the quoted value from a `"key": "value"` map entry.
func thisMapValue(body, key string) (string, bool) {
	needle := `"` + key + `"`
	idx := strings.Index(body, needle)
	if idx < 0 {
		return "", false
	}
	rest := strings.TrimLeft(body[idx+len(needle):], " \t")
	if !strings.HasPrefix(rest, ":") {
		return "", false
	}
	rest = strings.TrimLeft(rest[1:], " \t")
	if !strings.HasPrefix(rest, `"`) {
		return "", false
	}
	end := strings.IndexByte(rest[1:], '"')
	if end < 0 {
		return "", false
	}
	return rest[1 : 1+end], true
}

func thisIsIdentByte(b byte) bool {
	return b == '_' || b == '.' || b == '-' ||
		(b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9')
}

// thisReadArchivePin loads third_party/<lib>/pin.json.
func thisReadArchivePin(path string) (thisThirdPartyArchivePin, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return thisThirdPartyArchivePin{}, fmt.Errorf("read %s: %w", path, err)
	}
	var pin thisThirdPartyArchivePin
	if err := json.Unmarshal(data, &pin); err != nil {
		return thisThirdPartyArchivePin{}, fmt.Errorf("parse %s: %w", path, err)
	}
	if pin.Name == "" || pin.Version == "" || pin.Upstream == "" || pin.Sha256 == "" {
		return thisThirdPartyArchivePin{}, fmt.Errorf("%s: incomplete pin (name/version/upstream/sha256 required)", path)
	}
	return pin, nil
}

// thisLibavOverlayFiles is the exact 11-file per-arch configure tree overlaid
// into @libav. Both amd64 and arm64 trees are required.
var thisLibavOverlayFiles = []string{
	"config.h",
	"config_components.h",
	"libavutil/avconfig.h",
	"libavutil/ffversion.h",
	"libavcodec/codec_list.c",
	"libavcodec/bsf_list.c",
	"libavcodec/parser_list.c",
	"libavformat/demuxer_list.c",
	"libavformat/muxer_list.c",
	"libavformat/protocol_list.c",
	"libavfilter/filter_list.c",
}

// TestLibavOverlays is the drift guard for the 22-entry @libav overlay map that
// moved from MODULE.bazel into third_party/libav/overlays.bzl. MODULE.bazel
// wires the libav_archive repo rule (which consumes LIBAV_OVERLAYS); the map
// must carry both complete per-arch trees with labels whose files exist.
func TestLibavOverlays(t *testing.T) {
	root, err := repoRoot()
	if err != nil {
		t.Fatalf("resolve repository root: %v", err)
	}

	moduleData, err := os.ReadFile(filepath.Join(root, "MODULE.bazel"))
	if err != nil {
		t.Fatalf("read MODULE.bazel: %v", err)
	}
	module := string(moduleData)

	// MODULE.bazel cannot `load` a dict, so the wrapper repo rule in
	// overlays.bzl consumes LIBAV_OVERLAYS. Assert the wiring and that the
	// inline files map is really gone.
	wantRepoRule := `libav_archive = use_repo_rule("//third_party/libav:overlays.bzl", "libav_archive")`
	if !strings.Contains(module, wantRepoRule) {
		t.Errorf("MODULE.bazel is missing %s", wantRepoRule)
	}

	block, err := thisFindRuleBlock(module, "libav_archive", "libav")
	if err != nil {
		t.Fatalf("%v", err)
	}
	if _, ok := thisBraceBlock(block, "files"); ok {
		t.Errorf("libav_archive(\"libav\") still has an inline files map; it must live in overlays.bzl")
	}

	// The wrapper call must keep the build file and the one source patch that
	// make @libav reproduce the shipped configure contract.
	const wantBuildFile = "//third_party/libav:BUILD.libav"
	gotBuildFile, ok := thisArchiveAttr(block, "build_file")
	if !ok || gotBuildFile != wantBuildFile {
		t.Errorf("libav_archive(\"libav\") build_file = %q (present=%v), want %q", gotBuildFile, ok, wantBuildFile)
	}
	const wantPatch = "//third_party/libav:patches/fdk_aac_include.patch"
	if !strings.Contains(block, `"`+wantPatch+`"`) {
		t.Errorf("libav_archive(\"libav\") patches is missing %q", wantPatch)
	}
	if !strings.Contains(block, "patch_strip = 1") {
		t.Errorf("libav_archive(\"libav\") must set patch_strip = 1 for %q", wantPatch)
	}

	overlaysData, err := os.ReadFile(filepath.Join(root, "third_party", "libav", "overlays.bzl"))
	if err != nil {
		t.Fatalf("read overlays.bzl: %v", err)
	}
	overlaysSource := string(overlaysData)
	body, ok := thisBraceBlock(overlaysSource, "LIBAV_OVERLAYS")
	if !ok {
		t.Fatalf("third_party/libav/overlays.bzl has no LIBAV_OVERLAYS map")
	}

	// The rule implementation must actually consume the map (not just declare
	// it), and must declare the attrs the MODULE.bazel call passes. Deleting
	// the loop or an attr would otherwise leave this guard green.
	for _, want := range []string{
		"LIBAV_OVERLAYS.items()",
		"ctx.file",
		"ctx.read",
		`"build_file": attr.label`,
		`"patches": attr.label_list`,
		`"patch_strip": attr.int`,
	} {
		if !strings.Contains(overlaysSource, want) {
			t.Errorf("third_party/libav/overlays.bzl is missing %q", want)
		}
	}

	for _, arch := range []string{"amd64", "arm64"} {
		for _, file := range thisLibavOverlayFiles {
			key := "gen/" + arch + "/" + file
			got, ok := thisMapValue(body, key)
			if !ok {
				t.Errorf("LIBAV_OVERLAYS is missing %q", key)
				continue
			}
			wantLabel := "//third_party/libav:" + key
			if got != wantLabel {
				t.Errorf("LIBAV_OVERLAYS[%q] = %q, want %q", key, got, wantLabel)
				continue
			}
			path := filepath.Join(root, "third_party", "libav", filepath.FromSlash(key))
			if _, err := os.Stat(path); err != nil {
				t.Errorf("LIBAV_OVERLAYS[%q] label points at missing file: %v", key, err)
			}
		}
	}
}
