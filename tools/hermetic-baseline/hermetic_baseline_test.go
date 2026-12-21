package hermetic_baseline

import (
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

func repoRoot(t *testing.T) string {
	t.Helper()
	if workspace := os.Getenv("BUILD_WORKSPACE_DIRECTORY"); workspace != "" {
		if info, err := os.Stat(filepath.Join(workspace, "MODULE.bazel")); err == nil && !info.IsDir() {
			return workspace
		}
	}
	dir, err := os.Getwd()
	if err != nil {
		t.Fatalf("getwd: %v", err)
	}
	for {
		if info, err := os.Stat(filepath.Join(dir, "MODULE.bazel")); err == nil && !info.IsDir() {
			return dir
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			t.Fatalf("no MODULE.bazel found from %s", dir)
		}
		dir = parent
	}
}

func readRepoFile(t *testing.T, root, rel string) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(root, rel))
	if err != nil {
		t.Fatalf("read %s: %v", rel, err)
	}
	return string(data)
}

func TestBazelrcHermeticConfig(t *testing.T) {
	root := repoRoot(t)
	content := readRepoFile(t, root, ".bazelrc")
	lines := strings.Split(content, "\n")
	hasPure := false
	for _, line := range lines {
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "#") {
			continue
		}
		if trimmed == "common --@rules_go//go/config:pure" {
			hasPure = true
		}
		for _, forbidden := range []string{"--action_env", "--repo_env"} {
			if !strings.Contains(trimmed, forbidden) {
				continue
			}
			upper := strings.ToUpper(trimmed)
			for _, key := range []string{"PATH=", "CC=", "CXX=", "AR=", "LD=", "CLANG="} {
				if strings.Contains(upper, key) {
					t.Errorf(".bazelrc masks a toolchain env var with %q: %s", forbidden, trimmed)
				}
			}
		}
	}
	if !hasPure {
		t.Errorf(".bazelrc must set common --@rules_go//go/config:pure")
	}
}

func TestRulesCcAutoconfigDisabledAndZigRegistered(t *testing.T) {
	root := repoRoot(t)
	module := readRepoFile(t, root, "MODULE.bazel")
	required := []string{
		`module_name = "rules_cc"`,
		`"//tools/bazel/patches:rules_cc_disable_host_autoconfig.patch"`,
		`"@zig_sdk//toolchain:linux_amd64_gnu.2.41"`,
		`"@zig_sdk//toolchain:linux_arm64_gnu.2.41"`,
	}
	for _, needle := range required {
		if !strings.Contains(module, needle) {
			t.Errorf("MODULE.bazel is missing %q", needle)
		}
	}
	if strings.Contains(module, `"//tools/bazel/toolchains:cc_toolchain_for_linux_amd64"`) {
		t.Errorf("MODULE.bazel registers the removed host-clang cross toolchain")
	}
	patch := readRepoFile(t, root, "tools/bazel/patches/rules_cc_disable_host_autoconfig.patch")
	if !strings.Contains(patch, "def _should_disable_toolchain") || !strings.Contains(patch, "+    return True") {
		t.Errorf("rules_cc patch no longer disables host C/C++ toolchain autoconfiguration")
	}
}

func buildConfigFiles(t *testing.T, root string) []string {
	t.Helper()
	var files []string
	skipDirs := map[string]bool{
		".git":   true,
		".ralph": true,
		"docs":   true,
		"plans":  true,
	}
	err := filepath.WalkDir(root, func(path string, d os.DirEntry, err error) error {
		if err != nil {
			if path != root && os.IsNotExist(err) {
				return nil
			}
			return err
		}
		if d.IsDir() {
			if skipDirs[d.Name()] {
				return filepath.SkipDir
			}
			return nil
		}
		name := d.Name()
		if name == "MODULE.bazel" || name == ".bazelrc" || name == "BUILD.bazel" || strings.HasPrefix(name, "BUILD.") || strings.HasSuffix(name, ".bzl") || strings.HasSuffix(name, ".patch") {
			rel, err := filepath.Rel(root, path)
			if err != nil {
				return err
			}
			files = append(files, rel)
		}
		return nil
	})
	if err != nil {
		t.Fatalf("walk %s: %v", root, err)
	}
	return files
}

func TestNoShimOrHostToolPathsInBuildConfig(t *testing.T) {
	root := repoRoot(t)
	tmpShim := "/tmp/" + "opencode"
	hostPath := regexp.MustCompile(`/usr/bin/(clang|clang\+\+|gcc|g\+\+|cc|ar|ld\.lld|llvm-ar|grep|patch|curl|tar|meson|ninja)\b`)
	for _, rel := range buildConfigFiles(t, root) {
		content := readRepoFile(t, root, rel)
		if strings.Contains(content, tmpShim) {
			t.Errorf("%s references forbidden outside-repo shim path", rel)
		}
		if loc := hostPath.FindStringIndex(content); loc != nil {
			t.Errorf("%s references host tool path %q", rel, content[loc[0]:loc[1]])
		}
	}
}

func TestRepositoryRulesAvoidHostExecution(t *testing.T) {
	root := repoRoot(t)
	for _, rel := range buildConfigFiles(t, root) {
		if !strings.HasSuffix(rel, ".bzl") {
			continue
		}
		content := readRepoFile(t, root, rel)
		if strings.Contains(content, "ctx.actions.run_shell") || strings.Contains(content, "ctx.execute(") {
			t.Errorf("%s invokes a host shell or subprocess from Starlark", rel)
		}
	}
}

func TestVerificationBuildFilesAvoidShellGenrules(t *testing.T) {
	root := repoRoot(t)
	files := []string{
		"BUILD.bazel",
		"core/BUILD.bazel",
		"core/v2/BUILD.bazel",
		"core/controller/BUILD.bazel",
		"tools/bandwidth-test/BUILD.bazel",
		"tools/streamdeck-plugin/BUILD.bazel",
		"tools/bazel/hermetic_actions.bzl",
		"third_party/workspace-tools/materialize.bzl",
	}
	for _, rel := range files {
		content := readRepoFile(t, root, rel)
		for _, forbidden := range []string{"genrule(", "ctx.actions.run_shell", "cmd ="} {
			if strings.Contains(content, forbidden) {
				t.Errorf("%s still contains %q", rel, forbidden)
			}
		}
	}
}

func TestNoTmpShimReferencesAnywhere(t *testing.T) {
	root := repoRoot(t)
	tmpShim := "/tmp/" + "opencode"
	if err := filepath.WalkDir(root, func(path string, d os.DirEntry, err error) error {
		if err != nil {
			if path != root && os.IsNotExist(err) {
				return nil
			}
			return err
		}
		if d.IsDir() {
			switch d.Name() {
			case ".git", ".ralph", "docs", "plans":
				return filepath.SkipDir
			}
			return nil
		}
		if d.Type()&os.ModeSymlink != 0 {
			return nil
		}
		ext := filepath.Ext(d.Name())
		if ext != ".go" && ext != ".bzl" && ext != ".json" && ext != ".sh" {
			if d.Name() != ".bazelrc" && d.Name() != "MODULE.bazel" && !strings.HasPrefix(d.Name(), "BUILD") {
				return nil
			}
		}
		data, err := os.ReadFile(path)
		if err != nil {
			if os.IsNotExist(err) {
				return nil
			}
			return err
		}
		if strings.Contains(string(data), tmpShim) {
			rel, _ := filepath.Rel(root, path)
			return fmt.Errorf("%s references forbidden outside-repo shim path", rel)
		}
		return nil
	}); err != nil {
		t.Error(err)
	}
}
