package deploytest

import (
	"strings"
	"testing"
)

func findingDetails(findings []AuditFinding, rule AuditRule) []string {
	var details []string
	for _, finding := range findings {
		if finding.Rule == rule {
			details = append(details, finding.Detail)
		}
	}
	return details
}

func TestAuditFindsAbsoluteHostExecutablesOnlyInLiveCode(t *testing.T) {
	content := `#!/usr/bin/env bash
/usr/bin/curl https://example.test
printf '/usr/bin/ignored\n'
# /usr/bin/commented
[[ -x /usr/sbin/tool ]]
`
	findings := AuditScript("script.sh", []byte(content), nil)
	details := findingDetails(findings, RuleAbsoluteHostExecutable)
	want := []string{"/usr/bin/curl", "/usr/sbin/tool"}
	if strings.Join(details, ",") != strings.Join(want, ",") {
		t.Fatalf("absolute findings = %v, want %v (all=%+v)", details, want, findings)
	}
	for _, finding := range findings {
		if finding.Rule == RuleHostToolAssumption {
			t.Fatalf("unexpected host tool finding: %+v", finding)
		}
	}
	allowlist := AuditAllowlist{
		{Path: "script.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/bin/curl"},
		{Path: "script.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/sbin/tool"},
	}
	if remaining := AuditScript("script.sh", []byte(content), allowlist); len(remaining) != 0 {
		t.Fatalf("allowlisted findings remain: %+v", remaining)
	}
}

func TestAuditFindsHostToolAssumptions(t *testing.T) {
	content := `#!/bin/bash
mysterytool --flag
systemctl start demo.service
aws s3 ls
deploy_helper "$@"
deploy_helper() {
  local value
  printf '%s\n' "$value"
}
out="$(mysterytwo foo)"
`
	findings := AuditScript("script.sh", []byte(content), nil)
	details := findingDetails(findings, RuleHostToolAssumption)
	want := []string{"mysterytool", "mysterytwo"}
	if strings.Join(details, ",") != strings.Join(want, ",") {
		t.Fatalf("host tool findings = %v, want %v (all=%+v)", details, want, findings)
	}
	allowlist := AuditAllowlist{{Path: "script.sh", Rule: RuleHostToolAssumption, Detail: "mysterytool"}}
	remaining := AuditScript("script.sh", []byte(content), allowlist)
	if strings.Join(findingDetails(remaining, RuleHostToolAssumption), ",") != "mysterytwo" {
		t.Fatalf("remaining after allowlist = %+v", remaining)
	}
}

func TestAuditAllowsShellFakeFunctionsAndSkipsHeredocsAndCasePatterns(t *testing.T) {
	content := `#!/bin/bash
set -euo pipefail
function helper() {
  systemctl is-active --quiet demo.service
  curl -fsS https://example.test
}
helper
case "$1" in
  --flag) printf 'x\n' ;;
  alpha|beta) printf 'y\n' ;;
esac
cat <<'EOF'
/usr/bin/awk
mystery
EOF
`
	findings := AuditScript("script.sh", []byte(content), nil)
	if len(findings) != 0 {
		t.Fatalf("unexpected findings: %+v", findings)
	}
}

func TestAuditAllowlistRequiresExactPathRuleAndDetail(t *testing.T) {
	content := "/usr/bin/curl https://example.test\nmysterytool\n"
	allowlist := AuditAllowlist{
		{Path: "other.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/bin/curl"},
		{Path: "script.sh", Rule: RuleHostToolAssumption, Detail: "/usr/bin/curl"},
		{Path: "script.sh", Rule: RuleAbsoluteHostExecutable, Detail: "mysterytool"},
	}
	findings := AuditScript("script.sh", []byte(content), allowlist)
	if len(findings) != 2 {
		t.Fatalf("findings = %+v, want 2", findings)
	}
	exact := AuditAllowlist{
		{Path: "script.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/bin/curl"},
		{Path: "script.sh", Rule: RuleHostToolAssumption, Detail: "mysterytool"},
	}
	if remaining := AuditScript("script.sh", []byte(content), exact); len(remaining) != 0 {
		t.Fatalf("exact allowlist left findings: %+v", remaining)
	}
}
