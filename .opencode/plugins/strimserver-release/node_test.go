package main

import (
	"flag"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestPluginNodeModules(t *testing.T) {
	flag.Parse()
	args := flag.Args()
	if len(args) < 3 {
		t.Fatalf("expected runtime, launcher, and test files, got %v", args)
	}
	launcher := resolveInput(t, args[0])
	runtimeDir := resolveInput(t, args[1])
	for _, raw := range args[2:] {
		testFile := resolveInput(t, raw)
		t.Run(strings.TrimSuffix(filepath.Base(testFile), ".test.ts"), func(t *testing.T) {
			cmd := exec.Command(launcher, "--test", "--test-isolation=none", testFile)
			cmd.Env = append(os.Environ(), "STREAMDECK_NODE_RUNTIME="+runtimeDir)
			out, err := cmd.CombinedOutput()
			if err != nil {
				t.Fatalf("node test %s failed: %v\n%s", testFile, err, out)
			}
			t.Log(string(out))
		})
	}
}
