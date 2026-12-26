package main

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

const runfileRelative = "third_party/workspace-tools/bump_version"

func buildArgs(forwarded []string) []string {
	args := []string{"--branch", "dev", "--message-prefix", "strimserver"}
	return append(args, forwarded...)
}

func isExecutable(path string) bool {
	info, err := os.Stat(path)
	if err != nil {
		return false
	}
	return info.Mode().IsRegular() && info.Mode().Perm()&0111 != 0
}

func runfileCandidates() []string {
	return []string{
		"_main/" + runfileRelative,
		"strimserver/" + runfileRelative,
		runfileRelative,
	}
}

func resolveFromManifest(manifest string) (string, bool) {
	file, err := os.Open(manifest)
	if err != nil {
		return "", false
	}
	defer file.Close()
	wanted := map[string]bool{}
	for _, candidate := range runfileCandidates() {
		wanted[candidate] = true
	}
	scanner := bufio.NewScanner(file)
	for scanner.Scan() {
		line := scanner.Text()
		fields := strings.Fields(line)
		if len(fields) == 0 {
			continue
		}
		key := fields[0]
		if !wanted[key] {
			continue
		}
		value := strings.TrimSpace(strings.TrimPrefix(line, key))
		if value != "" && isExecutable(value) {
			return value, true
		}
	}
	return "", false
}

func resolveBinary(getenv func(string) string) (string, error) {
	if dir := getenv("RUNFILES_DIR"); dir != "" {
		for _, candidate := range runfileCandidates() {
			path := filepath.Join(dir, filepath.FromSlash(candidate))
			if isExecutable(path) {
				return path, nil
			}
		}
	}
	if manifest := getenv("RUNFILES_MANIFEST_FILE"); manifest != "" {
		if path, ok := resolveFromManifest(manifest); ok {
			return path, nil
		}
	}
	if executable, err := os.Executable(); err == nil {
		dir := filepath.Dir(executable)
		for {
			for _, candidate := range runfileCandidates() {
				path := filepath.Join(dir, filepath.FromSlash(candidate))
				if isExecutable(path) {
					return path, nil
				}
			}
			parent := filepath.Dir(dir)
			if parent == dir {
				break
			}
			dir = parent
		}
	}
	return "", errors.New("cannot locate pinned workspace-tools bump_version runfile")
}

func run(args []string, getenv func(string) string, stdin io.Reader, stdout, stderr io.Writer) int {
	binary, err := resolveBinary(getenv)
	if err != nil {
		fmt.Fprintln(stderr, "bump_version:", err)
		return 1
	}
	command := exec.Command(binary, buildArgs(args)...)
	command.Stdin = stdin
	command.Stdout = stdout
	command.Stderr = stderr
	if err := command.Run(); err != nil {
		var exitError *exec.ExitError
		if errors.As(err, &exitError) {
			return exitError.ExitCode()
		}
		fmt.Fprintln(stderr, "bump_version:", err)
		return 1
	}
	return 0
}

func main() {
	os.Exit(run(os.Args[1:], os.Getenv, os.Stdin, os.Stdout, os.Stderr))
}
