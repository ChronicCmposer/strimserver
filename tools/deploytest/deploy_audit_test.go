package deploytest

import (
	"os"
	"path/filepath"
	"testing"
)

var auditedDeployScripts = []string{
	"deploy/aws/deploy.sh",
	"deploy/aws/fish-deploy.sh",
	"deploy/aws/imdslib.sh",
	"deploy/aws/setup-gpu.sh",
	"deploy/aws/stackctl-phase0-inventory.sh",
	"deploy/aws/stackctl-setup.sh",
	"deploy/aws/lib/aws_profile.sh",
	"deploy/aws/lib/deploy.sh",
	"deploy/aws/lib/nvidia.sh",
}

var deployAuditAllowlist = AuditAllowlist{
	{Path: "deploy/aws/deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/bin"},
	{Path: "deploy/aws/deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/sbin"},
	{Path: "deploy/aws/deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/bin"},
	{Path: "deploy/aws/deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/local/bin"},
	{Path: "deploy/aws/deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/local/sbin"},
	{Path: "deploy/aws/deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/sbin"},
	{Path: "deploy/aws/deploy.sh", Rule: RuleHostToolAssumption, Detail: "shred"},
	{Path: "deploy/aws/fish-deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/local/bin"},
	{Path: "deploy/aws/fish-deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/local/bin/fish"},
	{Path: "deploy/aws/fish-deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/local/bin/fish_indent"},
	{Path: "deploy/aws/fish-deploy.sh", Rule: RuleAbsoluteHostExecutable, Detail: "/usr/local/bin/fish_key_reader"},
	{Path: "deploy/aws/fish-deploy.sh", Rule: RuleHostToolAssumption, Detail: "fish"},
	{Path: "deploy/aws/lib/nvidia.sh", Rule: RuleHostToolAssumption, Detail: "namei"},
	{Path: "deploy/aws/stackctl-setup.sh", Rule: RuleHostToolAssumption, Detail: "mount"},
}

func TestDeployScriptAudit(t *testing.T) {
	layout, err := DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	inputs := make([]AuditInput, 0, len(auditedDeployScripts))
	for _, relative := range auditedDeployScripts {
		path := filepath.Join(layout.WorkspaceDir, filepath.FromSlash(relative))
		content, err := os.ReadFile(path)
		if err != nil {
			t.Fatalf("read %s: %v", relative, err)
		}
		inputs = append(inputs, AuditInput{Path: relative, Content: content})
	}
	rawFindings := AuditScripts(inputs, nil)
	unallowlisted := AuditScripts(inputs, deployAuditAllowlist)
	if len(unallowlisted) != 0 {
		for _, finding := range unallowlisted {
			t.Errorf("%s:%d %s %q: %s", finding.Path, finding.Line, finding.Rule, finding.Detail, finding.Text)
		}
	}
	for _, allowance := range deployAuditAllowlist {
		matched := false
		for _, finding := range rawFindings {
			if finding.Path == allowance.Path && finding.Rule == allowance.Rule && finding.Detail == allowance.Detail {
				matched = true
				break
			}
		}
		if !matched {
			t.Errorf("stale allowlist entry %+v", allowance)
		}
	}
}
