package main

import (
	"bytes"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

func convertGitFormatPatch(input []byte) ([]byte, error) {
	lines := strings.Split(strings.ReplaceAll(string(input), "\r\n", "\n"), "\n")
	var out bytes.Buffer
	foundDiff := false
	inFile := false
	for i := 0; i < len(lines); i++ {
		line := lines[i]
		if strings.HasPrefix(line, "diff --git ") {
			fields := strings.Fields(line)
			if len(fields) != 4 || !strings.HasPrefix(fields[2], "a/") || !strings.HasPrefix(fields[3], "b/") {
				return nil, fmt.Errorf("malformed diff header %q", line)
			}
			path := strings.TrimPrefix(fields[2], "a/")
			if strings.TrimPrefix(fields[3], "b/") != path {
				return nil, fmt.Errorf("inconsistent diff paths %q", line)
			}
			fmt.Fprintf(&out, "diff --git a/%s b/%s\n", path, path)
			for i+1 < len(lines) && strings.HasPrefix(lines[i+1], "index ") {
				i++
				out.WriteString(lines[i])
				out.WriteByte('\n')
			}
			if i+2 >= len(lines) || lines[i+1] != "--- a/"+path || lines[i+2] != "+++ b/"+path {
				return nil, fmt.Errorf("missing unified diff header for %s", path)
			}
			fmt.Fprintf(&out, "--- a/%s\n", path)
			fmt.Fprintf(&out, "+++ b/%s\n", path)
			i += 2
			foundDiff = true
			inFile = true
			continue
		}
		if !inFile {
			continue
		}
		if strings.HasPrefix(line, "diff --git ") {
			inFile = false
			i--
			continue
		}
		if line == "-- " {
			break
		}
		out.WriteString(line)
		out.WriteByte('\n')
	}
	if !foundDiff {
		return nil, fmt.Errorf("no unified diff found")
	}
	for strings.HasSuffix(out.String(), "\n\n") {
		out.Truncate(out.Len() - 1)
	}
	return out.Bytes(), nil
}

func main() {
	inDir := flag.String("in-dir", "", "directory containing git format-patch files")
	outDir := flag.String("out-dir", "", "directory for converted unified diff patches")
	flag.Parse()
	if *inDir == "" || *outDir == "" {
		fmt.Fprintln(os.Stderr, "-in-dir and -out-dir are required")
		os.Exit(2)
	}
	entries, err := os.ReadDir(*inDir)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	var names []string
	for _, entry := range entries {
		if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".patch") {
			names = append(names, entry.Name())
		}
	}
	sort.Strings(names)
	if len(names) == 0 {
		fmt.Fprintln(os.Stderr, "no .patch files found")
		os.Exit(1)
	}
	if err := os.MkdirAll(*outDir, 0o755); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	for _, name := range names {
		raw, err := os.ReadFile(filepath.Join(*inDir, name))
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		converted, err := convertGitFormatPatch(raw)
		if err != nil {
			fmt.Fprintf(os.Stderr, "%s: %v\n", name, err)
			os.Exit(1)
		}
		if err := os.WriteFile(filepath.Join(*outDir, name), converted, 0o644); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
	}
}
