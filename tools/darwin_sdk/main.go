package main

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

func main() {
	if len(os.Args) < 2 || os.Args[1] != "sdk" {
		fmt.Fprintln(os.Stderr, "darwin_sdk: usage: darwin_sdk sdk ...")
		os.Exit(2)
	}
	err := runSdk(os.Args[2:])
	if err != nil {
		fmt.Fprintln(os.Stderr, "darwin_sdk:", err)
		os.Exit(1)
	}
}

func parseFlags(args []string, allowed map[string]bool) (map[string]string, error) {
	values := map[string]string{}
	for i := 0; i < len(args); i += 2 {
		name := args[i]
		if !strings.HasPrefix(name, "--") {
			return nil, fmt.Errorf("unexpected argument %q", name)
		}
		if !allowed[name] {
			return nil, fmt.Errorf("unknown flag %q", name)
		}
		if i+1 >= len(args) {
			return nil, fmt.Errorf("missing value for %s", name)
		}
		if _, seen := values[name]; seen {
			return nil, fmt.Errorf("duplicate flag %s", name)
		}
		values[name] = args[i+1]
	}
	return values, nil
}

func requireFlags(values map[string]string, names ...string) error {
	for _, name := range names {
		if values[name] == "" {
			return fmt.Errorf("missing required flag %s", name)
		}
	}
	return nil
}

func runSdk(args []string) error {
	values, err := parseFlags(args, map[string]bool{
		"--image":   true,
		"--pd-root": true,
		"--out":     true,
	})
	if err != nil {
		return err
	}
	if err := requireFlags(values, "--image", "--pd-root", "--out"); err != nil {
		return err
	}
	return buildSdk(values["--image"], values["--pd-root"], values["--out"])
}

type ext4 struct {
	f            *os.File
	off          int64
	blockSize    uint64
	inodesPerGrp uint32
	inodeSize    uint16
	descSize     uint16
	gdtOff       int64
}

func le16(b []byte) uint16 { return binary.LittleEndian.Uint16(b) }
func le32(b []byte) uint32 { return binary.LittleEndian.Uint32(b) }

func openExt4(path string, offset int64) (*ext4, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	sb := make([]byte, 1024)
	if _, err := f.ReadAt(sb, offset+1024); err != nil {
		f.Close()
		return nil, err
	}
	if le16(sb[56:]) != 0xEF53 {
		f.Close()
		return nil, errors.New("not ext4")
	}
	bs := uint64(1024) << le32(sb[24:])
	e := &ext4{
		f:            f,
		off:          offset,
		blockSize:    bs,
		inodesPerGrp: le32(sb[40:]),
		inodeSize:    le16(sb[88:]),
		gdtOff:       int64(uint64(le32(sb[20:])+1) * bs),
	}
	if le32(sb[96:])&0x80 != 0 {
		e.descSize = le16(sb[0xFE:])
	}
	if e.descSize < 32 {
		e.descSize = 32
	}
	if e.inodeSize == 0 {
		e.inodeSize = 128
	}
	return e, nil
}

func (e *ext4) inodeBlock(group uint32) (uint64, error) {
	d := make([]byte, e.descSize)
	if _, err := e.f.ReadAt(d, e.off+e.gdtOff+int64(group)*int64(e.descSize)); err != nil {
		return 0, err
	}
	ib := uint64(le32(d[8:]))
	if e.descSize >= 64 {
		ib |= uint64(le32(d[0x28:])) << 32
	}
	return ib, nil
}

func (e *ext4) inode(ino uint64) ([]byte, error) {
	group := (ino - 1) / uint64(e.inodesPerGrp)
	index := (ino - 1) % uint64(e.inodesPerGrp)
	table, err := e.inodeBlock(uint32(group))
	if err != nil {
		return nil, err
	}
	d := make([]byte, e.inodeSize)
	_, err = e.f.ReadAt(d, e.off+int64(table*e.blockSize)+int64(index)*int64(e.inodeSize))
	return d, err
}

func inodeModeSize(in []byte) (uint16, uint64) {
	mode := le16(in[0:])
	size := uint64(le32(in[4:]))
	if mode&0xF000 == 0x8000 {
		size |= uint64(le32(in[108:])) << 32
	}
	return mode, size
}

func (e *ext4) readBlocks(start uint64, count uint64) ([]byte, error) {
	if count == 0 {
		return nil, nil
	}
	buf := make([]byte, count*e.blockSize)
	_, err := e.f.ReadAt(buf, e.off+int64(start*e.blockSize))
	return buf, err
}

type extent struct {
	eb    uint32
	start uint64
	ln    uint32
}

