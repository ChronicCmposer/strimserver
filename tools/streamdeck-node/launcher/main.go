package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

func main() {
	value := os.Getenv("STREAMDECK_NODE_RUNTIME")
	if value == "" {
		fail("STREAMDECK_NODE_RUNTIME is not set")
	}
	dir, err := resolveRuntime(value)
	if err != nil {
		fail("%v", err)
	}

	loaders, err := filepath.Glob(filepath.Join(dir, "ld-linux-*.so.*"))
	if err != nil {
		fail("find loader in %s: %v", dir, err)
	}
	if len(loaders) != 1 {
		fail("expected exactly one loader in %s, found %v", dir, loaders)
	}
	loader := loaders[0]
	node := filepath.Join(dir, "node")
	libDir := filepath.Join(dir, "lib")

	if info, err := os.Stat(node); err != nil || !info.Mode().IsRegular() {
		fail("node executable missing at %s", node)
	}
	if info, err := os.Stat(libDir); err != nil || !info.IsDir() {
		fail("runtime library directory missing at %s", libDir)
	}

	args := append([]string{loader, "--inhibit-cache", "--library-path", libDir, node}, os.Args[1:]...)
	if err := syscall.Exec(loader, args, sanitizedEnv()); err != nil {
		fail("exec %s: %v", loader, err)
	}
}

func sanitizedEnv() []string {
	env := os.Environ()
	out := make([]string, 0, len(env))
	for _, entry := range env {
		name := entry
		if i := strings.IndexByte(entry, '='); i >= 0 {
			name = entry[:i]
		}
		if strings.HasPrefix(name, "LD_") || name == "GLIBC_TUNABLES" {
			continue
		}
		out = append(out, entry)
	}
	return out
}

func resolveRuntime(value string) (string, error) {
	candidates := []string{}
	if filepath.IsAbs(value) {
		candidates = append(candidates, value)
	} else {
		candidates = append(candidates, value)
		for _, root := range []string{
			os.Getenv("JS_BINARY__RUNFILES"),
			os.Getenv("TEST_SRCDIR"),
			os.Getenv("RUNFILES_DIR"),
		} {
			if root == "" {
				continue
			}
			candidates = append(candidates, filepath.Join(root, value))
			for _, workspace := range []string{
				os.Getenv("JS_BINARY__WORKSPACE"),
				os.Getenv("TEST_WORKSPACE"),
			} {
				if workspace != "" {
					candidates = append(candidates, filepath.Join(root, workspace, value))
				}
			}
		}
		if exe, err := os.Executable(); err == nil {
			if resolved, err := filepath.EvalSymlinks(exe); err == nil {
				exe = resolved
			}
			candidates = append(candidates, filepath.Join(filepath.Dir(exe), "runtime"))
		}
	}

	for _, candidate := range candidates {
		if info, err := os.Stat(candidate); err == nil && info.IsDir() {
			return candidate, nil
		}
	}
	return "", fmt.Errorf("STREAMDECK_NODE_RUNTIME %q does not resolve to a directory (tried %v)", value, candidates)
}

func fail(format string, args ...any) {
	fmt.Fprintf(os.Stderr, "streamdeck-node: "+format+"\n", args...)
	os.Exit(1)
}
