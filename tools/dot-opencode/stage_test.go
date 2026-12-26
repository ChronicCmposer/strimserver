package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeSource(t *testing.T, workspace, relative, content string) {
	t.Helper()
	path := filepath.Join(workspace, filepath.FromSlash(relative))
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatalf("mkdir source dir: %v", err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatalf("write source: %v", err)
	}
}

func TestStageCreatesCategoryDirectoriesAndRelativeSymlink(t *testing.T) {
	workspace := t.TempDir()
	writeSource(t, workspace, "bazel-out/plugin/index.js", "export default 1;\n")
	entries := []stageEntry{{
		Destination: "plugins/strimserver-release/index.ts",
		Source:      "bazel-out/plugin/index.js",
	}}

	if err := stage(workspace, entries); err != nil {
		t.Fatalf("stage: %v", err)
	}

	for _, category := range categoryDirectories {
		info, err := os.Stat(filepath.Join(workspace, ".opencode", category))
		if err != nil {
			t.Fatalf("category %s missing: %v", category, err)
		}
		if !info.IsDir() {
			t.Fatalf("category %s is not a directory", category)
		}
	}

	linkPath := filepath.Join(workspace, ".opencode", "plugins", "strimserver-release", "index.ts")
	info, err := os.Lstat(linkPath)
	if err != nil {
		t.Fatalf("lstat staged entry: %v", err)
	}
	if info.Mode()&os.ModeSymlink == 0 {
		t.Fatalf("staged entry is not a symlink")
	}
	target, err := os.Readlink(linkPath)
	if err != nil {
		t.Fatalf("readlink: %v", err)
	}
	if filepath.IsAbs(target) {
		t.Fatalf("symlink target %q must be relative", target)
	}
	content, err := os.ReadFile(linkPath)
	if err != nil {
		t.Fatalf("read staged entry: %v", err)
	}
	if string(content) != "export default 1;\n" {
		t.Fatalf("staged content = %q", content)
	}
}

func TestStageDirectorySymlinkPointsAtSourceDirectory(t *testing.T) {
	workspace := t.TempDir()
	writeSource(t, workspace, "bazel-out/plugin/index.js", "export default 1;\n")
	writeSource(t, workspace, "bazel-out/plugin/other.js", "export default 2;\n")
	entries := []stageEntry{{
		Destination: "plugins/strimserver-release/",
		Source:      "bazel-out/plugin/index.js",
	}}

	if err := stage(workspace, entries); err != nil {
		t.Fatalf("stage: %v", err)
	}

	linkPath := filepath.Join(workspace, ".opencode", "plugins", "strimserver-release")
	info, err := os.Lstat(linkPath)
	if err != nil {
		t.Fatalf("lstat staged entry: %v", err)
	}
	if info.Mode()&os.ModeSymlink == 0 {
		t.Fatalf("staged entry is not a symlink")
	}
	target, err := os.Readlink(linkPath)
	if err != nil {
		t.Fatalf("readlink: %v", err)
	}
	if filepath.IsAbs(target) {
		t.Fatalf("symlink target %q must be relative", target)
	}
	for _, name := range []string{"index.js", "other.js"} {
		content, err := os.ReadFile(filepath.Join(linkPath, name))
		if err != nil {
			t.Fatalf("read staged %s: %v", name, err)
		}
		if !strings.Contains(string(content), "export default") {
			t.Fatalf("staged %s content = %q", name, content)
		}
	}
}

func TestStageTopLevelConfigFile(t *testing.T) {
	workspace := t.TempDir()
	writeSource(t, workspace, "tools/dot-opencode/opencode.jsonc", "{}\n")
	entries := []stageEntry{{
		Destination: "opencode.jsonc",
		Source:      "tools/dot-opencode/opencode.jsonc",
	}}

	if err := stage(workspace, entries); err != nil {
		t.Fatalf("stage: %v", err)
	}

	linkPath := filepath.Join(workspace, ".opencode", "opencode.jsonc")
	info, err := os.Lstat(linkPath)
	if err != nil {
		t.Fatalf("lstat staged config: %v", err)
	}
	if info.Mode()&os.ModeSymlink == 0 {
		t.Fatalf("staged config is not a symlink")
	}
	target, err := os.Readlink(linkPath)
	if err != nil {
		t.Fatalf("readlink: %v", err)
	}
	if filepath.IsAbs(target) {
		t.Fatalf("symlink target %q must be relative", target)
	}
	content, err := os.ReadFile(linkPath)
	if err != nil {
		t.Fatalf("read staged config: %v", err)
	}
	if string(content) != "{}\n" {
		t.Fatalf("staged config content = %q", content)
	}
}

