package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
)

var categoryDirectories = []string{"plugins", "commands", "skills", "agents"}

var topLevelConfigFiles = map[string]bool{
	"opencode.json":  true,
	"opencode.jsonc": true,
}

type stageEntry struct {
	Destination string
	Source      string
}

func (entry stageEntry) linksDirectory() bool {
	return strings.HasSuffix(entry.Destination, "/")
}

func (entry stageEntry) normalizedDestination() string {
	return strings.TrimSuffix(entry.Destination, "/")
}

type entryList []stageEntry

func (list *entryList) String() string {
	parts := make([]string, 0, len(*list))
	for _, entry := range *list {
		parts = append(parts, entry.Destination+"="+entry.Source)
	}
	return strings.Join(parts, ",")
}

func (list *entryList) Set(value string) error {
	destination, source, ok := strings.Cut(value, "=")
	if !ok {
		return fmt.Errorf("entry %q must be destination=source", value)
	}
	*list = append(*list, stageEntry{Destination: destination, Source: source})
	return nil
}

func validateEntries(entries []stageEntry) error {
	seen := map[string]bool{}
	for _, entry := range entries {
		if err := validateEntry(entry); err != nil {
			return err
		}
		destination := entry.normalizedDestination()
		if seen[destination] {
			return fmt.Errorf("duplicate destination %q", destination)
		}
		seen[destination] = true
	}
	return nil
}

func validateEntry(entry stageEntry) error {
	if entry.Source == "" {
		return errors.New("entry has empty source")
	}
	if filepath.IsAbs(entry.Source) {
		return fmt.Errorf("source %q must be relative", entry.Source)
	}
	for _, segment := range strings.Split(filepath.ToSlash(entry.Source), "/") {
		if segment == "" || segment == "." || segment == ".." {
			return fmt.Errorf("source %q has invalid path segment", entry.Source)
		}
	}
	if entry.Destination == "" {
		return errors.New("entry has empty destination")
	}
	if filepath.IsAbs(entry.Destination) {
		return fmt.Errorf("destination %q must be relative", entry.Destination)
	}
	destination := entry.normalizedDestination()
	if destination == "" {
		return errors.New("entry has empty destination")
	}
	segments := strings.Split(filepath.ToSlash(destination), "/")
	for _, segment := range segments {
		if segment == "" || segment == "." || segment == ".." {
			return fmt.Errorf("destination %q has invalid path segment", entry.Destination)
		}
	}
	if len(segments) == 1 && topLevelConfigFiles[segments[0]] {
		if entry.linksDirectory() {
			return fmt.Errorf("destination %q must not end in /", entry.Destination)
		}
		return nil
	}
	for _, category := range categoryDirectories {
		if segments[0] == category {
			return nil
		}
	}
	return fmt.Errorf("destination %q is not under a known category", entry.Destination)
}

func resolveWorkspace(getenv func(string) string) (string, error) {
	if root := getenv("BUILD_WORKSPACE_DIRECTORY"); root != "" {
		return filepath.Abs(root)
	}
	return os.Getwd()
}

func stage(workspace string, entries []stageEntry) error {
	if err := validateEntries(entries); err != nil {
		return err
	}

	sourcePaths := make(map[int]string, len(entries))
	for index, entry := range entries {
		source := filepath.Join(workspace, filepath.FromSlash(entry.Source))
		info, err := os.Stat(source)
		if err != nil {
			return fmt.Errorf("source for %s: %w", entry.Destination, err)
		}
		if info.IsDir() {
			return fmt.Errorf("source for %s is a directory", entry.Destination)
		}
		if entry.linksDirectory() {
			source = filepath.Dir(source)
		}
		sourcePaths[index] = source
	}

	opencodeDir := filepath.Join(workspace, ".opencode")
	if err := os.RemoveAll(opencodeDir); err != nil {
		return fmt.Errorf("remove staged directory: %w", err)
	}
	for _, category := range categoryDirectories {
		if err := os.MkdirAll(filepath.Join(opencodeDir, category), 0o755); err != nil {
			return fmt.Errorf("create category directory %s: %w", category, err)
		}
	}

	for index, entry := range entries {
		destination := filepath.Join(opencodeDir, filepath.FromSlash(entry.normalizedDestination()))
		source := sourcePaths[index]
		if err := os.MkdirAll(filepath.Dir(destination), 0o755); err != nil {
			return fmt.Errorf("create destination directory for %s: %w", entry.Destination, err)
		}
		linkTarget, err := filepath.Rel(filepath.Dir(destination), source)
		if err != nil {
			return fmt.Errorf("compute link target for %s: %w", entry.Destination, err)
		}
		if err := os.Symlink(linkTarget, destination); err != nil {
			return fmt.Errorf("symlink %s: %w", entry.Destination, err)
		}
	}
	return nil
}

func run(args []string, getenv func(string) string, stderr io.Writer) int {
	flags := flag.NewFlagSet("stage", flag.ContinueOnError)
	flags.SetOutput(stderr)
	var entries entryList
	flags.Var(&entries, "entry", "staging entry as destination=source (repeatable)")
	if err := flags.Parse(args); err != nil {
		return 2
	}
	if len(entries) == 0 {
		fmt.Fprintln(stderr, "stage: at least one --entry is required")
		return 2
	}
	workspace, err := resolveWorkspace(getenv)
	if err != nil {
		fmt.Fprintf(stderr, "stage: %v\n", err)
		return 1
	}
	if err := stage(workspace, entries); err != nil {
		fmt.Fprintf(stderr, "stage: %v\n", err)
		return 1
	}
	return 0
}

func main() {
	os.Exit(run(os.Args[1:], os.Getenv, os.Stderr))
}
