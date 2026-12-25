package main

import (
	"debug/elf"
	"encoding/json"
	"flag"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestNodeRuntimeClosure(t *testing.T) {
	flag.Parse()
	args := flag.Args()
	if len(args) != 3 {
		t.Fatalf("expected runtime, launcher, and rollup addon paths, got %v", args)
	}
	runtimeDir := resolveInput(t, args[0])
	launcher := resolveInput(t, args[1])
	rollupDir := resolveInput(t, args[2])

	nodePath := filepath.Join(runtimeDir, "node")
	if _, err := os.Stat(nodePath); err != nil {
		t.Fatalf("runtime node missing: %v", err)
	}
	nodeNeeded := checkELFClosure(t, nodePath, runtimeDir, true)

	addons, err := findNodeAddons(rollupDir)
	if err != nil {
		t.Fatalf("walk Rollup package %s: %v", rollupDir, err)
	}
	if len(addons) != 1 {
		t.Fatalf("want exactly one Rollup .node addon under %s, found %v", rollupDir, addons)
	}
	checkELFClosure(t, addons[0], runtimeDir, false)

	script := `const r = process.report.getReport(); process.stdout.write(JSON.stringify({version: process.version, sharedObjects: r.sharedObjects, ldPreload: process.env.LD_PRELOAD || "", ldLibraryPath: process.env.LD_LIBRARY_PATH || "", glibcTunables: process.env.GLIBC_TUNABLES || ""}))`
	run := func(env []string) struct {
		Version       string   `json:"version"`
		SharedObjects []string `json:"sharedObjects"`
		LDPreload     string   `json:"ldPreload"`
		LDLibraryPath string   `json:"ldLibraryPath"`
		GlibcTunables string   `json:"glibcTunables"`
	} {
		cmd := exec.Command(launcher, "-e", script)
		cmd.Env = env
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("launcher failed in clean environment: %v\n%s", err, out)
		}
		var report struct {
			Version       string   `json:"version"`
			SharedObjects []string `json:"sharedObjects"`
			LDPreload     string   `json:"ldPreload"`
			LDLibraryPath string   `json:"ldLibraryPath"`
			GlibcTunables string   `json:"glibcTunables"`
		}
		if err := json.Unmarshal(out, &report); err != nil {
			t.Fatalf("parse Node runtime report %q: %v", out, err)
		}
		return report
	}
	report := run([]string{"STREAMDECK_NODE_RUNTIME=" + runtimeDir})
	if report.Version != "v26.13.1" {
		t.Fatalf("launcher Node version = %q, want %q", report.Version, "v26.13.1")
	}
	poisoned := run([]string{
		"STREAMDECK_NODE_RUNTIME=" + runtimeDir,
		"LD_LIBRARY_PATH=/usr/lib/aarch64-linux-gnu:/usr/lib/x86_64-linux-gnu",
		"LD_PRELOAD=/nonexistent/libpreload.so",
		"GLIBC_TUNABLES=glibc.malloc.check=0",
	})
	if poisoned.Version != report.Version || poisoned.LDPreload != "" || poisoned.LDLibraryPath != "" || poisoned.GlibcTunables != "" {
		t.Fatalf("launcher did not sanitize loader environment: %+v", poisoned)
	}
	loaded := map[string]string{}
	for _, path := range report.SharedObjects {
		loaded[filepath.Base(path)] = path
		if !runtimeOwned(t, path, runtimeDir) {
			t.Errorf("Node loaded shared object outside declared runtime: %s", path)
		}
	}
	for _, name := range nodeNeeded {
		if strings.HasPrefix(name, "ld-linux-") {
			continue
		}
		path, ok := loaded[name]
		if !ok {
			t.Errorf("Node did not load declared dependency %s (loaded %v)", name, report.SharedObjects)
			continue
		}
		if !sameFile(t, path, filepath.Join(runtimeDir, "lib", name)) {
			t.Errorf("Node loaded %s from %s, not the declared runtime file %s", name, path, filepath.Join(runtimeDir, "lib", name))
		}
	}
}

