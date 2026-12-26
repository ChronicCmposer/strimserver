package main

import (
	"bytes"
	"flag"
	"os"
	"testing"
)

func TestPluginBundleExternals(t *testing.T) {
	flag.Parse()
	args := flag.Args()
	if len(args) != 1 {
		t.Fatalf("expected plugin bundle, got %v", args)
	}
	bundled, err := os.ReadFile(resolveInput(t, args[0]))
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
