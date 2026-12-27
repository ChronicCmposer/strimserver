package deploytest

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestScenarioRoundTripAndDefaults(t *testing.T) {
	scenario := Scenario{
		Version: ScenarioVersion,
		Responses: map[string]Response{
			"aws": {ExitCode: 0, Stdout: "{\"ok\":true}\n"},
		},
		ResponseRules: []ResponseRule{
			{Command: "systemctl", ArgsPrefix: []string{"restart"}, ArgsSuffix: []string{"demo.service"}, Response: Response{ExitCode: 3, Stderr: "boom\n"}},
		},
		Systemctl: &SystemctlScenario{
			Units:       map[string]SystemctlUnit{"demo.service": {Exists: true, Active: true, Enabled: true}},
			BlockStarts: []string{"blocked.service"},
		},
		Sysroot: "/tmp/sysroot",
		Ctr:     &CtrScenario{FailImportImages: []string{"strimserver"}, ImportBarrier: 2, BlockImports: []string{"blocked"}, ImportRefs: map[string]string{"strimserver": "docker.io/library/unrelated-image:latest"}},
		Nvidia:  &NvidiaScenario{DriverVersion: "610.0.0", ComputeCap: "7.5", CDIOutput: "{\"cdiVersion\":\"0.7.0\"}\n", LoadedModules: []string{"nvidia"}},
		Uname:   &UnameScenario{Machine: "aarch64", Release: "6.1.0-test"},
		IMDS:    &IMDSScenario{Token: "tok-123", PublicIP: "203.0.113.10", InstanceType: "g4dn.xlarge"},
	}
	data, err := MarshalScenario(scenario)
	if err != nil {
		t.Fatalf("MarshalScenario: %v", err)
	}
	decoded, err := UnmarshalScenario(data)
	if err != nil {
		t.Fatalf("UnmarshalScenario: %v", err)
	}
	if decoded.Version != ScenarioVersion {
		t.Fatalf("version = %d, want %d", decoded.Version, ScenarioVersion)
	}
	if got := decoded.Responses["aws"]; got.Stdout != scenario.Responses["aws"].Stdout {
		t.Fatalf("aws response = %+v", got)
	}
	if got := decoded.ResponseRules[0].Response; got.ExitCode != 3 || got.Stderr != "boom\n" {
		t.Fatalf("rule response = %+v", got)
	}
	if suffix := decoded.ResponseRules[0].ArgsSuffix; len(suffix) != 1 || suffix[0] != "demo.service" {
		t.Fatalf("rule suffix = %v", suffix)
	}
	if unit := decoded.Systemctl.Units["demo.service"]; !unit.Exists || !unit.Active || !unit.Enabled {
		t.Fatalf("unit = %+v", unit)
	}
	if len(decoded.Systemctl.BlockStarts) != 1 || decoded.Systemctl.BlockStarts[0] != "blocked.service" {
		t.Fatalf("block_starts = %v", decoded.Systemctl.BlockStarts)
	}
	if decoded.Sysroot != "/tmp/sysroot" || decoded.Ctr == nil || decoded.Ctr.ImportBarrier != 2 || len(decoded.Ctr.FailImportImages) != 1 || decoded.Ctr.FailImportImages[0] != "strimserver" {
		t.Fatalf("sysroot/ctr = %q/%+v", decoded.Sysroot, decoded.Ctr)
	}
	if len(decoded.Ctr.BlockImports) != 1 || decoded.Ctr.BlockImports[0] != "blocked" {
		t.Fatalf("block_imports = %v", decoded.Ctr.BlockImports)
	}
	if ref := decoded.Ctr.ImportRefs["strimserver"]; ref != "docker.io/library/unrelated-image:latest" {
		t.Fatalf("import_refs = %v", decoded.Ctr.ImportRefs)
	}
	if decoded.Nvidia == nil || decoded.Nvidia.DriverVersion != "610.0.0" || decoded.Nvidia.ComputeCap != "7.5" || decoded.Nvidia.CDIOutput != "{\"cdiVersion\":\"0.7.0\"}\n" {
		t.Fatalf("nvidia = %+v", decoded.Nvidia)
	}
	if len(decoded.Nvidia.LoadedModules) != 1 || decoded.Nvidia.LoadedModules[0] != "nvidia" {
		t.Fatalf("loaded_modules = %v", decoded.Nvidia.LoadedModules)
	}
	if decoded.Uname == nil || decoded.Uname.Machine != "aarch64" || decoded.Uname.Release != "6.1.0-test" {
		t.Fatalf("uname = %+v", decoded.Uname)
	}
	if decoded.IMDS == nil || decoded.IMDS.Token != "tok-123" || decoded.IMDS.PublicIP != "203.0.113.10" || decoded.IMDS.InstanceType != "g4dn.xlarge" {
		t.Fatalf("imds = %+v", decoded.IMDS)
	}
	defaulted, err := MarshalScenario(Scenario{})
	if err != nil {
		t.Fatalf("MarshalScenario default: %v", err)
	}
	if !strings.Contains(string(defaulted), "\"version\": 1") {
		t.Fatalf("defaulted scenario missing version: %s", defaulted)
	}
}

