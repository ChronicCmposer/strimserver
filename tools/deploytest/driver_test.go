package deploytest

import "testing"

func driverTestStringPtr(value string) *string {
	return &value
}

func TestDriverRPMNevraFormatsEpochReleaseAndArch(t *testing.T) {
	rpm := driverRPM{Name: "nvidia-open", Epoch: "3", Version: "620.70.06", Release: "1.el9", Arch: "x86_64"}
	if got, want := rpm.nevra(), "nvidia-open-3:620.70.06-1.el9.x86_64"; got != want {
		t.Fatalf("nevra=%q want %q", got, want)
	}
	noEpoch := driverRPM{Name: "nvidia-open", Version: "620.70.06", Release: "1.amzn2023", Arch: "noarch"}
	if got, want := noEpoch.nevra(), "nvidia-open-620.70.06-1.amzn2023.noarch"; got != want {
		t.Fatalf("nevra=%q want %q", got, want)
	}
}

func TestDriverRPMFilenameParsing(t *testing.T) {
	cases := []struct {
		base string
		want driverRPM
	}{
		{
			base: "nvidia-driver-620.70.06-1.el9.x86_64.rpm",
			want: driverRPM{Name: "nvidia-driver", Version: "620.70.06", Release: "1.el9", Arch: "x86_64"},
		},
		{
			base: "nvidia-open-3:620.70.06-1.el9.x86_64.rpm",
			want: driverRPM{Name: "nvidia-open", Epoch: "3", Version: "620.70.06", Release: "1.el9", Arch: "x86_64"},
		},
		{
			base: "nvidia-driver-selinux-0.1-3.el9.noarch.rpm",
			want: driverRPM{Name: "nvidia-driver-selinux", Version: "0.1", Release: "3.el9", Arch: "noarch"},
		},
	}
	for _, testCase := range cases {
		if got := parseRPMFilename(testCase.base); got != testCase.want {
			t.Errorf("parseRPMFilename(%q)=%+v want %+v", testCase.base, got, testCase.want)
		}
	}
}

func TestDriverRPMFormatReplacement(t *testing.T) {
	rpm := driverRPM{Name: "nvidia-open", Epoch: "3", Version: "620.70.06", Release: "1.el9", Arch: "x86_64"}
	format := `%{NAME} %{version} %{RELEASE} %{ARCH} %{EPOCH} %{nevra}\n`
	want := "nvidia-open 620.70.06 1.el9 x86_64 3 nvidia-open-3:620.70.06-1.el9.x86_64\n"
	if got := replaceRPMFormat(format, rpm); got != want {
		t.Fatalf("format=%q want %q", got, want)
	}
}

func TestDriverRPMHeaderOverrideAppliesOnlyNamedBasename(t *testing.T) {
	scenario := DriverScenario{
		RPMHeaderOverrides: map[string]RPMHeaderOverride{
			"a.rpm": {Name: driverTestStringPtr("override"), Version: driverTestStringPtr("619.0.0"), ExitCode: 2},
		},
	}
	base := driverRPM{Name: "nvidia-driver", Version: "620.70.06", Release: "1.el9", Arch: "x86_64"}
	if got, rc := driverRPMHeaderOverride(scenario, base, "b.rpm"); got != base || rc != 0 {
		t.Fatalf("unexpected override for other file: %+v rc=%d", got, rc)
	}
	got, rc := driverRPMHeaderOverride(scenario, base, "a.rpm")
	if rc != 2 || got.Name != "override" || got.Version != "619.0.0" || got.Release != base.Release || got.Arch != base.Arch {
		t.Fatalf("override=%+v rc=%d", got, rc)
	}
}

func TestDriverDNFArgumentParsing(t *testing.T) {
	subcmd, positionals, destdir, allowerasing, downloadonly, qf, arch := parseDNF([]string{
		"install", "-y", "--allowerasing", "--downloadonly", "--destdir", "/stage",
		"--setopt=metadata_expire=0", "--arch", "x86_64", "--qf", "%{name}", "pkg-a", "pkg-b",
	})
	if subcmd != "install" || !allowerasing || !downloadonly || destdir != "/stage" || qf != "%{name}" || arch != "x86_64" {
		t.Fatalf("subcmd=%q destdir=%q allowerasing=%v downloadonly=%v qf=%q arch=%q", subcmd, destdir, allowerasing, downloadonly, qf, arch)
	}
	if len(positionals) != 2 || positionals[0] != "pkg-a" || positionals[1] != "pkg-b" {
		t.Fatalf("positionals=%v", positionals)
	}
}

func TestDriverModprobeParsing(t *testing.T) {
	cases := []struct {
		args      []string
		removal   bool
		module    string
	}{
		{args: []string{"-r", "nvidia_drm"}, removal: true, module: "nvidia_drm"},
		{args: []string{"nvidia"}, removal: false, module: "nvidia"},
		{args: []string{"-a", "nvidia", "nvidia_modeset"}, removal: false, module: "nvidia"},
	}
	for _, testCase := range cases {
		removal, module := parseModprobe(testCase.args)
		if removal != testCase.removal || module != testCase.module {
			t.Errorf("parseModprobe(%v)=(%v,%q) want (%v,%q)", testCase.args, removal, module, testCase.removal, testCase.module)
		}
	}
}
