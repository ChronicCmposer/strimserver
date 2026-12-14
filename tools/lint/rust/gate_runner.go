// gate_runner aggregates the per-file verdict/log pairs produced by the
// no-comments gate into a single test result.
//
// It is stdlib-only and deliberately has no module wiring. The manifest (a
// path from NO_COMMENTS_MANIFEST, relative to the test runfiles root) contains
// one tab-separated "verdictRel<TAB>logRel" line per linted file.
package main

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
)

// run aggregates the manifest and returns an exit code. It is pure enough for
// tests to call directly: all I/O goes through root and the writers.
func run(manifestPath, root string, stdout, stderr io.Writer) int {
	f, err := os.Open(manifestPath)
	if err != nil {
		fmt.Fprintf(stderr, "gate_runner: cannot read manifest %q: %v\n", manifestPath, err)
		return 2
	}
	defer f.Close()

	scanner := bufio.NewScanner(f)
	scanner.Buffer(make([]byte, 0, 64*1024), 1024*1024)

	checked := 0
	failures := 0
	lineNo := 0
	for scanner.Scan() {
		lineNo++
		line := scanner.Text()
		if strings.TrimSpace(line) == "" {
			continue
		}
		parts := strings.Split(line, "\t")
		if len(parts) != 2 {
			fmt.Fprintf(stderr, "gate_runner: malformed manifest line %d: %q\n", lineNo, line)
			return 2
		}
		verdictRel := strings.TrimSpace(parts[0])
		logRel := strings.TrimSpace(parts[1])
		if verdictRel == "" || logRel == "" {
			fmt.Fprintf(stderr, "gate_runner: malformed manifest line %d: %q\n", lineNo, line)
			return 2
		}

		raw, err := os.ReadFile(filepath.Join(root, verdictRel))
		if err != nil {
			fmt.Fprintf(stderr, "gate_runner: cannot read verdict %q: %v\n", verdictRel, err)
			return 2
		}
		verdict := strings.TrimSpace(string(raw))
		checked++

		switch verdict {
		case "0":
			continue
		case "1", "2":
			logBytes, err := os.ReadFile(filepath.Join(root, logRel))
			if err != nil {
				fmt.Fprintf(stderr, "gate_runner: cannot read log %q: %v\n", logRel, err)
				return 2
			}
			if _, err := stdout.Write(logBytes); err != nil {
				fmt.Fprintf(stderr, "gate_runner: writing diagnostic: %v\n", err)
				return 2
			}
			failures++
		default:
			fmt.Fprintf(stderr, "gate_runner: unknown verdict %q in %q\n", verdict, verdictRel)
			return 2
		}
	}
	if err := scanner.Err(); err != nil {
		fmt.Fprintf(stderr, "gate_runner: reading manifest: %v\n", err)
		return 2
	}

	fmt.Fprintf(stdout, "checked %d files, %d violations\n", checked, failures)
	if failures > 0 {
		return 1
	}
	return 0
}

func main() {
	manifestRel := os.Getenv("NO_COMMENTS_MANIFEST")
	if manifestRel == "" {
		fmt.Fprintln(os.Stderr, "gate_runner: NO_COMMENTS_MANIFEST is not set")
		os.Exit(2)
	}
	testSrcdir := os.Getenv("TEST_SRCDIR")
	testWorkspace := os.Getenv("TEST_WORKSPACE")
	if testSrcdir == "" || testWorkspace == "" {
		fmt.Fprintln(os.Stderr, "gate_runner: TEST_SRCDIR/TEST_WORKSPACE is not set")
		os.Exit(2)
	}
	root := filepath.Join(testSrcdir, testWorkspace)
	manifestPath := filepath.Join(root, manifestRel)
	os.Exit(run(manifestPath, root, os.Stdout, os.Stderr))
}