func (e *ext4) extents(data []byte, depth int) ([]extent, error) {
	if len(data) < 12 || le16(data) != 0xF30A {
		return nil, nil
	}
	entries := int(le16(data[2:]))
	levels := int(le16(data[6:]))
	var out []extent
	for i := 0; i < entries; i++ {
		off := 12 + i*12
		if off+12 > len(data) {
			break
		}
		if levels == 0 {
			eb := le32(data[off:])
			el := le16(data[off+4:])
			hi := le16(data[off+6:])
			lo := le32(data[off+8:])
			ln := uint32(el)
			if ln > 32768 {
				ln -= 32768
			}
			out = append(out, extent{eb: eb, start: uint64(hi)<<32 | uint64(lo), ln: ln})
		} else if depth > 0 {
			lo := le32(data[off+4:])
			hi := le16(data[off+8:])
			child, err := e.readBlocks(uint64(hi)<<32|uint64(lo), 1)
			if err != nil {
				return nil, err
			}
			childExtents, err := e.extents(child, depth-1)
			if err != nil {
				return nil, err
			}
			out = append(out, childExtents...)
		}
	}
	return out, nil
}

func (e *ext4) inodeData(ino uint64) ([]byte, error) {
	in, err := e.inode(ino)
	if err != nil {
		return nil, err
	}
	mode, size := inodeModeSize(in)
	flags := le32(in[32:])
	block := in[40:100]
	if mode&0xF000 == 0xA000 && size < 60 && flags&0x80000 == 0 {
		return block[:size], nil
	}
	if len(block) >= 2 && le16(block) == 0xF30A {
		extents, err := e.extents(block, 0)
		if err != nil {
			return nil, err
		}
		sort.Slice(extents, func(i, j int) bool { return extents[i].eb < extents[j].eb })
		var out []byte
		current := uint32(0)
		for _, ex := range extents {
			if ex.eb > current {
				out = append(out, make([]byte, int(ex.eb-current)*int(e.blockSize))...)
				current = ex.eb
			}
			b, err := e.readBlocks(ex.start, uint64(ex.ln))
			if err != nil {
				return nil, err
			}
			out = append(out, b...)
			current += ex.ln
		}
		if uint64(len(out)) > size {
			out = out[:size]
		}
		return out, nil
	}
	var out []byte
	for i := 0; i < 12; i++ {
		p := le32(block[i*4:])
		if p == 0 {
			continue
		}
		b, err := e.readBlocks(uint64(p), 1)
		if err != nil {
			return nil, err
		}
		out = append(out, b...)
	}
	if uint64(len(out)) > size {
		out = out[:size]
	}
	return out, nil
}

type dirent struct {
	name string
	ino  uint64
}

func (e *ext4) readdir(ino uint64) ([]dirent, error) {
	data, err := e.inodeData(ino)
	if err != nil {
		return nil, err
	}
	var out []dirent
	for pos := 0; pos+8 <= len(data); {
		dino := uint64(le32(data[pos:]))
		recLen := int(le16(data[pos+4:]))
		nameLen := int(data[pos+6])
		if recLen == 0 {
			break
		}
		if nameLen > 0 && dino != 0 && pos+8+nameLen <= len(data) {
			out = append(out, dirent{name: string(data[pos+8 : pos+8+nameLen]), ino: dino})
		}
		pos += recLen
	}
	return out, nil
}

func (e *ext4) walk(ino uint64, prefix string, fn func(path string, ino uint64, mode uint16) error) error {
	entries, err := e.readdir(ino)
	if err != nil {
		return err
	}
	for _, de := range entries {
		if de.name == "." || de.name == ".." {
			continue
		}
		p := prefix + "/" + de.name
		in, err := e.inode(de.ino)
		if err != nil {
			return err
		}
		mode, _ := inodeModeSize(in)
		if mode&0xF000 == 0x4000 {
			if err := e.walk(de.ino, p, fn); err != nil {
				return err
			}
			continue
		}
		if err := fn(p, de.ino, mode); err != nil {
			return err
		}
	}
	return nil
}

var sdkPrefixes = []string{
	"/usr/include",
	"/System/Library/Frameworks/CoreFoundation.framework/Versions/A/Headers",
	"/System/Library/Frameworks/CoreGraphics.framework/Versions/A/Headers",
	"/usr/lib/libSystem.tbd",
}