func TestStageRemovesStaleStagedFiles(t *testing.T) {
	workspace := t.TempDir()
	if err := os.MkdirAll(filepath.Join(workspace, ".opencode", "plugins"), 0o755); err != nil {
		t.Fatalf("create stale dir: %v", err)
	}
	if err := os.WriteFile(filepath.Join(workspace, ".opencode", "plugins", "stale.ts"), []byte("stale"), 0o644); err != nil {
		t.Fatalf("write stale file: %v", err)
	}

	if err := stage(workspace, nil); err != nil {
		t.Fatalf("stage: %v", err)
	}
	if _, err := os.Lstat(filepath.Join(workspace, ".opencode", "plugins", "stale.ts")); !os.IsNotExist(err) {
		t.Fatalf("stale file was not removed: err=%v", err)
	}
	if _, err := os.Stat(filepath.Join(workspace, ".opencode", "plugins")); err != nil {
		t.Fatalf("category directory missing: %v", err)
	}
}

func TestStageRejectsInvalidDestinations(t *testing.T) {
	for _, destination := range []string{"../escape.ts", "unknown/file.ts", "plugins/../escape.ts", "plugins//file.ts", "opencode.txt", "opencode.jsonc/", "config/opencode.jsonc"} {
		t.Run(destination, func(t *testing.T) {
			workspace := t.TempDir()
			writeSource(t, workspace, "out/file.mjs", "content")
			entries := []stageEntry{{
				Destination: destination,
				Source:      "out/file.mjs",
			}}
			if err := stage(workspace, entries); err == nil {
				t.Fatalf("stage accepted destination %q", destination)
			}
		})
	}
}

func TestStageRejectsDuplicateDestinations(t *testing.T) {
	workspace := t.TempDir()
	writeSource(t, workspace, "out/file.mjs", "content")
	entries := []stageEntry{
		{Destination: "plugins/index.ts", Source: "out/file.mjs"},
		{Destination: "plugins/index.ts", Source: "out/file.mjs"},
	}
	if err := stage(workspace, entries); err == nil {
		t.Fatalf("stage accepted duplicate destination")
	}
}

func TestStageMissingSourceLeavesExistingOutputUntouched(t *testing.T) {
	workspace := t.TempDir()
	existing := filepath.Join(workspace, ".opencode", "plugins", "existing.ts")
	if err := os.MkdirAll(filepath.Dir(existing), 0o755); err != nil {
		t.Fatalf("create existing dir: %v", err)
	}
	if err := os.WriteFile(existing, []byte("keep"), 0o644); err != nil {
		t.Fatalf("write existing file: %v", err)
	}
	entries := []stageEntry{{
		Destination: "plugins/missing.ts",
		Source:      "out/missing.mjs",
	}}
	if err := stage(workspace, entries); err == nil {
		t.Fatalf("stage accepted missing source")
	}
	if _, err := os.Stat(existing); err != nil {
		t.Fatalf("existing output removed after failed stage: %v", err)
	}
}

func TestRunRequiresEntryFlag(t *testing.T) {
	var stderr bytes.Buffer
	code := run(nil, func(string) string { return t.TempDir() }, &stderr)
	if code != 2 {
		t.Fatalf("exit code = %d, want 2", code)
	}
	if !strings.Contains(stderr.String(), "--entry") {
		t.Fatalf("stderr = %q", stderr.String())
	}
}

func TestRunRejectsMalformedEntry(t *testing.T) {
	var stderr bytes.Buffer
	code := run([]string{"--entry=missing-separator"}, func(string) string { return t.TempDir() }, &stderr)
	if code != 2 {
		t.Fatalf("exit code = %d, want 2", code)
	}
	if !strings.Contains(stderr.String(), "destination=source") {
		t.Fatalf("stderr = %q", stderr.String())
	}
}
