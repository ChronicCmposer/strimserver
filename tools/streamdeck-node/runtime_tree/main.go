package main

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
)

func main() {
	if len(os.Args) < 5 {
		fmt.Fprintln(os.Stderr, "usage: runtime_tree <out-dir> <node> <loader> <lib>...")
		os.Exit(2)
	}
	out, node, loader, libs := os.Args[1], os.Args[2], os.Args[3], os.Args[4:]
	if err := build(out, node, loader, libs); err != nil {
		fmt.Fprintln(os.Stderr, "runtime_tree:", err)
		os.Exit(1)
	}
}

func build(out, node, loader string, libs []string) error {
	if err := os.MkdirAll(filepath.Join(out, "lib"), 0o755); err != nil {
		return fmt.Errorf("create runtime tree: %w", err)
	}
	if err := copyFile(node, filepath.Join(out, "node")); err != nil {
		return err
	}
	loaderBase := filepath.Base(loader)
	loaderDst := filepath.Join(out, loaderBase)
	if err := copyFile(loader, loaderDst); err != nil {
		return err
	}
	if err := copyFile(loader, filepath.Join(out, "lib", loaderBase)); err != nil {
		return err
	}
	seen := map[string]bool{
		"node":     true,
		loaderBase: true,
	}
	for _, lib := range libs {
		base := filepath.Base(lib)
		if base == "" || base == "." || base == string(filepath.Separator) {
			return fmt.Errorf("invalid library path %q", lib)
		}
		if seen[base] {
			return fmt.Errorf("duplicate runtime file %q", base)
		}
		seen[base] = true
		if err := copyFile(lib, filepath.Join(out, "lib", base)); err != nil {
			return err
		}
	}
	return nil
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return fmt.Errorf("open %s: %w", src, err)
	}
	defer in.Close()

	out, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o755)
	if err != nil {
		return fmt.Errorf("create %s: %w", dst, err)
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		return fmt.Errorf("copy %s to %s: %w", src, dst, err)
	}
	if err := out.Chmod(0o755); err != nil {
		out.Close()
		return fmt.Errorf("chmod %s: %w", dst, err)
	}
	if err := out.Close(); err != nil {
		return fmt.Errorf("close %s: %w", dst, err)
	}
	return nil
}
