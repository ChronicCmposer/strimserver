package resolverimpl

import (
	"net/http"
	"net/http/httptest"
	"testing"

	"strimserver-check-deps/common"
)

// TestCratesNameFromSource pins the archive-URL parser for the managed Rust
// crates, which carry crates.io archive URLs rather than owner/repo sources.
func TestCratesNameFromSource(t *testing.T) {
	cases := []struct {
		source  string
		want    string
		wantErr bool
	}{
		{"https://static.crates.io/crates/syn/syn-2.0.119.crate", "syn", false},
		{"https://static.crates.io/crates/signal-hook/signal-hook-0.3.18.crate", "signal-hook", false},
		{"https://example.com/foo.tar.gz", "", true},
		{"", "", true},
	}
	for _, tc := range cases {
		got, err := cratesNameFromSource(tc.source)
		if tc.wantErr {
			if err == nil {
				t.Errorf("cratesNameFromSource(%q): want error, got %q", tc.source, got)
			}
			continue
		}
		if err != nil {
			t.Errorf("cratesNameFromSource(%q): %v", tc.source, err)
			continue
		}
		if got != tc.want {
			t.Errorf("cratesNameFromSource(%q) = %q, want %q", tc.source, got, tc.want)
		}
	}
}

// TestParseCratesResponse picks the newest non-yanked version and records the
// yanked set; a response with only yanked versions is an error.
func TestParseCratesResponse(t *testing.T) {
	const body = `{"crate":{"max_version":"1.0.19"},"versions":[
		{"num":"1.0.19","yanked":false},
		{"num":"1.0.18","yanked":true}
	]}`
	latest, yanked, err := parseCratesResponse([]byte(body))
	if err != nil {
		t.Fatalf("parseCratesResponse: %v", err)
	}
	if latest != "1.0.19" {
		t.Errorf("latest = %q, want 1.0.19", latest)
	}
	if !yanked["1.0.18"] {
		t.Errorf("yanked set = %v, want 1.0.18 marked", yanked)
	}

	if _, _, err := parseCratesResponse([]byte(`{"crate":{},"versions":[{"num":"1.0.0","yanked":true}]}`)); err == nil {
		t.Error("parseCratesResponse with only yanked versions should error")
	}
}

// TestParseCratesResponseConstrained pins the max-major ceiling: syn2 (max 2)
// must select the newest 2.x even though syn 3.x is newer and non-yanked, while
// an unconstrained resolve still reports the newest version.
func TestParseCratesResponseConstrained(t *testing.T) {
	const body = `{"crate":{"max_version":"3.0.10"},"versions":[
		{"num":"3.0.10","yanked":false},
		{"num":"3.0.9","yanked":true},
		{"num":"2.0.119","yanked":false},
		{"num":"2.0.118","yanked":false}
	]}`

	latest, yanked, err := parseCratesResponseConstrained([]byte(body), 2)
	if err != nil {
		t.Fatalf("parseCratesResponseConstrained: %v", err)
	}
	if latest != "2.0.119" {
		t.Errorf("constrained latest = %q, want 2.0.119", latest)
	}
	if !yanked["3.0.9"] {
		t.Errorf("yanked set = %v, want 3.0.9 marked", yanked)
	}

	unconstrained, _, err := parseCratesResponseConstrained([]byte(body), 0)
	if err != nil {
		t.Fatalf("parseCratesResponseConstrained unconstrained: %v", err)
	}
	if unconstrained != "3.0.10" {
		t.Errorf("unconstrained latest = %q, want 3.0.10", unconstrained)
	}

	if _, _, err := parseCratesResponseConstrained([]byte(`{"crate":{"max_version":"3.0.10"},"versions":[{"num":"3.0.10","yanked":false}]}`), 2); err == nil {
		t.Error("constrained parse with no version <= max major should error")
	}
}

// TestCratesResolveHonorsMaxMajor exercises the network wrapper against a
// fixture: the syn2 dependency carries MaxMajor=2, so the resolver reports the
// newest 2.x rather than the newer 3.x.
func TestCratesResolveHonorsMaxMajor(t *testing.T) {
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/crates/syn" {
			http.NotFound(w, r)
			return
		}
		w.Write([]byte(`{"crate":{"max_version":"3.0.10"},"versions":[
			{"num":"3.0.10","yanked":false},
			{"num":"2.0.119","yanked":false}
		]}`))
	}))
	defer ts.Close()

	f := newResolversTestFetcher(ts)
	vi := CratesResolve(f)(common.Dependency{
		Category: common.CategoryToolBinary,
		Name:     "syn2",
		Version:  "2.0.119",
		Source:   "https://static.crates.io/crates/syn/syn-2.0.119.crate",
		MaxMajor: 2,
	})
	if vi.Err != nil {
		t.Fatalf("CratesResolve: %v", vi.Err)
	}
	if vi.Version != "2.0.119" {
		t.Errorf("CratesResolve version = %q, want 2.0.119", vi.Version)
	}

	vi = CratesResolve(f)(common.Dependency{
		Category: common.CategoryToolBinary,
		Name:     "syn3",
		Version:  "3.0.10",
		Source:   "https://static.crates.io/crates/syn/syn-3.0.10.crate",
		MaxMajor: 3,
	})
	if vi.Err != nil {
		t.Fatalf("CratesResolve syn3: %v", vi.Err)
	}
	if vi.Version != "3.0.10" {
		t.Errorf("CratesResolve syn3 version = %q, want 3.0.10", vi.Version)
	}
}
