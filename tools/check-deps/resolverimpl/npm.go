package resolverimpl

import (
	"encoding/json"
	"errors"
	"net/url"
	"strings"

	"strimserver-check-deps/common"
)

// npm registry client. Used for vendored npm packages pinned by tarball URL
// (e.g. third_party/esbuild and third_party/opencode-plugin-sdk).

type npmLatestResponse struct {
	Version string `json:"version"`
}

// NpmPackageFromRegistryURL extracts the npm package name from an npm registry
// tarball URL, returning "" for any non-registry URL or malformed path. It
// accepts both unscoped archives (https://registry.npmjs.org/esbuild/-/...)
// and scoped archives (https://registry.npmjs.org/@scope/pkg/-/...).
func NpmPackageFromRegistryURL(rawURL string) string {
	u, err := url.Parse(rawURL)
	if err != nil || u.Scheme != "https" || u.Host != "registry.npmjs.org" {
		return ""
	}
	path := strings.TrimPrefix(u.Path, "/")
	pkg, archive, ok := strings.Cut(path, "/-/")
	if !ok || pkg == "" || archive == "" || !strings.HasSuffix(archive, ".tgz") {
		return ""
	}
	parts := strings.Split(pkg, "/")
	if len(parts) == 1 {
		if strings.HasPrefix(parts[0], "@") {
			return ""
		}
		return parts[0]
	}
	if len(parts) == 2 && strings.HasPrefix(parts[0], "@") && parts[0] != "@" && parts[1] != "" {
		return pkg
	}
	return ""
}

// parseNpmLatest extracts the latest published version from the npm registry
// /<package>/latest response. A malformed body or missing version is an error,
// never a silent empty version.
func parseNpmLatest(data []byte) (string, error) {
	var resp npmLatestResponse
	if err := json.Unmarshal(data, &resp); err != nil {
		return "", err
	}
	if resp.Version == "" {
		return "", errors.New("npm registry response has no version")
	}
	return resp.Version, nil
}

// NpmResolve fetches the latest published version of the npm package named by
// dep.Source's registry tarball URL. Scoped package names are path-escaped
// (the slash becomes %2F), matching the registry's documented endpoint.
func NpmResolve(f *common.Fetcher) common.Resolver {
	return func(dep common.Dependency) common.VersionInfo {
		pkg := NpmPackageFromRegistryURL(dep.Source)
		if pkg == "" {
			return common.VersionInfo{Err: errors.New("not an npm registry archive URL: " + dep.Source)}
		}
		return fetchAndParse(f, "https://registry.npmjs.org/"+url.PathEscape(pkg)+"/latest", parseNpmLatest)
	}
}
