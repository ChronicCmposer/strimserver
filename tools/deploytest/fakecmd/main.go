package main

import (
	"os"

	"strimserver/tools/deploytest"
)

func main() {
	os.Exit(deploytest.FakeMain(os.Args, os.Stdin, os.Stdout, os.Stderr))
}
