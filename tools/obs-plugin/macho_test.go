package main

import (
	"bytes"
	"encoding/binary"
	"flag"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

const (
	machMagic64       = 0xfeedfacf
	cpuTypeArm64      = 0x0100000c
	machTypeBundle    = 8
	lcSymtab          = 0x02
	lcLoadDylib       = 0x0c
	lcCodeSignature   = 0x1d
	nTypeMask         = 0x0e
	nTypeSection      = 0x0e
	nTypeUndefined    = 0x00
	nExtMask          = 0x01
	sigSuperBlobMagic = 0xfade0cc0
	sigCodeDirectory  = 0xfade0c02
	sigAdhocFlag      = 0x00000002
)

type loadCommand struct {
	cmd     uint32
	offset  int
	cmdSize uint32
}

type machoFile struct {
	data     []byte
	fileType uint32
	cpuType  uint32
	commands []loadCommand
	dylibs   []string
	symbols  map[string]uint8
}

func parseMacho(t *testing.T, path string) *machoFile {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	if len(data) < 32 {
		t.Fatalf("%s: truncated Mach-O header", path)
	}
	magic := binary.LittleEndian.Uint32(data[0:4])
	if magic != machMagic64 {
		t.Fatalf("%s: magic = %#x, want %#x", path, magic, uint32(machMagic64))
	}
	cpu := binary.LittleEndian.Uint32(data[4:8])
	fileType := binary.LittleEndian.Uint32(data[12:16])
	ncmds := binary.LittleEndian.Uint32(data[16:20])
	result := &machoFile{
		data:     data,
		fileType: fileType,
		cpuType:  cpu,
		symbols:  map[string]uint8{},
	}
	offset := 32
	for i := uint32(0); i < ncmds; i++ {
		if offset+8 > len(data) {
			t.Fatalf("%s: truncated load command", path)
		}
		cmd := binary.LittleEndian.Uint32(data[offset : offset+4])
		cmdSize := binary.LittleEndian.Uint32(data[offset+4 : offset+8])
		if cmdSize < 8 || offset+int(cmdSize) > len(data) {
			t.Fatalf("%s: invalid load command size %d", path, cmdSize)
		}
		result.commands = append(result.commands, loadCommand{cmd: cmd, offset: offset, cmdSize: cmdSize})
		if cmd == lcLoadDylib {
			nameOffset := binary.LittleEndian.Uint32(data[offset+8 : offset+12])
			end := offset + int(cmdSize)
			name := data[offset+int(nameOffset) : end]
			if nul := bytes.IndexByte(name, 0); nul >= 0 {
				name = name[:nul]
			}
			result.dylibs = append(result.dylibs, string(name))
		}
		offset += int(cmdSize)
	}
	result.parseSymbols(t, path)
	return result
}

func (m *machoFile) parseSymbols(t *testing.T, path string) {
	t.Helper()
	found := false
	for _, c := range m.commands {
		if c.cmd != lcSymtab {
			continue
		}
		found = true
		symoff := binary.LittleEndian.Uint32(m.data[c.offset+8 : c.offset+12])
		nsyms := binary.LittleEndian.Uint32(m.data[c.offset+12 : c.offset+16])
		stroff := binary.LittleEndian.Uint32(m.data[c.offset+16 : c.offset+20])
		strsize := binary.LittleEndian.Uint32(m.data[c.offset+20 : c.offset+24])
		if int(stroff)+int(strsize) > len(m.data) {
			t.Fatalf("%s: string table out of range", path)
		}
		for i := uint32(0); i < nsyms; i++ {
			entry := int(symoff) + int(i)*16
			if entry+16 > len(m.data) {
				t.Fatalf("%s: symbol table out of range", path)
			}
			nameIndex := binary.LittleEndian.Uint32(m.data[entry : entry+4])
			nType := m.data[entry+4]
			nameStart := int(stroff) + int(nameIndex)
			if nameStart >= len(m.data) {
				continue
			}
			nameEnd := bytes.IndexByte(m.data[nameStart:int(stroff)+int(strsize)], 0)
			if nameEnd < 0 {
				continue
			}
			if nType&0xe0 == 0 {
				m.symbols[string(m.data[nameStart:nameStart+nameEnd])] = nType
			}
		}
	}
	if !found {
		t.Fatalf("%s: missing LC_SYMTAB", path)
	}
}

func (m *machoFile) codeSignature(t *testing.T, path string) []byte {
	t.Helper()
	for _, c := range m.commands {
		if c.cmd != lcCodeSignature {
			continue
		}
		dataoff := binary.LittleEndian.Uint32(m.data[c.offset+8 : c.offset+12])
		datasize := binary.LittleEndian.Uint32(m.data[c.offset+12 : c.offset+16])
		if int(dataoff)+int(datasize) > len(m.data) {
			t.Fatalf("%s: code signature out of range", path)
		}
		return m.data[dataoff : dataoff+datasize]
	}
	t.Fatalf("%s: missing LC_CODE_SIGNATURE", path)
	return nil
}

func (m *machoFile) hasDefined(name string) bool {
	nType, ok := m.symbols[name]
	if !ok {
		return false
	}
	return nType&nTypeMask == nTypeSection
}

func (m *machoFile) hasUndefined(name string) bool {
	nType, ok := m.symbols[name]
	if !ok {
		return false
	}
	return nType&nTypeMask == nTypeUndefined && nType&nExtMask != 0
}

func verifyPluginBinary(t *testing.T, root string) []byte {
	t.Helper()
	info, err := os.ReadFile(filepath.Join(root, "Contents", "Info.plist"))
	if err != nil {
		t.Fatalf("read Info.plist: %v", err)
	}
	for _, want := range []string{
		"<key>CFBundleExecutable</key>",
		"<string>strimserver-output</string>",
		"<string>cc.cmposer.strimserver.output</string>",
		"<string>Strimserver Output</string>",
	} {
		if !strings.Contains(string(info), want) {
			t.Fatalf("Info.plist missing %q", want)
		}
	}
	binaryPath := filepath.Join(root, "Contents", "MacOS", "strimserver-output")
	binaryData, err := os.ReadFile(binaryPath)
	if err != nil {
		t.Fatalf("read plugin binary: %v", err)
	}
	macho := parseMacho(t, binaryPath)
	if macho.cpuType != cpuTypeArm64 {
		t.Fatalf("cputype = %#x, want arm64 %#x", macho.cpuType, uint32(cpuTypeArm64))
	}
	if macho.fileType != machTypeBundle {
		t.Fatalf("filetype = %d, want MH_BUNDLE %d", macho.fileType, uint32(machTypeBundle))
	}
	for _, name := range []string{
		"_obs_module_load",
		"_obs_module_unload",
		"_obs_module_set_pointer",
		"_obs_module_ver",
		"_obs_current_module",
	} {
		if !macho.hasDefined(name) {
			t.Fatalf("missing defined plugin symbol %s", name)
		}
	}
	if !macho.hasUndefined("_obs_register_output_s") {
		t.Fatalf("obs_register_output_s must remain undefined at load")
	}
	for name := range macho.symbols {
		lower := strings.ToLower(name)
		for _, forbidden := range []string{"_avcodec", "_avformat", "_avutil", "_swscale", "_swresample", "_libav", "_ff_"} {
			if strings.HasPrefix(lower, forbidden) {
				t.Fatalf("plugin contains forbidden FFmpeg symbol %s", name)
			}
		}
	}
	for _, dylib := range macho.dylibs {
		if dylib != "/usr/lib/libSystem.B.dylib" {
			t.Fatalf("unexpected linked dylib %q", dylib)
		}
	}
	sig := macho.codeSignature(t, binaryPath)
	if len(sig) < 12 {
		t.Fatalf("code signature too short: %d", len(sig))
	}
	if binary.BigEndian.Uint32(sig[0:4]) != sigSuperBlobMagic {
		t.Fatalf("code signature superblob magic = %#x", binary.BigEndian.Uint32(sig[0:4]))
	}
	count := binary.BigEndian.Uint32(sig[8:12])
	cdOffset := -1
	for i := uint32(0); i < count; i++ {
		entry := 12 + int(i)*8
		if entry+8 > len(sig) {
			t.Fatalf("truncated code signature index")
		}
		blobType := binary.BigEndian.Uint32(sig[entry : entry+4])
		offset := binary.BigEndian.Uint32(sig[entry+4 : entry+8])
		if blobType == 0 {
			cdOffset = int(offset)
		}
	}
	if cdOffset < 0 || cdOffset+44 > len(sig) {
		t.Fatalf("missing code directory in signature")
	}
	cd := sig[cdOffset:]
	if binary.BigEndian.Uint32(cd[0:4]) != sigCodeDirectory {
		t.Fatalf("code directory magic = %#x", binary.BigEndian.Uint32(cd[0:4]))
	}
	flags := binary.BigEndian.Uint32(cd[12:16])
	if flags&sigAdhocFlag == 0 {
		t.Fatalf("code signature flags = %#x, want ad-hoc bit set", flags)
	}
	identOffset := binary.BigEndian.Uint32(cd[20:24])
	if int(identOffset) >= len(cd) {
		t.Fatalf("code directory identifier offset out of range")
	}
	ident := cd[identOffset:]
	if nul := bytes.IndexByte(ident, 0); nul >= 0 {
		ident = ident[:nul]
	}
	if string(ident) != "strimserver-output" {
		t.Fatalf("code signature identifier = %q, want strimserver-output", ident)
	}
	for _, symbol := range []string{"_obs_register_output_s"} {
		if !macho.hasUndefined(symbol) {
			t.Fatalf("expected imported symbol %s", symbol)
		}
	}
	return binaryData
}

func testInputs(t *testing.T) []string {
	t.Helper()
	if !flag.Parsed() {
		flag.Parse()
	}
	args := flag.Args()
	if len(args) != 2 {
		t.Fatalf("expected two plugin bundle paths, got %v", args)
	}
	resolved := make([]string, 0, len(args))
	for _, arg := range args {
		resolved = append(resolved, resolveInput(t, arg))
	}
	return resolved
}

func resolveInput(t *testing.T, value string) string {
	t.Helper()
	if filepath.IsAbs(value) {
		return value
	}
	roots := []string{}
	if srcDir := os.Getenv("TEST_SRCDIR"); srcDir != "" {
		if workspace := os.Getenv("TEST_WORKSPACE"); workspace != "" {
			roots = append(roots, filepath.Join(srcDir, workspace))
		}
		roots = append(roots, srcDir)
	}
	roots = append(roots, ".")
	for _, root := range roots {
		candidate := filepath.Join(root, value)
		if _, err := os.Stat(candidate); err == nil {
			return candidate
		}
	}
	t.Fatalf("cannot resolve test input %q", value)
	return ""
}

func TestPluginBundleMachO(t *testing.T) {
	inputs := testInputs(t)
	verifyPluginBinary(t, inputs[0])
}
