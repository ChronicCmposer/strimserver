package main

import (
	"archive/tar"
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

func failf(format string, args ...any) {
	fmt.Fprintf(os.Stderr, format+"\n", args...)
	os.Exit(1)
}

func copyFile(srcPath, dstPath string) {
	info, err := os.Stat(srcPath)
	if err != nil {
		failf("stat %s: %v", srcPath, err)
	}
	if !info.Mode().IsRegular() {
		failf("%s is not a regular file", srcPath)
	}
	mode := info.Mode().Perm()
	in, err := os.Open(srcPath)
	if err != nil {
		failf("open %s: %v", srcPath, err)
	}
	defer in.Close()
	out, err := os.OpenFile(dstPath, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, mode)
	if err != nil {
		failf("create %s: %v", dstPath, err)
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		failf("copy %s: %v", srcPath, err)
	}
	if err := out.Close(); err != nil {
		failf("close %s: %v", dstPath, err)
	}
	if err := os.Chmod(dstPath, mode); err != nil {
		failf("chmod %s: %v", dstPath, err)
	}
}

func sha256File(srcPath, displayName, dstPath string) {
	in, err := os.Open(srcPath)
	if err != nil {
		failf("open %s: %v", srcPath, err)
	}
	defer in.Close()
	h := sha256.New()
	if _, err := io.Copy(h, in); err != nil {
		failf("hash %s: %v", srcPath, err)
	}
	line := hex.EncodeToString(h.Sum(nil)) + "  " + displayName + "\n"
	if err := os.WriteFile(dstPath, []byte(line), 0o644); err != nil {
		failf("write %s: %v", dstPath, err)
	}
}

func parseShellValue(raw string) string {
	v := strings.TrimSpace(raw)
	if strings.HasPrefix(v, "\"") {
		var b strings.Builder
		for i := 1; i < len(v); i++ {
			c := v[i]
			if c == '\\' && i+1 < len(v) {
				next := v[i+1]
				if next == '"' || next == '\\' || next == '$' || next == '`' || next == '\n' {
					b.WriteByte(next)
					i++
					continue
				}
			}
			if c == '"' {
				break
			}
			b.WriteByte(c)
		}
		return b.String()
	}
	if strings.HasPrefix(v, "'") {
		if end := strings.IndexByte(v[1:], '\''); end >= 0 {
			return v[1 : 1+end]
		}
		return v[1:]
	}
	for i := 0; i < len(v); i++ {
		if v[i] == '#' && (i == 0 || v[i-1] == ' ' || v[i-1] == '\t') {
			v = strings.TrimSpace(v[:i])
			break
		}
	}
	return v
}

func parseEnv(content string) map[string]string {
	values := map[string]string{}
	for _, line := range strings.Split(content, "\n") {
		s := strings.TrimSpace(line)
		if s == "" || strings.HasPrefix(s, "#") {
			continue
		}
		if strings.HasPrefix(s, "export ") {
			s = strings.TrimSpace(s[len("export "):])
		}
		eq := strings.IndexByte(s, '=')
		if eq <= 0 {
			continue
		}
		key := strings.TrimSpace(s[:eq])
		if key == "" {
			continue
		}
		values[key] = parseShellValue(s[eq+1:])
	}
	return values
}

func checkEnv(srcPath, dstPath string) {
	data, err := os.ReadFile(srcPath)
	if err != nil {
		failf("read %s: %v", srcPath, err)
	}
	values := parseEnv(string(data))
	if values["TWITCH_STREAM_KEY"] != "" {
		fmt.Fprintln(os.Stderr, "ERROR: TWITCH_STREAM_KEY is set in core/strimserver.env.")
		fmt.Fprintln(os.Stderr, "Redistributable bundles must ship an EMPTY key (injected at deploy time).")
		fmt.Fprintln(os.Stderr, "Empty it for :strimserver_deployment_tar_go_amd64 / :release, or use")
		fmt.Fprintln(os.Stderr, ":publish_strimserver for a private, single-tenant build that bakes your own key.")
		os.Exit(1)
	}
	if values["ENABLE_DDNS"] == "true" {
		fmt.Fprintln(os.Stderr, "ERROR: ENABLE_DDNS is 'true' in core/strimserver.env.")
		fmt.Fprintln(os.Stderr, "Redistributable bundles must ship DDNS disabled (box reachable by IP only).")
		fmt.Fprintln(os.Stderr, "Set ENABLE_DDNS=false for :strimserver_deployment_tar_go_amd64 / :release, or use")
		fmt.Fprintln(os.Stderr, ":publish_strimserver for a private, single-tenant build that bakes your own domain.")
		os.Exit(1)
	}
	if values["DDNS_DOMAIN"] != "" {
		fmt.Fprintln(os.Stderr, "ERROR: DDNS_DOMAIN is set in core/strimserver.env.")
		fmt.Fprintln(os.Stderr, "Redistributable bundles must ship an EMPTY domain (the real domain is an")
		fmt.Fprintln(os.Stderr, "operator secret injected at deploy time).")
		fmt.Fprintln(os.Stderr, "Empty it for :strimserver_deployment_tar_go_amd64 / :release, or use")
		fmt.Fprintln(os.Stderr, ":publish_strimserver for a private, single-tenant build that bakes your own domain.")
		os.Exit(1)
	}
	if err := os.WriteFile(dstPath, nil, 0o644); err != nil {
		failf("write %s: %v", dstPath, err)
	}
}

func captureOutput(dstPath, program string, args []string) {
	out, err := os.OpenFile(dstPath, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o644)
	if err != nil {
		failf("create %s: %v", dstPath, err)
	}
	cmd := exec.Command(program, args...)
	cmd.Stdout = out
	cmd.Stderr = os.Stderr
	runErr := cmd.Run()
	closeErr := out.Close()
	if runErr != nil {
		failf("run %s: %v", program, runErr)
	}
	if closeErr != nil {
		failf("close %s: %v", dstPath, closeErr)
	}
}

type tarEntry struct {
	hdr  tar.Header
	data []byte
}

func apkLayer(apkPath, dstPath string) {
	apkFile, err := os.Open(apkPath)
	if err != nil {
		failf("open %s: %v", apkPath, err)
	}
	defer apkFile.Close()
	gz, err := gzip.NewReader(apkFile)
	if err != nil {
		failf("gzip %s: %v", apkPath, err)
	}
	defer gz.Close()
	tr := tar.NewReader(gz)
	var entries []tarEntry
	hasIperf3 := false
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			failf("read tar %s: %v", apkPath, err)
		}
		name := strings.TrimPrefix(hdr.Name, "./")
		if name == "usr" || strings.HasPrefix(name, "usr/") {
			h := *hdr
			h.Name = name
			h.Uid = 0
			h.Gid = 0
			h.Uname = ""
			h.Gname = ""
			h.AccessTime = time.Time{}
			h.ChangeTime = time.Time{}
			h.Format = tar.FormatUSTAR
			h.PAXRecords = nil
			e := tarEntry{hdr: h}
			if h.Typeflag == tar.TypeReg || h.Typeflag == tar.TypeRegA {
				data, err := io.ReadAll(tr)
				if err != nil {
					failf("read %s: %v", name, err)
				}
				e.data = data
			}
			if name == "usr/bin/iperf3" && (h.Typeflag == tar.TypeReg || h.Typeflag == tar.TypeRegA) {
				hasIperf3 = true
			}
			entries = append(entries, e)
		}
	}
	if !hasIperf3 {
		failf("error: iperf3 apk extraction produced no usr/bin/iperf3")
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].hdr.Name < entries[j].hdr.Name })
	out, err := os.OpenFile(dstPath, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o644)
	if err != nil {
		failf("create %s: %v", dstPath, err)
	}
	tw := tar.NewWriter(out)
	for _, e := range entries {
		if err := tw.WriteHeader(&e.hdr); err != nil {
			out.Close()
			failf("write header %s: %v", e.hdr.Name, err)
		}
		if len(e.data) > 0 {
			if _, err := tw.Write(e.data); err != nil {
				out.Close()
				failf("write data %s: %v", e.hdr.Name, err)
			}
		}
	}
	if err := tw.Close(); err != nil {
		out.Close()
		failf("close tar %s: %v", dstPath, err)
	}
	info, err := out.Stat()
	if err != nil {
		out.Close()
		failf("stat %s: %v", dstPath, err)
	}
	if rem := info.Size() % 10240; rem != 0 {
		if _, err := out.Write(make([]byte, 10240-int(rem))); err != nil {
			out.Close()
			failf("pad %s: %v", dstPath, err)
		}
	}
	if err := out.Close(); err != nil {
		failf("close %s: %v", dstPath, err)
	}
}