func extractImage(image, out string) error {
	e, err := openExt4(image, 526336*512)
	if err != nil {
		return err
	}
	defer e.f.Close()
	var links []string
	if err := e.walk(2, "", func(p string, ino uint64, mode uint16) error {
		matched := false
		for _, prefix := range sdkPrefixes {
			if p == prefix || strings.HasPrefix(p, prefix+"/") {
				matched = true
				break
			}
		}
		if !matched {
			return nil
		}
		dst := filepath.Join(out, filepath.FromSlash(p))
		if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
			return err
		}
		data, err := e.inodeData(ino)
		if err != nil {
			return err
		}
		switch mode & 0xF000 {
		case 0xA000:
			os.Remove(dst)
			if err := os.Symlink(string(data), dst); err != nil {
				return err
			}
			links = append(links, dst)
			return nil
		case 0x8000:
			perm := fs.FileMode(mode&0o777) | 0o200
			if err := os.WriteFile(dst, data, perm); err != nil {
				return err
			}
			return os.Chmod(dst, perm)
		}
		return nil
	}); err != nil {
		return err
	}
	for _, link := range links {
		resolved, err := filepath.EvalSymlinks(link)
		if err != nil {
			os.Remove(link)
			continue
		}
		rel, err := filepath.Rel(out, resolved)
		if err != nil || filepath.IsAbs(rel) || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
			os.Remove(link)
		}
	}
	return nil
}

func copyFile(src, dst string, perm fs.FileMode) error {
	data, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	return os.WriteFile(dst, data, perm)
}

func writeFile(path string, data []byte, perm fs.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	return os.WriteFile(path, data, perm)
}

func ensureSymlink(path, target string) error {
	if _, err := os.Lstat(path); err == nil {
		if err := os.RemoveAll(path); err != nil {
			return err
		}
	} else if !os.IsNotExist(err) {
		return err
	}
	return os.Symlink(target, path)
}

func readExports(path string) ([]string, map[string]string, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, nil, err
	}
	meta := map[string]string{}
	var symbols []string
	for _, line := range strings.Split(string(data), "\n") {
		line = strings.TrimSpace(strings.TrimRight(line, "\r"))
		switch {
		case strings.HasPrefix(line, "# install-name:"):
			meta["install"] = strings.TrimSpace(strings.TrimPrefix(line, "# install-name:"))
		case strings.HasPrefix(line, "# current-version:"):
			meta["cur"] = strings.TrimSpace(strings.TrimPrefix(line, "# current-version:"))
		case strings.HasPrefix(line, "# compatibility-version:"):
			meta["compat"] = strings.TrimSpace(strings.TrimPrefix(line, "# compatibility-version:"))
		case line != "" && !strings.HasPrefix(line, "#"):
			symbols = append(symbols, line)
		}
	}
	if meta["cur"] == "" {
		meta["cur"] = "1.0.0"
	}
	if meta["compat"] == "" {
		meta["compat"] = "1.0.0"
	}
	return symbols, meta, nil
}

func makeTbd(symbols []string, install, current, compat string) string {
	quoted := make([]string, len(symbols))
	for i, symbol := range symbols {
		quoted[i] = "'" + strings.ReplaceAll(symbol, "'", "''") + "'"
	}
	return fmt.Sprintf("--- !tapi-tbd\ntbd-version: 4\ntargets: [ arm64-macos ]\ninstall-name: '%s'\ncurrent-version: %s\ncompatibility-version: %s\nexports:\n  - targets: [ arm64-macos ]\n    symbols: [ %s ]\n...\n",
		install, current, compat, strings.Join(quoted, ", "))
}

func writeFrameworkStub(sdk, pdRoot, framework, exportsPath, installName string) error {
	symbols, meta, err := readExports(filepath.Join(pdRoot, exportsPath))
	if err != nil {
		return err
	}
	data := []byte(makeTbd(symbols, installName, meta["cur"], meta["compat"]))
	root := filepath.Join(sdk, "System", "Library", "Frameworks", framework+".framework")
	for _, path := range []string{
		filepath.Join(root, framework+".tbd"),
		filepath.Join(root, "Versions", "A", framework+".tbd"),
	} {
		if err := writeFile(path, data, 0o644); err != nil {
			return err
		}
	}
	return nil
}

