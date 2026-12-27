package deploytest

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

const shellBinRunfile = "third_party/shell-userland/bin"

var fakeBinaryRunfiles = []string{
	"tools/deploytest/fakecmd/fakecmd",
	"tools/deploytest/fakecmd/fakecmd_/fakecmd",
}

type Layout struct {
	RunfilesDir  string
	WorkspaceDir string
	FakeBinary   string
	ShellBinDir  string
	Bash         string
	Busybox      string
}

func DiscoverLayout() (Layout, error) {
	bases, err := runfilesRoots()
	if err != nil {
		return Layout{}, err
	}
	var tried []string
	for _, base := range bases {
		for _, workspace := range runfilesWorkspaces(base) {
			shellBin := filepath.Join(workspace, filepath.FromSlash(shellBinRunfile))
			shellInfo, shellErr := os.Stat(shellBin)
			if shellErr != nil || !shellInfo.IsDir() {
				tried = append(tried, shellBin)
				continue
			}
			for _, relativeFake := range fakeBinaryRunfiles {
				fakeBinary := filepath.Join(workspace, filepath.FromSlash(relativeFake))
				fakeInfo, fakeErr := os.Stat(fakeBinary)
				if fakeErr != nil || fakeInfo.IsDir() {
					tried = append(tried, fakeBinary)
					continue
				}
				layout := Layout{
					RunfilesDir:  base,
					WorkspaceDir: workspace,
					FakeBinary:   fakeBinary,
					ShellBinDir:  shellBin,
					Bash:         filepath.Join(shellBin, "bash"),
					Busybox:      filepath.Join(shellBin, "busybox"),
				}
				if err := layout.Validate(); err != nil {
					return Layout{}, err
				}
				return layout, nil
			}
		}
	}
	return Layout{}, fmt.Errorf("runfiles layout not found; tried %v", tried)
}

func runfilesRoots() ([]string, error) {
	var roots []string
	seen := map[string]bool{}
	add := func(candidate string) {
		if candidate == "" {
			return
		}
		absolute, err := filepath.Abs(candidate)
		if err != nil {
			return
		}
		absolute = filepath.Clean(absolute)
		if seen[absolute] {
			return
		}
		info, err := os.Stat(absolute)
		if err != nil || !info.IsDir() {
			return
		}
		seen[absolute] = true
		roots = append(roots, absolute)
	}
	add(os.Getenv("TEST_SRCDIR"))
	add(os.Getenv("RUNFILES_DIR"))
	executable, err := os.Executable()
	if err != nil {
		return nil, fmt.Errorf("resolve executable: %w", err)
	}
	if resolved, resolveErr := filepath.EvalSymlinks(executable); resolveErr == nil {
		executable = resolved
	}
	add(executable + ".runfiles")
	dir := filepath.Dir(executable)
	for {
		if strings.HasSuffix(filepath.Base(dir), ".runfiles") {
			add(dir)
			break
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			break
		}
		dir = parent
	}
	if len(roots) == 0 {
		return nil, fmt.Errorf("cannot locate Bazel runfiles root from TEST_SRCDIR, RUNFILES_DIR, or %s.runfiles", executable)
	}
	return roots, nil
}

func runfilesWorkspaces(base string) []string {
	var workspaces []string
	seen := map[string]bool{}
	add := func(name string) {
		if name == "" || seen[name] {
			return
		}
		seen[name] = true
		workspaces = append(workspaces, filepath.Join(base, name))
	}
	add(os.Getenv("TEST_WORKSPACE"))
	add("_main")
	add("strimserver")
	return workspaces
}
