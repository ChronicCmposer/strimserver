// Command zig_ccbin is the hermetic host-compiler launcher that nvcc sees as
// its -ccbin. nvcc -ptx still requires a host preprocessor; instead of
// discovering a host gcc/clang through PATH, nvcc invokes this launcher, which
// execs the declared zig binary as `<zig> c++ -target <triple> "$@"`.
//
// The launcher is built in the exec configuration, so runtime.GOARCH is the
// execution platform's architecture: arm64 hosts preprocess for
// aarch64-linux-gnu.2.41 and amd64 hosts for x86_64-linux-gnu.2.41. This is the
// preprocessing target only; it does not select the nvcc/bin2c exec tools (the
// rule does that from the exec platform). LIBAV_ZIG_TARGET overrides the triple
// for tests.
//
// Version-probe invocations (`--version`, `-dumpversion`, `-dumpmachine`) need a
// triple without the glibc suffix: zig parses the target as a version string in
// that mode and rejects ".2.41". The `-E`/PTX path keeps the suffixed triple.
//
// Every path is action-local: the zig binary comes from LIBAV_ZIG (set by the
// driver to a declared input), the lib tree is <dir(zig)>/lib, and the zig cache
// is reused from one deterministic directory inside TMPDIR (the driver sets it to
// the action scratch directory). Nothing here reads or writes a host path.
package main

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

const glibcVersionSuffix = ".2.41"

const (
	arm64Triple = "aarch64-linux-gnu" + glibcVersionSuffix
	amd64Triple = "x86_64-linux-gnu" + glibcVersionSuffix
)

// versionProbeFlags are the argv forms where zig treats the target as a version
// string and rejects a glibc version suffix.
var versionProbeFlags = map[string]bool{
	"--version":    true,
	"-dumpversion": true,
	"-dumpmachine": true,
}

func main() {
	code, err := run(os.Args[1:])
	if err != nil {
		fmt.Fprintf(os.Stderr, "zig_ccbin: %v\n", err)
	}
	os.Exit(code)
}

func run(args []string) (int, error) {
	zig, err := resolveZig()
	if err != nil {
		return 1, err
	}
	triple, err := selectTriple(runtime.GOARCH, args, os.Getenv("LIBAV_ZIG_TARGET"))
	if err != nil {
		return 1, err
	}

	libDir := filepath.Join(filepath.Dir(zig), "lib")
	if info, statErr := os.Stat(libDir); statErr != nil || !info.IsDir() {
		return 1, fmt.Errorf("zig lib directory %q is not present in the action sandbox", libDir)
	}

	tmpDir := os.Getenv("TMPDIR")
	if tmpDir == "" {
		return 1, errors.New("TMPDIR is empty; the libav driver must point it at the action scratch directory")
	}
	// Reuse one action-local cache across the multiple ccbin invocations nvcc
	// makes per PTX compile; the driver removes the action scratch directory.
	cacheDir := filepath.Join(tmpDir, ".zig-cache")
	if err := os.MkdirAll(cacheDir, 0o755); err != nil {
		return 1, fmt.Errorf("create action-local zig cache under %q: %w", tmpDir, err)
	}

	cmdArgs := append([]string{"c++", "-target", triple}, args...)
	cmd := exec.Command(zig, cmdArgs...)
	cmd.Env = actionEnv(cacheDir, libDir)
	cmd.Stdin = os.Stdin
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr

	if err := cmd.Run(); err != nil {
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) {
			return exitErr.ExitCode(), nil
		}
		return 1, fmt.Errorf("exec %q: %w", zig, err)
	}
	return 0, nil
}

// resolveZig returns the declared zig binary, failing loud when it is unset or
// not executable rather than falling back to a PATH-discovered compiler.
func resolveZig() (string, error) {
	zig := os.Getenv("LIBAV_ZIG")
	if zig == "" {
		return "", errors.New("LIBAV_ZIG is empty; the libav driver must set it to the declared zig binary")
	}
	info, err := os.Stat(zig)
	if err != nil {
		return "", fmt.Errorf("zig binary %q: %w", zig, err)
	}
	if info.IsDir() || info.Mode()&0o111 == 0 {
		return "", fmt.Errorf("zig binary %q is not an executable file", zig)
	}
	return zig, nil
}

// isVersionProbe reports whether argv asks zig for version/target information
// rather than preprocessing.
func isVersionProbe(args []string) bool {
	for _, arg := range args {
		if versionProbeFlags[arg] {
			return true
		}
	}
	return false
}

// probeSafeTriple drops the glibc version suffix (any "-gnu.<version>" tail),
// which zig rejects when the target is parsed in version-probe mode. This also
// covers a LIBAV_ZIG_TARGET override that carries a different glibc version.
func probeSafeTriple(triple string) string {
	const gnuVersionSep = "-gnu."
	if i := strings.LastIndex(triple, gnuVersionSep); i >= 0 {
		return triple[:i] + "-gnu"
	}
	return triple
}

// selectTriple picks the hermetic preprocessing triple from the launcher's own
// build (exec) architecture, using override when set. Version probes get a
// suffix-free triple; every other invocation keeps the glibc-suffixed triple.
func selectTriple(goarch string, args []string, override string) (string, error) {
	triple, err := baseTriple(goarch, override)
	if err != nil {
		return "", err
	}
	if isVersionProbe(args) {
		return probeSafeTriple(triple), nil
	}
	return triple, nil
}

func baseTriple(goarch, override string) (string, error) {
	if override != "" {
		return override, nil
	}
	switch goarch {
	case "arm64":
		return arm64Triple, nil
	case "amd64":
		return amd64Triple, nil
	default:
		return "", fmt.Errorf("unsupported launcher GOARCH %q (want arm64 or amd64); set LIBAV_ZIG_TARGET", goarch)
	}
}

// actionEnv is the minimal, action-local environment. It forwards only the
// driver-provided HOME and TMPDIR and never inherits the ambient environment.
func actionEnv(cacheDir, libDir string) []string {
	env := []string{
		"ZIG_LIB_DIR=" + libDir,
		"ZIG_GLOBAL_CACHE_DIR=" + cacheDir,
		"ZIG_LOCAL_CACHE_DIR=" + cacheDir,
	}
	if home := os.Getenv("HOME"); home != "" {
		env = append(env, "HOME="+home)
	}
	if tmpDir := os.Getenv("TMPDIR"); tmpDir != "" {
		env = append(env, "TMPDIR="+tmpDir)
	}
	return env
}
