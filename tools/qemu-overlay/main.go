package main

import (
	"bytes"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
)

type generatedFile struct {
	source      string
	destination string
}

var rootGeneratedFiles = []string{
	"config-host.h",
	"config-poison.h",
	"qemu-version.h",
	"qemu-options.def",
	"qemu-img-cmds.h",
	"x86_64-linux-user-config-target.h",
}

var renamedGeneratedFiles = []generatedFile{
	{"libcommon.a.p/decode-insns.c.inc", "decode-insns.c.inc"},
	{"libqemu-x86_64-linux-user.a.p/syscall_64_nr.h", "syscall_64_nr.h"},
	{"libqemu-x86_64-linux-user.a.p/vdso.c.inc", "vdso.c.inc"},
	{"gdbstub/gdbstub-xml.c", "gdbstub/gdbstub-xml.c"},
}

var libraryNames = map[string]string{
	"libcommon":                 "common",
	"libevent-loop-base":        "event_loop",
	"libhwcore":                 "hwcore",
	"libqemu-x86_64-linux-user": "target",
	"libqemuutil":               "qemuutil",
	"libqom":                    "qom",
	"libuser":                   "user",
}

func libraryName(object string) (string, bool, error) {
	if strings.HasPrefix(object, "linux-user/gen-vdso.p/") {
		return "", true, nil
	}
	slash := strings.IndexByte(object, '/')
	if slash < 0 {
		return "", false, fmt.Errorf("unexpected object path %q", object)
	}
	prefix := object[:slash]
	if !strings.HasSuffix(prefix, ".a.p") {
		return "", false, fmt.Errorf("unexpected object prefix %q", prefix)
	}
	lib := strings.TrimSuffix(prefix, ".a.p")
	name, ok := libraryNames[lib]
	if !ok {
		return "", false, fmt.Errorf("unmapped library %q", lib)
	}
	return name, false, nil
}

func parseCompileCommands(output string) (map[string]string, error) {
	commands := map[string]string{}
	for _, line := range strings.Split(output, "\n") {
		if !strings.Contains(line, " -c ") || !strings.Contains(line, " -o ") {
			continue
		}
		outIdx := strings.LastIndex(line, " -o ")
		outRest := strings.TrimSpace(line[outIdx+len(" -o "):])
		object := strings.Fields(outRest)[0]
		srcIdx := strings.LastIndex(line, " -c ")
		if srcIdx < 0 {
			continue
		}
		source := strings.TrimSpace(line[srcIdx+len(" -c "):])
		source = strings.Trim(source, "'\"")
		commands[object] = source
	}
	if len(commands) == 0 {
		return nil, errors.New("no compile commands discovered")
	}
	return commands, nil
}

func generatedSources(buildDir string) (map[string]string, error) {
	files := map[string]string{}
	add := func(source, destination string) error {
		info, err := os.Stat(filepath.Join(buildDir, filepath.FromSlash(source)))
		if err != nil {
			return err
		}
		if info.IsDir() {
			return fmt.Errorf("%s is a directory", source)
		}
		files[destination] = source
		return nil
	}
	for _, rel := range rootGeneratedFiles {
		if err := add(rel, rel); err != nil {
			return nil, err
		}
	}
	for _, item := range renamedGeneratedFiles {
		if err := add(item.source, item.destination); err != nil {
			return nil, err
		}
	}
	for _, dir := range []string{"qapi", "trace"} {
		root := filepath.Join(buildDir, dir)
		err := filepath.WalkDir(root, func(path string, d os.DirEntry, err error) error {
			if err != nil {
				return err
			}
			if d.IsDir() {
				return nil
			}
			rel, err := filepath.Rel(buildDir, path)
			if err != nil {
				return err
			}
			rel = filepath.ToSlash(rel)
			files[rel] = rel
			return nil
		})
		if err != nil {
			return nil, err
		}
	}
	shaderRoot := filepath.Join(buildDir, "ui", "shader")
	shaderEntries, err := os.ReadDir(shaderRoot)
	if err != nil {
		return nil, err
	}
	for _, entry := range shaderEntries {
		if entry.IsDir() || !strings.HasPrefix(entry.Name(), "texture-blit-") || !strings.HasSuffix(entry.Name(), ".h") {
			continue
		}
		rel := "ui/shader/" + entry.Name()
		files[rel] = rel
	}
	return files, nil
}

