package main

import (
	"fmt"
	"os"
)

func main() {
	if len(os.Args) < 2 {
		usage()
		os.Exit(2)
	}
	switch os.Args[1] {
	case "build":
		if len(os.Args) != 6 {
			usage()
			os.Exit(2)
		}
		if err := BuildArchive(os.Args[2], os.Args[3], os.Args[4], os.Args[5]); err != nil {
			fmt.Fprintln(os.Stderr, "packager:", err)
			os.Exit(1)
		}
	case "verify":
		if len(os.Args) != 3 {
			usage()
			os.Exit(2)
		}
		if err := VerifyArchive(os.Args[2]); err != nil {
			fmt.Fprintln(os.Stderr, "packager:", err)
			os.Exit(1)
		}
	default:
		usage()
		os.Exit(2)
	}
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage: packager build <out.tar.gz> <deploy-binary> <obs-bundle-dir> <streamdeck-bundle.tar.gz>")
	fmt.Fprintln(os.Stderr, "       packager verify <out.tar.gz>")
}
