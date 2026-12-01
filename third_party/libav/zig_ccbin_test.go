package main

import "testing"

func TestIsVersionProbe(t *testing.T) {
	cases := []struct {
		name string
		args []string
		want bool
	}{
		{"version", []string{"--version"}, true},
		{"dumpversion", []string{"-dumpversion"}, true},
		{"dumpmachine", []string{"-dumpmachine"}, true},
		{"preprocess", []string{"-E", "-x", "c", "-"}, false},
		{"empty", nil, false},
		{"probe among other args", []string{"-E", "--version"}, true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := isVersionProbe(tc.args); got != tc.want {
				t.Fatalf("isVersionProbe(%v) = %v, want %v", tc.args, got, tc.want)
			}
		})
	}
}

func TestProbeSafeTriple(t *testing.T) {
	cases := []struct {
		triple string
		want   string
	}{
		{arm64Triple, "aarch64-linux-gnu"},
		{amd64Triple, "x86_64-linux-gnu"},
		{"custom-linux-gnu.2.39", "custom-linux-gnu"},
		{"aarch64-linux-musl", "aarch64-linux-musl"},
	}
	for _, tc := range cases {
		t.Run(tc.triple, func(t *testing.T) {
			if got := probeSafeTriple(tc.triple); got != tc.want {
				t.Fatalf("probeSafeTriple(%q) = %q, want %q", tc.triple, got, tc.want)
			}
		})
	}
}

func TestSelectTriple(t *testing.T) {
	cases := []struct {
		name     string
		goarch   string
		args     []string
		override string
		want     string
		wantErr  bool
	}{
		{"arm64 preprocess keeps suffix", "arm64", []string{"-E"}, "", arm64Triple, false},
		{"amd64 preprocess keeps suffix", "amd64", []string{"-E"}, "", amd64Triple, false},
		{"arm64 version probe drops suffix", "arm64", []string{"--version"}, "", "aarch64-linux-gnu", false},
		{"amd64 dumpmachine drops suffix", "amd64", []string{"-dumpmachine"}, "", "x86_64-linux-gnu", false},
		{"override wins", "arm64", []string{"-E"}, "custom-linux-gnu.9.9", "custom-linux-gnu.9.9", false},
		{"override stripped for probe", "arm64", []string{"-dumpversion"}, arm64Triple, "aarch64-linux-gnu", false},
		{"override with other glibc suffix stripped", "arm64", []string{"-dumpversion"}, "custom-linux-gnu.2.39", "custom-linux-gnu", false},
		{"override bypasses unknown goarch", "riscv64", []string{"-E"}, amd64Triple, amd64Triple, false},
		{"unknown goarch fails loud", "riscv64", []string{"-E"}, "", "", true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got, err := selectTriple(tc.goarch, tc.args, tc.override)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("selectTriple(%q, %v, %q) = %q, want error", tc.goarch, tc.args, tc.override, got)
				}
				return
			}
			if err != nil {
				t.Fatalf("selectTriple(%q, %v, %q) unexpected error: %v", tc.goarch, tc.args, tc.override, err)
			}
			if got != tc.want {
				t.Fatalf("selectTriple(%q, %v, %q) = %q, want %q", tc.goarch, tc.args, tc.override, got, tc.want)
			}
		})
	}
}
