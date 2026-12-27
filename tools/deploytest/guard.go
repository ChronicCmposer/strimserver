package deploytest

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

func isWithin(root string, path string) bool {
	cleanRoot := filepath.Clean(root)
	cleanPath := filepath.Clean(path)
	relative, err := filepath.Rel(cleanRoot, cleanPath)
	if err != nil {
		return false
	}
	if relative == "." || relative == "" {
		return true
	}
	return !filepath.IsAbs(relative) && relative != ".." && !strings.HasPrefix(relative, ".."+string(filepath.Separator))
}

func ValidateExecutable(path string, roots ...string) error {
	if !filepath.IsAbs(path) {
		return fmt.Errorf("executable path %q is not absolute", path)
	}
	clean := filepath.Clean(path)
	allowed := false
	for _, root := range roots {
		if isWithin(root, clean) {
			allowed = true
			break
		}
	}
	if !allowed {
		return fmt.Errorf("executable %s is outside allowed roots %v", clean, roots)
	}
	info, err := os.Stat(clean)
	if err != nil {
		return fmt.Errorf("stat executable %s: %w", clean, err)
	}
	if info.IsDir() {
		return fmt.Errorf("executable %s is a directory", clean)
	}
	if info.Mode().Perm()&0o111 == 0 {
		return fmt.Errorf("executable %s is not executable (mode %#o)", clean, info.Mode().Perm())
	}
	return nil
}

func (layout Layout) Validate() error {
	if err := ValidateExecutable(layout.FakeBinary, layout.RunfilesDir); err != nil {
		return fmt.Errorf("fake command binary: %w", err)
	}
	if err := ValidateExecutable(layout.Bash, layout.RunfilesDir); err != nil {
		return fmt.Errorf("pinned bash: %w", err)
	}
	if err := ValidateExecutable(layout.Busybox, layout.RunfilesDir); err != nil {
		return fmt.Errorf("pinned busybox: %w", err)
	}
	return nil
}

func validateShellBinDirectory(layout Layout) error {
	entries, err := os.ReadDir(layout.ShellBinDir)
	if err != nil {
		return fmt.Errorf("read shell userland directory %s: %w", layout.ShellBinDir, err)
	}
	seen := map[string]bool{}
	for _, entry := range entries {
		name := entry.Name()
		seen[name] = true
		path := filepath.Join(layout.ShellBinDir, name)
		if err := ValidateExecutable(path, layout.RunfilesDir); err != nil {
			return fmt.Errorf("shell userland entry %s: %w", name, err)
		}
	}
	for _, required := range []string{"awk", "basename", "bash", "busybox", "cat", "chmod", "chown", "cmp", "cp", "cut", "date", "dirname", "env", "find", "grep", "head", "hostname", "id", "install", "ln", "ls", "mkdir", "mktemp", "mv", "od", "realpath", "rm", "rmdir", "sed", "seq", "sh", "sha256sum", "sleep", "sort", "stat", "tail", "tar", "tee", "test", "timeout", "touch", "tr", "uname", "wc", "which", "xz"} {
		if !seen[required] {
			return fmt.Errorf("shell userland is missing required entry %s", required)
		}
	}
	return nil
}

func validateFakeBinDirectory(session *Session) error {
	entries, err := os.ReadDir(session.FakeBinDir)
	if err != nil {
		return fmt.Errorf("read fake command directory %s: %w", session.FakeBinDir, err)
	}
	expected := map[string]bool{}
	for _, name := range FakeCommandNames() {
		expected[name] = true
	}
	seen := map[string]bool{}
	for _, entry := range entries {
		name := entry.Name()
		if !expected[name] {
			return fmt.Errorf("unexpected executable %s in fake command directory", name)
		}
		seen[name] = true
		path := filepath.Join(session.FakeBinDir, name)
		info, err := os.Lstat(path)
		if err != nil {
			return fmt.Errorf("lstat fake command %s: %w", name, err)
		}
		if info.Mode()&os.ModeSymlink == 0 {
			return fmt.Errorf("fake command %s is not a symlink", path)
		}
		target, err := os.Readlink(path)
		if err != nil {
			return fmt.Errorf("read fake command link %s: %w", path, err)
		}
		if target != session.Layout.FakeBinary {
			return fmt.Errorf("fake command %s points to %s, want %s", path, target, session.Layout.FakeBinary)
		}
		if err := ValidateExecutable(path, session.Root, session.Layout.RunfilesDir); err != nil {
			return fmt.Errorf("fake command %s: %w", name, err)
		}
	}
	for _, name := range FakeCommandNames() {
		if !seen[name] && !session.hidden[name] {
			return fmt.Errorf("fake command %s is missing from %s", name, session.FakeBinDir)
		}
	}
	return nil
}

func resolveInPath(pathValue string, name string) (string, error) {
	for _, dir := range filepath.SplitList(pathValue) {
		if dir == "" {
			continue
		}
		candidate := filepath.Join(dir, name)
		info, err := os.Stat(candidate)
		if err != nil || info.IsDir() || info.Mode().Perm()&0o111 == 0 {
			continue
		}
		return candidate, nil
	}
	return "", fmt.Errorf("command %q not found on PATH %s", name, pathValue)
}

func (session *Session) Validate() error {
	if err := session.Layout.Validate(); err != nil {
		return err
	}
	environment, err := session.environmentValues(nil)
	if err != nil {
		return err
	}
	pathValue := environment["PATH"]
	expectedPath := session.FakeBinDir + string(os.PathListSeparator) + session.Layout.ShellBinDir
	if pathValue != expectedPath {
		return fmt.Errorf("PATH = %q, want runfiles-only %q", pathValue, expectedPath)
	}
	for _, entry := range filepath.SplitList(pathValue) {
		if filepath.Clean(entry) != filepath.Clean(session.FakeBinDir) && filepath.Clean(entry) != filepath.Clean(session.Layout.ShellBinDir) {
			return fmt.Errorf("PATH entry %s is not an allowed fake or shell userland directory", entry)
		}
	}
	if err := validateFakeBinDirectory(session); err != nil {
		return err
	}
	if err := validateShellBinDirectory(session.Layout); err != nil {
		return err
	}
	for _, name := range FakeCommandNames() {
		if session.hidden[name] {
			if _, statErr := os.Lstat(filepath.Join(session.FakeBinDir, name)); statErr != nil {
				continue
			}
		}
		resolved, err := resolveInPath(pathValue, name)
		if err != nil {
			return err
		}
		if filepath.Clean(resolved) != filepath.Clean(filepath.Join(session.FakeBinDir, name)) {
			return fmt.Errorf("fake command %s resolves to %s, want %s", name, resolved, filepath.Join(session.FakeBinDir, name))
		}
	}
	for _, name := range []string{"bash", "sh", "awk", "cat", "chmod", "cmp", "cp", "find", "grep", "install", "sed", "test"} {
		resolved, err := resolveInPath(pathValue, name)
		if err != nil {
			return err
		}
		want := filepath.Join(session.Layout.ShellBinDir, name)
		if filepath.Clean(resolved) != filepath.Clean(want) {
			return fmt.Errorf("shell command %s resolves to %s, want %s", name, resolved, want)
		}
		if err := ValidateExecutable(resolved, session.Root, session.Layout.RunfilesDir); err != nil {
			return fmt.Errorf("shell command %s: %w", name, err)
		}
	}
	return nil
}
