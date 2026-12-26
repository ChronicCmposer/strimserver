package resolverimpl

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"strimserver-check-deps/common"
)

// TestNpmPackageFromRegistryURL proves scoped and unscoped npm tarball URLs map
// back to their package names and every non-registry or malformed URL is
// rejected.
func TestNpmPackageFromRegistryURL(t *testing.T) {
	cases := []struct {
		url  string
		want string
	}{
		{
			"https://registry.npmjs.org/esbuild/-/esbuild-0.28.2.tgz",
			"esbuild",
		},
		{
			"https://registry.npmjs.org/@opencode/plugin/-/plugin-2.6.7.tgz",
			"@opencode/plugin",
		},
		{"https://github.com/evanw/esbuild/archive/refs/tags/0.28.2.tar.gz", ""},
		{"http://registry.npmjs.org/esbuild/-/esbuild-0.28.2.tgz", ""},
		{"https://registry.npmjs.org/esbuild/esbuild-0.28.2.tgz", ""},
		{"https://registry.npmjs.org/@opencode/-/plugin-2.6.7.tgz", ""},
		{"https://registry.npmjs.org/esbuild/-/esbuild-0.28.2.zip", ""},
		{"", ""},
	}
	for _, tc := range cases {
		if got := NpmPackageFromRegistryURL(tc.url); got != tc.want {
			t.Errorf("NpmPackageFromRegistryURL(%q) = %q, want %q", tc.url, got, tc.want)
		}
	}
}

// TestParseNpmLatest pins the pure response parser: the latest version is read
// from the /latest endpoint, and a missing version or malformed body errors.
func TestParseNpmLatest(t *testing.T) {
	version, err := parseNpmLatest([]byte(`{"name":"esbuild","version":"0.28.2"}`))
	if err != nil {
		t.Fatalf("parseNpmLatest: %v", err)
	}
	if version != "0.28.2" {
		t.Errorf("parseNpmLatest version = %q, want 0.28.2", version)
	}
	if _, err := parseNpmLatest([]byte(`{"name":"esbuild"}`)); err == nil || !strings.Contains(err.Error(), "no version") {
		t.Errorf("missing version should error, got %v", err)
	}
	if _, err := parseNpmLatest([]byte(`not json`)); err == nil {
		t.Error("malformed body should error")
	}
}

// TestNpmResolveHostRewrite exercises the network wrapper for a scoped package:
// the path-escaped package endpoint is requested and its latest version is
// returned. The host is rewritten to the httptest server by the shared fetcher.
func TestNpmResolveHostRewrite(t *testing.T) {
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.Contains(r.URL.Path, "opencode") || !strings.HasSuffix(r.URL.Path, "/latest") {
			http.NotFound(w, r)
			return
		}
		w.Write([]byte(`{"name":"@opencode/plugin","version":"2.6.7"}`))
	}))
	defer ts.Close()

	f := newResolversTestFetcher(ts)
	vi := NpmResolve(f)(common.Dependency{
		Category: common.CategoryToolBinary,
		Name:     "@opencode/plugin",
		Version:  "2.6.7",
		Source:   "https://registry.npmjs.org/@opencode/plugin/-/plugin-2.6.7.tgz",
	})
	if vi.Err != nil {
		t.Fatalf("NpmResolve: %v", vi.Err)
	}
	if vi.Version != "2.6.7" {
		t.Errorf("NpmResolve version = %q, want 2.6.7", vi.Version)
	}
}