func buildSdk(image, pdRoot, out string) error {
	if err := os.RemoveAll(out); err != nil {
		return err
	}
	if err := os.MkdirAll(out, 0o755); err != nil {
		return err
	}
	if err := extractImage(image, out); err != nil {
		return err
	}
	frameworksDir := filepath.Join(out, "System", "Library", "Frameworks")
	for _, framework := range []string{"Foundation", "CoreFoundation", "CoreGraphics", "EventKit"} {
		root := filepath.Join(frameworksDir, framework+".framework")
		if err := os.MkdirAll(filepath.Join(root, "Versions", "A", "Headers"), 0o755); err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Join(root, "Versions", "A", "Modules"), 0o755); err != nil {
			return err
		}
		if err := ensureSymlink(filepath.Join(root, "Headers"), "Versions/A/Headers"); err != nil {
			return err
		}
		if err := ensureSymlink(filepath.Join(root, "Modules"), "Versions/A/Modules"); err != nil {
			return err
		}
		if err := ensureSymlink(filepath.Join(root, "Versions", "Current"), "A"); err != nil {
			return err
		}
	}
	foundationHeaders := filepath.Join(frameworksDir, "Foundation.framework", "Versions", "A", "Headers")
	if err := os.RemoveAll(foundationHeaders); err != nil {
		return err
	}
	if err := os.Rename(filepath.Join(out, "usr", "include", "Foundation"), foundationHeaders); err != nil {
		return err
	}
	overlays := []struct {
		src string
		dst string
	}{
		{"src/Frameworks/EventKit/EventKit.h", filepath.Join(frameworksDir, "EventKit.framework", "Versions", "A", "Headers", "EventKit.h")},
		{"src/Libraries/SwiftOverlays/modules/Foundation.modulemap", filepath.Join(frameworksDir, "Foundation.framework", "Versions", "A", "Modules", "module.modulemap")},
		{"src/Frameworks/CoreFoundation/Base.subproj/module.modulemap", filepath.Join(frameworksDir, "CoreFoundation.framework", "Versions", "A", "Modules", "module.modulemap")},
		{"src/Libraries/SwiftOverlays/modules/ObjectiveC.modulemap", filepath.Join(out, "usr", "include", "objc", "module.modulemap")},
		{"src/Libraries/objc4/runtime/Module/ObjectiveC.apinotes", filepath.Join(out, "usr", "include", "objc", "ObjectiveC.apinotes")},
		{"src/Libraries/libSystem/libdispatch/dispatch/darwin/module.modulemap", filepath.Join(out, "usr", "include", "dispatch", "module.modulemap")},
		{"src/Libraries/libSystem/libplatform/include/os/lock.h", filepath.Join(out, "usr", "include", "os", "lock.h")},
		{"src/Libraries/libSystem/libplatform/include/os/os_sync_wait_on_address.h", filepath.Join(out, "usr", "include", "os", "os_sync_wait_on_address.h")},
	}
	for _, overlay := range overlays {
		if err := copyFile(filepath.Join(pdRoot, overlay.src), overlay.dst, 0o644); err != nil {
			return err
		}
	}
	generated := []struct {
		path string
		body string
	}{
		{
			filepath.Join(frameworksDir, "EventKit.framework", "Versions", "A", "Modules", "module.modulemap"),
			"framework module EventKit [system] {\n  umbrella header \"EventKit.h\"\n  export *\n  module * { export * }\n}\n",
		},
		{
			filepath.Join(frameworksDir, "CoreGraphics.framework", "Versions", "A", "Modules", "module.modulemap"),
			"framework module CoreGraphics [system] {\n  umbrella \"Headers\"\n  export *\n  module * { export * }\n}\n",
		},
		{
			filepath.Join(out, "SDKSettings.json"),
			"{\"CanonicalName\":\"macosx14.5\",\"Version\":\"14.5\",\"MaximumDeploymentTarget\":\"26.5.99\",\"DefaultDeploymentTarget\":\"14.5\"}\n",
		},
	}
	for _, file := range generated {
		if err := writeFile(file.path, []byte(file.body), 0o644); err != nil {
			return err
		}
	}
	stubs := []struct {
		framework   string
		exportsPath string
		installName string
	}{
		{"Foundation", "nix/pkgs/toolchain/framework-stubs/lists/foundation/x86_64/libFoundation.dylib.exports", "/System/Library/Frameworks/Foundation.framework/Versions/C/Foundation"},
		{"CoreFoundation", "nix/pkgs/toolchain/framework-stubs/lists/corefoundation/x86_64/libCoreFoundation.dylib.exports", "/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation"},
		{"CoreGraphics", "nix/pkgs/toolchain/framework-stubs/lists/coregraphics/x86_64/libCoreGraphicsObjC.dylib.exports", "/System/Library/Frameworks/CoreGraphics.framework/Versions/A/CoreGraphics"},
		{"EventKit", "nix/pkgs/toolchain/framework-stubs/lists/appFrameworks/x86_64/EventKit.exports", "/System/Library/Frameworks/EventKit.framework/Versions/A/EventKit"},
	}
	for _, stub := range stubs {
		if err := writeFrameworkStub(out, pdRoot, stub.framework, stub.exportsPath, stub.installName); err != nil {
			return err
		}
	}
	symbols, meta, err := readExports(filepath.Join(pdRoot, "nix/pkgs/toolchain/framework-stubs/lists/libobjc/x86_64/libobjc.A.dylib.exports"))
	if err != nil {
		return err
	}
	objcData := []byte(makeTbd(symbols, "/usr/lib/libobjc.A.dylib", meta["cur"], meta["compat"]))
	for _, name := range []string{"libobjc.tbd", "libobjc.A.tbd"} {
		if err := writeFile(filepath.Join(out, "usr", "lib", name), objcData, 0o644); err != nil {
			return err
		}
	}
	return nil
}
