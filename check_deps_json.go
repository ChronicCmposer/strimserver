package main

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
)

func run(binary string) int {
	command := exec.Command(binary, "--json", "--ignore")
	command.Stdin = os.Stdin
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	command.Env = append(os.Environ(), "AWS_PROFILE=strimserver")
	if err := command.Run(); err != nil {
		var exitError *exec.ExitError
		if errors.As(err, &exitError) {
			return exitError.ExitCode()
		}
		fmt.Fprintln(os.Stderr, "check_deps_json:", err)
		return 1
	}
	return 0
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: check_deps_json <check-deps-binary>")
		os.Exit(2)
	}
	os.Exit(run(os.Args[1]))
}