func nanopbCodegen(args []string) {
	if len(args) < 16 || args[14] != "--" {
		failf("usage: build_tool nanopb-codegen <x86|qemu> <out> <proto-root> <wkt-root> <options> <protoc> <plugin> <qemu> <ld> <libc> <libdl> <libpthread> <libm> <libz> -- <protos...>")
	}
	mode := args[0]
	outDir := args[1]
	protoRoot := args[2]
	wktRoot := args[3]
	options := args[4]
	protoc := args[5]
	plugin := args[6]
	qemu := args[7]
	ldLinux := args[8]
	libc := args[9]
	libdl := args[10]
	libpthread := args[11]
	libm := args[12]
	libz := args[13]
	protos := args[15:]
	protoArgs := []string{
		"-I", protoRoot,
		"-I", wktRoot,
		"--plugin=protoc-gen-nanopb=" + plugin,
		"--nanopb_out=-f," + options + ":" + outDir,
	}
	protoArgs = append(protoArgs, protos...)
	if err := os.MkdirAll(outDir, 0o755); err != nil {
		failf("mkdir %s: %v", outDir, err)
	}
	if mode == "x86" {
		cmd := exec.Command(protoc, protoArgs...)
		cmd.Env = append(os.Environ(), "PATH=.")
		cmd.Stdout = os.Stdout
		cmd.Stderr = os.Stderr
		if err := cmd.Run(); err != nil {
			failf("run protoc: %v", err)
		}
		return
	}
	if mode != "qemu" {
		failf("unknown nanopb-codegen mode %q", mode)
	}
	sysroot, err := os.MkdirTemp("", "qemu-sysroot-")
	if err != nil {
		failf("mktemp: %v", err)
	}
	defer os.RemoveAll(sysroot)
	libDir := filepath.Join(sysroot, "lib", "x86_64-linux-gnu")
	for _, d := range []string{
		filepath.Join(sysroot, "lib64"),
		libDir,
		filepath.Join(sysroot, "lib"),
		filepath.Join(sysroot, "usr", "lib"),
	} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			failf("mkdir %s: %v", d, err)
		}
	}
	copyFile(ldLinux, filepath.Join(libDir, "ld-linux-x86-64.so.2"))
	if err := os.Symlink("../lib/x86_64-linux-gnu/ld-linux-x86-64.so.2", filepath.Join(sysroot, "lib64", "ld-linux-x86-64.so.2")); err != nil {
		failf("symlink ld: %v", err)
	}
	libs := [][2]string{
		{"libc.so.6", libc},
		{"libdl.so.2", libdl},
		{"libpthread.so.0", libpthread},
		{"libm.so.6", libm},
		{"libz.so.1", libz},
	}
	for _, lib := range libs {
		copyFile(lib[1], filepath.Join(libDir, lib[0]))
		for _, d := range []string{filepath.Join(sysroot, "lib"), filepath.Join(sysroot, "usr", "lib")} {
			if err := os.Symlink("../x86_64-linux-gnu/"+lib[0], filepath.Join(d, lib[0])); err != nil {
				failf("symlink %s: %v", lib[0], err)
			}
		}
	}
	ldPath := filepath.Join(sysroot, "lib64", "ld-linux-x86-64.so.2")
	qemuArgs := []string{
		"-E", "LD_LIBRARY_PATH=" + libDir,
		"-L", sysroot,
		ldPath,
		"--library-path", libDir,
		protoc,
	}
	qemuArgs = append(qemuArgs, protoArgs...)
	cmd := exec.Command(qemu, qemuArgs...)
	cmd.Env = append(os.Environ(), "PATH=.", "QEMU_LD_PREFIX="+sysroot, "QEMU_LD_LIBRARY_PATH="+libDir)
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	if err := cmd.Run(); err != nil {
		failf("run qemu protoc: %v", err)
	}
}

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: build_tool <copy|sha256|check-env|capture|apk-layer|nanopb-codegen> ...")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "apk-layer":
		if len(os.Args) != 4 {
			failf("usage: build_tool apk-layer <apk> <dst>")
		}
		apkLayer(os.Args[2], os.Args[3])
	case "copy":
		if len(os.Args) != 4 {
			failf("usage: build_tool copy <src> <dst>")
		}
		copyFile(os.Args[2], os.Args[3])
	case "sha256":
		if len(os.Args) != 5 {
			failf("usage: build_tool sha256 <src> <display-name> <dst>")
		}
		sha256File(os.Args[2], os.Args[3], os.Args[4])
	case "check-env":
		if len(os.Args) != 4 {
			failf("usage: build_tool check-env <env-file> <marker>")
		}
		checkEnv(os.Args[2], os.Args[3])
	case "capture":
		if len(os.Args) < 5 {
			failf("usage: build_tool capture <dst> <program> <args...>")
		}
		captureOutput(os.Args[2], os.Args[3], os.Args[4:])
	case "nanopb-codegen":
		nanopbCodegen(os.Args[2:])
	default:
		failf("unknown command %q", os.Args[1])
	}
}
