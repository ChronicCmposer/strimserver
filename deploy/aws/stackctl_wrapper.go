// Command stackctl is a thin wrapper that always runs the pinned stackctl
// binary against deploy/aws. It replaces the former stackctl.sh shell script
// and preserves its behavior: runfiles discovery, STACKCTL_BIN handling,
// RUNFILES_DIR export, and exec of the child with signals/exit status intact.
package main

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

const (
	runfilesMissingMessage = "stackctl: cannot locate runfiles; run this target through bazel run\n"
	missingBinMessage      = "stackctl: STACKCTL_BIN is not set; run this target through bazel run\n"
	projectFlag            = "--project"
	projectValue           = "deploy/aws"
)

type execFunc func(argv0 string, argv []string, envv []string) error

type execPlan struct {
	path string
	argv []string
	env  []string
}

// stripLeadingParentDirs removes any leading "../" components from a runfile
// path. Under bzlmod an external repo lives at the runfiles root, while
// $(rootpath ...) may still produce a "../<repo>/..." path; joining that path
// below the runfiles root would escape the tree.
func stripLeadingParentDirs(bin string) string {
	for strings.HasPrefix(bin, "../") {
		bin = bin[3:]
	}
	return bin
}

// locateRunfiles prefers a non-empty RUNFILES_DIR, then falls back to the
// invoked executable's sibling "<path>.runfiles" tree (bazel run does not
// always export RUNFILES_DIR).
func locateRunfiles(runfilesDir string, invokedPath string) (string, bool) {
	if runfilesDir != "" {
		return runfilesDir, true
	}
	sibling := invokedPath + ".runfiles"
	info, err := os.Stat(sibling)
	if err == nil && info.IsDir() {
		return sibling, true
	}
	return "", false
}

// buildArgv constructs the child argv: binary path, the fixed project args,
// then the caller's original arguments verbatim.
func buildArgv(binary string, args []string) []string {
	argv := make([]string, 0, len(args)+3)
	argv = append(argv, binary, projectFlag, projectValue)
	argv = append(argv, args...)
	return argv
}

// withEnv returns environ with key set to value, replacing an existing entry
// if present rather than duplicating it.
func withEnv(environ []string, key string, value string) []string {
	prefix := key + "="
	out := make([]string, 0, len(environ)+1)
	replaced := false
	for _, entry := range environ {
		if strings.HasPrefix(entry, prefix) {
			if !replaced {
				out = append(out, prefix+value)
				replaced = true
			}
			continue
		}
		out = append(out, entry)
	}
	if !replaced {
		out = append(out, prefix+value)
	}
	return out
}

func lookupEnvValue(environ []string, key string) string {
	prefix := key + "="
	for _, entry := range environ {
		if strings.HasPrefix(entry, prefix) {
			return entry[len(prefix):]
		}
	}
	return ""
}

// planExec computes the child exec plan from the environment, invoked path,
// and arguments. The returned plan is only valid when ok is true; otherwise
// errMsg holds the exact message to print to stderr.
func planExec(environ []string, invokedPath string, args []string) (plan execPlan, errMsg string, ok bool) {
	bin := lookupEnvValue(environ, "STACKCTL_BIN")
	if bin == "" {
		return execPlan{}, missingBinMessage, false
	}

	runfiles, found := locateRunfiles(lookupEnvValue(environ, "RUNFILES_DIR"), invokedPath)
	if !found {
		return execPlan{}, runfilesMissingMessage, false
	}

	binary := filepath.Join(runfiles, stripLeadingParentDirs(bin))
	return execPlan{
		path: binary,
		argv: buildArgv(binary, args),
		env:  withEnv(environ, "RUNFILES_DIR", runfiles),
	}, "", true
}

func run(environ []string, invokedPath string, args []string, stderr io.Writer, exec execFunc) int {
	plan, errMsg, ok := planExec(environ, invokedPath, args)
	if !ok {
		fmt.Fprint(stderr, errMsg)
		return 1
	}
	if err := exec(plan.path, plan.argv, plan.env); err != nil {
		fmt.Fprintf(stderr, "stackctl: exec %s: %v\n", plan.path, err)
		return 1
	}
	return 0
}

func main() {
	os.Exit(run(os.Environ(), os.Args[0], os.Args[1:], os.Stderr, syscall.Exec))
}