func runtimeOwned(t *testing.T, path, runtimeDir string) bool {
	t.Helper()
	if !filepath.IsAbs(path) {
		base := filepath.Base(path)
		return base == "[vdso]" || base == "linux-vdso.so.1" || strings.HasPrefix(path, "linux-vdso")
	}
	loaded, err := os.Stat(path)
	if err != nil {
		t.Errorf("stat loaded shared object %s: %v", path, err)
		return false
	}
	found := false
	root, err := filepath.EvalSymlinks(runtimeDir)
	if err != nil {
		t.Errorf("resolve runtime directory %s: %v", runtimeDir, err)
		return false
	}
	err = filepath.Walk(root, func(candidate string, info os.FileInfo, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if !info.IsDir() {
			candidateInfo, statErr := os.Stat(candidate)
			if statErr != nil {
				return statErr
			}
			if os.SameFile(loaded, candidateInfo) {
				found = true
			}
		}
		return nil
	})
	if err != nil {
		t.Errorf("walk runtime directory %s: %v", runtimeDir, err)
		return false
	}
	return found
}

func resolveInput(t *testing.T, value string) string {
	t.Helper()
	if filepath.IsAbs(value) {
		return value
	}
	roots := []string{}
	if srcDir := os.Getenv("TEST_SRCDIR"); srcDir != "" {
		if workspace := os.Getenv("TEST_WORKSPACE"); workspace != "" {
			roots = append(roots, filepath.Join(srcDir, workspace))
		}
		roots = append(roots, srcDir)
	}
	roots = append(roots, ".")
	if cwd, err := os.Getwd(); err == nil {
		roots = append(roots, cwd)
	}
	for _, root := range roots {
		candidate := filepath.Join(root, value)
		if _, err := os.Stat(candidate); err == nil {
			return candidate
		}
	}
	t.Fatalf("cannot resolve test input %q", value)
	return ""
}

func findNodeAddons(root string) ([]string, error) {
	var addons []string
	err := filepath.WalkDir(root, func(path string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".node") {
			addons = append(addons, path)
		}
		return nil
	})
	return addons, err
}

func sameFile(t *testing.T, loaded, expected string) bool {
	t.Helper()
	loadedInfo, err := os.Stat(loaded)
	if err != nil {
		t.Fatalf("stat loaded library %s: %v", loaded, err)
	}
	expectedInfo, err := os.Stat(expected)
	if err != nil {
		t.Fatalf("stat declared library %s: %v", expected, err)
	}
	return os.SameFile(loadedInfo, expectedInfo)
}

func checkELFClosure(t *testing.T, path, runtimeDir string, wantInterp bool) []string {
	t.Helper()
	f, err := elf.Open(path)
	if err != nil {
		t.Fatalf("open %s as ELF: %v", path, err)
	}
	defer f.Close()

	needed, err := f.ImportedLibraries()
	if err != nil {
		t.Fatalf("read DT_NEEDED of %s: %v", path, err)
	}
	if len(needed) == 0 {
		t.Fatalf("%s has no DT_NEEDED entries", path)
	}
	for _, name := range needed {
		lib := filepath.Join(runtimeDir, "lib", name)
		info, err := os.Stat(lib)
		if err != nil || !info.Mode().IsRegular() {
			t.Errorf("%s needs %s, missing from declared runtime %s", path, name, lib)
		}
	}

	interp, err := elfInterp(f)
	if err != nil {
		t.Fatalf("read interpreter of %s: %v", path, err)
	}
	if wantInterp && interp == "" {
		t.Errorf("%s has no ELF interpreter", path)
	}
	if interp != "" {
		loader := filepath.Join(runtimeDir, filepath.Base(interp))
		info, err := os.Stat(loader)
		if err != nil || !info.Mode().IsRegular() {
			t.Errorf("%s interpreter %s, missing declared loader %s", path, interp, loader)
		}
	}
	return needed
}

func elfInterp(f *elf.File) (string, error) {
	section := f.Section(".interp")
	if section == nil {
		return "", nil
	}
	data, err := section.Data()
	if err != nil {
		return "", err
	}
	return strings.TrimRight(string(data), "\x00"), nil
}
