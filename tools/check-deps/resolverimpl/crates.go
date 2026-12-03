package resolverimpl

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"strconv"
	"strings"

	"strimserver-check-deps/common"
	"strimserver-check-deps/utilities"
)

// Crates.io JSON client. Used for the Rust crates vendored from
// third_party/rust/pins.json, whose Source is a static.crates.io archive URL.

type cratesVersion struct {
	Num    string `json:"num"`
	Yanked bool   `json:"yanked"`
}

type cratesResponse struct {
	Crate struct {
		MaxVersion string `json:"max_version"`
	} `json:"crate"`
	Versions []cratesVersion `json:"versions"`
}

// cratesNameFromSource extracts the crate name from a pinned crates.io archive
// URL of the form https://static.crates.io/crates/<name>/<name>-<version>.crate.
// Any other shape is an error, never a silently empty name.
func cratesNameFromSource(source string) (string, error) {
	parsed, err := url.Parse(source)
	if err != nil {
		return "", fmt.Errorf("parse crate source %q: %w", source, err)
	}
	parts := strings.Split(strings.Trim(parsed.Path, "/"), "/")
	if len(parts) < 3 || parts[0] != "crates" || parts[1] == "" {
		return "", fmt.Errorf("crate source %q is not a static.crates.io archive", source)
	}
	return parts[1], nil
}

// cratesMajor parses the leading major version of a semver string.
func cratesMajor(version string) (int, error) {
	major := strings.SplitN(version, ".", 2)[0]
	return strconv.Atoi(major)
}

// parseCratesResponse returns the newest non-yanked version plus the yanked
// set. It prefers the versions list (which carries yanked flags) and falls back
// to crate.max_version only when the list is absent.
func parseCratesResponse(data []byte) (string, map[string]bool, error) {
	return parseCratesResponseConstrained(data, 0)
}

// parseCratesResponseConstrained is parseCratesResponse with an optional
// max-major ceiling (0 = unconstrained). It models an intentional major split:
// a syn2 pin must resolve to the newest syn 2.x, never a breaking syn 3.x.
func parseCratesResponseConstrained(data []byte, maxMajor int) (string, map[string]bool, error) {
	var resp cratesResponse
	if err := json.Unmarshal(data, &resp); err != nil {
		return "", nil, err
	}
	yanked := make(map[string]bool, len(resp.Versions))
	latest := ""
	for _, version := range resp.Versions {
		if version.Yanked {
			yanked[version.Num] = true
			continue
		}
		if maxMajor > 0 {
			major, err := cratesMajor(version.Num)
			if err != nil || major > maxMajor {
				continue
			}
		}
		if latest == "" || utilities.CompareSemver(version.Num, latest) > 0 {
			latest = version.Num
		}
	}
	if latest == "" && resp.Crate.MaxVersion != "" {
		if maxMajor == 0 {
			latest = resp.Crate.MaxVersion
		} else if major, err := cratesMajor(resp.Crate.MaxVersion); err == nil && major <= maxMajor {
			latest = resp.Crate.MaxVersion
		}
	}
	if latest == "" {
		return "", yanked, errors.New("crates.io response has no non-yanked version within the allowed major version")
	}
	return latest, yanked, nil
}

// CratesResolve builds a resolver that fetches a crate's metadata from
// crates.io and reports the latest non-yanked version, flagging a yanked
// current pin as an informational note.
func CratesResolve(f *common.Fetcher) common.Resolver {
	return func(dep common.Dependency) common.VersionInfo {
		name, err := cratesNameFromSource(dep.Source)
		if err != nil {
			return common.VersionInfo{Err: err}
		}
		var yanked map[string]bool
		vi := fetchAndParse(f, "https://crates.io/api/v1/crates/"+url.PathEscape(name), func(data []byte) (string, error) {
			latest, yankedSet, err := parseCratesResponseConstrained(data, dep.MaxMajor)
			yanked = yankedSet
			return latest, err
		})
		if yanked[dep.Version] {
			vi.Infos = append(vi.Infos, "current version "+dep.Version+" is yanked on crates.io")
		}
		return vi
	}
}