func TestScenarioValidationRejectsBadInput(t *testing.T) {
	cases := []struct {
		name string
		data string
	}{
		{name: "missing version", data: `{}`},
		{name: "wrong version", data: `{"version":2}`},
		{name: "unknown field", data: `{"version":1,"extra":true}`},
		{name: "trailing data", data: `{"version":1}{"version":1}`},
		{name: "exit range", data: `{"version":1,"responses":{"aws":{"exit_code":300}}}`},
		{name: "empty rule command", data: `{"version":1,"response_rules":[{"command":"","response":{"exit_code":1}}]}`},
		{name: "rule exit range", data: `{"version":1,"response_rules":[{"command":"aws","response":{"exit_code":-1}}]}`},
		{name: "empty unit", data: `{"version":1,"systemctl":{"units":{"":{}}}}`},
		{name: "relative sysroot", data: `{"version":1,"sysroot":"relative/path"}`},
		{name: "empty ctr fail image", data: `{"version":1,"ctr":{"fail_import_images":[""]}}`},
		{name: "negative ctr barrier", data: `{"version":1,"ctr":{"import_barrier":-1}}`},
		{name: "multiline uname machine", data: `{"version":1,"uname":{"machine":"x86_64\ny"}}`},
		{name: "multiline nvidia driver", data: `{"version":1,"nvidia":{"driver_version":"620.70.06\n"}}`},
		{name: "multiline compute cap", data: `{"version":1,"nvidia":{"compute_cap":"7.5\n"}}`},
		{name: "nul uname release", data: `{"version":1,"uname":{"release":"6.1\u0000"}}`},
		{name: "empty systemctl block start", data: `{"version":1,"systemctl":{"block_starts":[""]}}`},
		{name: "empty ctr block import", data: `{"version":1,"ctr":{"block_imports":[""]}}`},
		{name: "empty ctr import ref key", data: `{"version":1,"ctr":{"import_refs":{"":"docker.io/library/x:latest"}}}`},
		{name: "empty ctr import ref value", data: `{"version":1,"ctr":{"import_refs":{"strimserver":""}}}`},
		{name: "multiline ctr import ref", data: `{"version":1,"ctr":{"import_refs":{"strimserver":"docker.io/library/x:latest\ny"}}}`},
		{name: "multiline imds public ip", data: `{"version":1,"imds":{"public_ip":"1.2.3.4\n"}}`},
		{name: "multiline imds token", data: `{"version":1,"imds":{"token":"tok\n"}}`},
		{name: "empty nvidia loaded module", data: `{"version":1,"nvidia":{"loaded_modules":[""]}}`},
		{name: "multiline nvidia loaded module", data: `{"version":1,"nvidia":{"loaded_modules":["nvidia\n"]}}`},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := UnmarshalScenario([]byte(tc.data)); err == nil {
				t.Fatalf("UnmarshalScenario(%s) succeeded, want error", tc.data)
			}
		})
	}
}

func TestScenarioFileWritesAtomically(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "scenario.json")
	if err := WriteScenarioFile(path, Scenario{Responses: map[string]Response{"aws": {Stdout: "one\n"}}}); err != nil {
		t.Fatalf("WriteScenarioFile: %v", err)
	}
	if err := WriteScenarioFile(path, Scenario{Responses: map[string]Response{"aws": {Stdout: "two\n"}}}); err != nil {
		t.Fatalf("WriteScenarioFile second: %v", err)
	}
	scenario, err := ReadScenarioFile(path)
	if err != nil {
		t.Fatalf("ReadScenarioFile: %v", err)
	}
	if got := scenario.Responses["aws"].Stdout; got != "two\n" {
		t.Fatalf("stdout = %q", got)
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if strings.HasPrefix(entry.Name(), ".scenario-") {
			t.Fatalf("leftover scenario temp file %s", entry.Name())
		}
	}
}
