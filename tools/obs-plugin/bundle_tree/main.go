package main

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
)

func main() {
	if len(os.Args) != 4 {
		fmt.Fprintln(os.Stderr, "usage: bundle_tree <out-dir> <binary> <info-plist>")
		os.Exit(2)
	}
	if err := assemble(os.Args[1], os.Args[2], os.Args[3]); err != nil {
		fmt.Fprintln(os.Stderr, "bundle_tree:", err)
		os.Exit(1)
	}
}

func assemble(outDir, binary, infoPlist string) error {
	macosDir := filepath.Join(outDir, "Contents", "MacOS")
	if err := os.MkdirAll(macosDir, 0o755); err != nil {
		return fmt.Errorf("create bundle directory: %w", err)
	}
	executable := filepath.Base(binary)
	if executable == "" || executable == "." || executable == string(filepath.Separator) {
		return fmt.Errorf("invalid binary path %q", binary)
	}
	if err := copyFile(binary, filepath.Join(macosDir, executable), 0o755); err != nil {
		return err
	}
	if err := copyFile(infoPlist, filepath.Join(outDir, "Contents", "Info.plist"), 0o644); err != nil {
		return err
	}
	return nil
}

func copyFile(src, dst string, mode os.FileMode) error {
	in, err := os.Open(src)
	if err != nil {
		return fmt.Errorf("open %s: %w", src, err)
	}
	defer in.Close()
	out, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_EXCL, mode)
	if err != nil {
		return fmt.Errorf("create %s: %w", dst, err)
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		return fmt.Errorf("copy %s to %s: %w", src, dst, err)
	}
	if err := out.Chmod(mode); err != nil {
		out.Close()
		return fmt.Errorf("chmod %s: %w", dst, err)
	}
	if err := out.Close(); err != nil {
		return fmt.Errorf("close %s: %w", dst, err)
	}
	return nil
}
