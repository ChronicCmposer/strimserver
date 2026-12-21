package main

import (
	"fmt"
	"io"
	"os"
)

func main() {
	if len(os.Args) != 3 {
		fmt.Fprintf(os.Stderr, "usage: %s <input> <output>\n", os.Args[0])
		os.Exit(2)
	}
	inPath, outPath := os.Args[1], os.Args[2]

	info, err := os.Stat(inPath)
	if err != nil {
		fmt.Fprintf(os.Stderr, "stat %s: %v\n", inPath, err)
		os.Exit(1)
	}
	if !info.Mode().IsRegular() {
		fmt.Fprintf(os.Stderr, "%s is not a regular file\n", inPath)
		os.Exit(1)
	}
	mode := info.Mode().Perm()

	in, err := os.Open(inPath)
	if err != nil {
		fmt.Fprintf(os.Stderr, "open %s: %v\n", inPath, err)
		os.Exit(1)
	}
	defer in.Close()

	out, err := os.OpenFile(outPath, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, mode)
	if err != nil {
		fmt.Fprintf(os.Stderr, "create %s: %v\n", outPath, err)
		os.Exit(1)
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		fmt.Fprintf(os.Stderr, "copy %s: %v\n", inPath, err)
		os.Exit(1)
	}
	if err := out.Close(); err != nil {
		fmt.Fprintf(os.Stderr, "close %s: %v\n", outPath, err)
		os.Exit(1)
	}
	if err := os.Chmod(outPath, mode); err != nil {
		fmt.Fprintf(os.Stderr, "chmod %s: %v\n", outPath, err)
		os.Exit(1)
	}
}
