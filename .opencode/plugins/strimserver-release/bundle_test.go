package main

import (
	"bytes"
	"flag"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestPluginBundleExternals(t *testing.T) {
	flag.Parse()
	args := flag.Args()
	if len(args) != 2 {
		t.Fatalf("expected esbuild binary and plugin index, got %v", args)
	}
	esbuild := resolveInput(t, args[0])
	index := resolveInput(t, args[1])
	outFile := filepath.Join(t.TempDir(), "strimserver-release.plugin.mjs")
	cmd := exec.Command(
		esbuild,
		index,
		"--bundle",
		"--format=esm",
		"--platform=node",
		"--log-level=warning",
		"--outfile="+outFile,
		"--external:@opencode/plugin",
		"--external:@opencode/plugin/*",
		"--external:effect",
		"--external:effect/*",
	)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("esbuild failed: %v\n%s", err, out)
	}
	bundled, err := os.ReadFile(outFile)
	if err != nil {
		t.Fatalf("read bundle: %v", err)
	}
	for _, needle := range [][]byte{
		[]byte("from \"@opencode/plugin/effect\""),
		[]byte("from \"effect\""),
		[]byte("strimserver_commit"),
		[]byte("strimserver_bump_patch"),
		[]byte("strimserver_release_build"),
		[]byte("strimserver_release_deploy"),
	} {
		if !bytes.Contains(bundled, needle) {
			t.Fatalf("bundle missing %q", needle)
		}
	}
	if bytes.Contains(bundled, []byte("node_modules/@opencode/plugin")) {
		t.Fatalf("bundle inlined @opencode/plugin")
	}
}