func buildSources(buildDir, sourceDir, ninja, target string, generated map[string]string) (map[string][]string, error) {
	cmd := exec.Command(ninja, "-C", buildDir, "-t", "commands", target)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		return nil, fmt.Errorf("ninja -t commands %s: %v: %s", target, err, stderr.String())
	}
	commands, err := parseCompileCommands(string(out))
	if err != nil {
		return nil, err
	}
	byLibrary := map[string][]string{}
	seen := map[string]bool{}
	for object, source := range commands {
		library, skip, err := libraryName(object)
		if err != nil {
			return nil, err
		}
		if skip {
			continue
		}
		absSource := filepath.Clean(filepath.Join(buildDir, source))
		var rel string
		buildPrefix := buildDir + string(os.PathSeparator)
		sourcePrefix := sourceDir + string(os.PathSeparator)
		switch {
		case strings.HasPrefix(absSource, buildPrefix):
			rel, err = filepath.Rel(buildDir, absSource)
			if err != nil {
				return nil, err
			}
			rel = filepath.ToSlash(rel)
			if _, ok := generated[rel]; !ok {
				return nil, fmt.Errorf("generated source %s is not in the overlay set", rel)
			}
		case strings.HasPrefix(absSource, sourcePrefix):
			rel, err = filepath.Rel(sourceDir, absSource)
			if err != nil {
				return nil, err
			}
			rel = filepath.ToSlash(rel)
		default:
			return nil, fmt.Errorf("source %s is outside source and build trees", absSource)
		}
		key := library + "\x00" + rel
		if seen[key] {
			continue
		}
		seen[key] = true
		byLibrary[library] = append(byLibrary[library], rel)
	}
	for library := range byLibrary {
		sort.Strings(byLibrary[library])
	}
	return byLibrary, nil
}

func renderSources(sources map[string][]string) []byte {
	var buf bytes.Buffer
	buf.WriteString("QEMU_SOURCES = {\n")
	keys := make([]string, 0, len(sources))
	for key := range sources {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	for _, key := range keys {
		fmt.Fprintf(&buf, "    %q: [\n", key)
		for _, src := range sources[key] {
			fmt.Fprintf(&buf, "        %q,\n", src)
		}
		buf.WriteString("    ],\n")
	}
	buf.WriteString("}\n")
	return buf.Bytes()
}

func renderOverlays(generated map[string]string) []byte {
	keys := make([]string, 0, len(generated)+1)
	for dest := range generated {
		keys = append(keys, dest)
	}
	keys = append(keys, "sources.bzl")
	sort.Strings(keys)
	var buf bytes.Buffer
	buf.WriteString("QEMU_OVERLAYS = {\n")
	for _, dest := range keys {
		fmt.Fprintf(&buf, "    %q: \"//third_party/qemu:%s\",\n", dest, labelPath(dest))
	}
	buf.WriteString("}\n")
	return buf.Bytes()
}

func labelPath(dest string) string {
	if dest == "sources.bzl" {
		return "sources.bzl"
	}
	return "gen/" + dest
}

func writeOutput(outDir string, files map[string][]byte) error {
	genRoot := filepath.Join(outDir, "gen")
	if err := os.RemoveAll(genRoot); err != nil {
		return err
	}
	for rel, content := range files {
		if strings.HasPrefix(rel, "gen/") {
			path := filepath.Join(outDir, filepath.FromSlash(rel))
			if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
				return err
			}
			if err := os.WriteFile(path, content, 0o644); err != nil {
				return err
			}
		}
	}
	for _, rel := range []string{"overlays.bzl", "sources.bzl"} {
		path := filepath.Join(outDir, rel)
		if err := os.WriteFile(path, files[rel], 0o644); err != nil {
			return err
		}
	}
	return nil
}

func checkOutput(outDir string, files map[string][]byte) error {
	for rel, want := range files {
		got, err := os.ReadFile(filepath.Join(outDir, filepath.FromSlash(rel)))
		if err != nil {
			return err
		}
		if !bytes.Equal(got, want) {
			return fmt.Errorf("%s differs from regenerated output", rel)
		}
	}
	return nil
}

func main() {
	qemuBuild := flag.String("qemu-build", "", "configured QEMU build directory")
	qemuSource := flag.String("qemu-source", "", "QEMU source directory")
	outDir := flag.String("out", "third_party/qemu", "third_party/qemu output directory")
	ninja := flag.String("ninja", "ninja", "ninja executable")
	target := flag.String("target", "qemu-x86_64", "QEMU target to inspect")
	check := flag.Bool("check", false, "verify existing output without writing")
	flag.Parse()
	if *qemuBuild == "" || *qemuSource == "" {
		fmt.Fprintln(os.Stderr, "-qemu-build and -qemu-source are required")
		os.Exit(2)
	}
	absBuild, err := filepath.Abs(*qemuBuild)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	absSource, err := filepath.Abs(*qemuSource)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	generated, err := generatedSources(absBuild)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	sources, err := buildSources(absBuild, absSource, *ninja, *target, generated)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	files := map[string][]byte{}
	for dest, source := range generated {
		raw, err := os.ReadFile(filepath.Join(absBuild, filepath.FromSlash(source)))
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		files["gen/"+dest] = raw
	}
	files["overlays.bzl"] = renderOverlays(generated)
	files["sources.bzl"] = renderSources(sources)
	if *check {
		if err := checkOutput(*outDir, files); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	if err := writeOutput(*outDir, files); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
