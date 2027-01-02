package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"strings"
)

const (
	machMagic64         = 0xfeedfacf
	fatMagic            = 0xcafebabe
	fatMagic64          = 0xcafebabf
	fatCigam            = 0xbebafeca
	cpuTypeArm64        = 0x0100000c
	fileTypeExecute     = 2
	fileTypeBundle      = 8
	lcSegment64         = 0x19
	lcSymtab            = 0x02
	lcLoadDylib         = 0x0c
	lcCodeSignature     = 0x1d
	nTypeMask           = 0x0e
	nTypeSection        = 0x0e
	nTypeUndefined      = 0x00
	nExtMask            = 0x01
	sigSuperBlobMagic   = 0xfade0cc0
	sigCodeDirectory    = 0xfade0c02
	codeDirectoryVer    = 0x20400
	adhocFlag           = 0x00000002
	hashTypeSHA256      = 2
	hashSizeSHA256      = 32
	pageSizeLog2        = 14
	pageSize            = 1 << pageSizeLog2
	linkeditPageSize    = 0x4000
	codeSignatureHeader = 24
)

type loadCommand struct {
	cmd     uint32
	offset  int
	cmdSize uint32
}

type segmentInfo struct {
	name     string
	offset   int
	fileoff  uint64
	filesize uint64
}

type machoFile struct {
	data           []byte
	cpuType        uint32
	fileType       uint32
	commands       []loadCommand
	segments       []segmentInfo
	dylibs         []string
	symbols        map[string]uint8
	hasSig         bool
	sigOffset      int
	sigSize        int
	headerEndsAt   int
	linkeditOffset int
	linkeditSize   int
	textOffset     int
	textSize       int
}

func parseMacho(data []byte) (*machoFile, error) {
	if len(data) < 32 {
		return nil, fmt.Errorf("truncated Mach-O header")
	}
	magic := binary.LittleEndian.Uint32(data[0:4])
	if magic == fatMagic || magic == fatMagic64 || magic == fatCigam {
		return nil, fmt.Errorf("universal (fat) Mach-O binary is not supported; arm64-only build required")
	}
	if magic != machMagic64 {
		return nil, fmt.Errorf("unsupported Mach-O magic %#x; expected 64-bit little-endian Mach-O", magic)
	}
	info := &machoFile{
		data:     data,
		cpuType:  binary.LittleEndian.Uint32(data[4:8]),
		fileType: binary.LittleEndian.Uint32(data[12:16]),
		symbols:  map[string]uint8{},
	}
	ncmds := binary.LittleEndian.Uint32(data[16:20])
	sizeofcmds := binary.LittleEndian.Uint32(data[20:24])
	info.headerEndsAt = 32 + int(sizeofcmds)
	if info.headerEndsAt > len(data) {
		return nil, fmt.Errorf("load commands extend beyond the Mach-O file")
	}
	offset := 32
	for i := uint32(0); i < ncmds; i++ {
		if offset+8 > info.headerEndsAt {
			return nil, fmt.Errorf("truncated Mach-O load command")
		}
		cmd := binary.LittleEndian.Uint32(data[offset : offset+4])
		cmdSize := binary.LittleEndian.Uint32(data[offset+4 : offset+8])
		if cmdSize < 8 || offset+int(cmdSize) > info.headerEndsAt {
			return nil, fmt.Errorf("invalid Mach-O load command size")
		}
		info.commands = append(info.commands, loadCommand{cmd: cmd, offset: offset, cmdSize: cmdSize})
		switch cmd {
		case lcSegment64:
			if cmdSize < 72 {
				return nil, fmt.Errorf("truncated LC_SEGMENT_64 load command")
			}
			name := string(bytes.TrimRight(data[offset+8:offset+24], "\x00"))
			seg := segmentInfo{
				name:     name,
				offset:   offset,
				fileoff:  binary.LittleEndian.Uint64(data[offset+40 : offset+48]),
				filesize: binary.LittleEndian.Uint64(data[offset+48 : offset+56]),
			}
			info.segments = append(info.segments, seg)
			if name == "__LINKEDIT" {
				info.linkeditOffset = offset
				info.linkeditSize = int(cmdSize)
			}
			if name == "__TEXT" {
				info.textOffset = offset
				info.textSize = int(cmdSize)
			}
		case lcLoadDylib:
			nameOffset := binary.LittleEndian.Uint32(data[offset+8 : offset+12])
			if int(nameOffset) >= int(cmdSize) {
				return nil, fmt.Errorf("invalid LC_LOAD_DYLIB name offset")
			}
			name := data[offset+int(nameOffset) : offset+int(cmdSize)]
			if nul := bytes.IndexByte(name, 0); nul >= 0 {
				name = name[:nul]
			}
			info.dylibs = append(info.dylibs, string(name))
		case lcCodeSignature:
			if cmdSize < 16 {
				return nil, fmt.Errorf("truncated LC_CODE_SIGNATURE load command")
			}
			dataoff := int(binary.LittleEndian.Uint32(data[offset+8 : offset+12]))
			datasize := int(binary.LittleEndian.Uint32(data[offset+12 : offset+16]))
			if dataoff < 0 || datasize < 0 || dataoff+datasize > len(data) {
				return nil, fmt.Errorf("code signature out of range")
			}
			info.hasSig = true
			info.sigOffset = dataoff
			info.sigSize = datasize
		}
		offset += int(cmdSize)
	}
	if err := info.parseSymbols(); err != nil {
		return nil, err
	}
	return info, nil
}

func (m *machoFile) parseSymbols() error {
	for _, command := range m.commands {
		if command.cmd != lcSymtab {
			continue
		}
		if command.cmdSize < 24 {
			return fmt.Errorf("truncated LC_SYMTAB load command")
		}
		symoff := int(binary.LittleEndian.Uint32(m.data[command.offset+8 : command.offset+12]))
		nsyms := int(binary.LittleEndian.Uint32(m.data[command.offset+12 : command.offset+16]))
		stroff := int(binary.LittleEndian.Uint32(m.data[command.offset+16 : command.offset+20]))
		strsize := int(binary.LittleEndian.Uint32(m.data[command.offset+20 : command.offset+24]))
		if symoff < 0 || stroff < 0 || nsyms < 0 || symoff+nsyms*16 > len(m.data) || stroff+strsize > len(m.data) {
			return fmt.Errorf("Mach-O symbol table out of range")
		}
		for i := 0; i < nsyms; i++ {
			entry := symoff + i*16
			nameIndex := int(binary.LittleEndian.Uint32(m.data[entry : entry+4]))
			nType := m.data[entry+4]
			if nType&0xe0 != 0 {
				continue
			}
			if nameIndex < 0 || nameIndex >= strsize {
				continue
			}
			name := m.data[stroff+nameIndex : stroff+strsize]
			if nul := bytes.IndexByte(name, 0); nul >= 0 {
				name = name[:nul]
			}
			m.symbols[string(name)] = nType
		}
	}
	return nil
}

func (m *machoFile) hasDefined(name string) bool {
	nType, ok := m.symbols[name]
	return ok && nType&nTypeMask == nTypeSection
}

func (m *machoFile) hasUndefined(name string) bool {
	nType, ok := m.symbols[name]
	return ok && nType&nTypeMask == nTypeUndefined && nType&nExtMask != 0
}

func (m *machoFile) firstDataOffset() (int, error) {
	best := 0
	for _, command := range m.commands {
		if command.cmd != lcSegment64 || command.cmdSize < 72 {
			continue
		}
		fileoff := int(binary.LittleEndian.Uint64(m.data[command.offset+40 : command.offset+48]))
		if fileoff > m.headerEndsAt && (best == 0 || fileoff < best) {
			best = fileoff
		}
		nsects := int(binary.LittleEndian.Uint32(m.data[command.offset+64 : command.offset+68]))
		sectionStart := command.offset + 72
		for i := 0; i < nsects; i++ {
			section := sectionStart + i*80
			if section+80 > len(m.data) {
				return 0, fmt.Errorf("truncated Mach-O section header")
			}
			offset := int(binary.LittleEndian.Uint32(m.data[section+48 : section+52]))
			if offset > m.headerEndsAt && (best == 0 || offset < best) {
				best = offset
			}
		}
	}
	if best == 0 {
		return 0, fmt.Errorf("Mach-O file has no space to add a code signature load command")
	}
	return best, nil
}

func verifyMacho(data []byte, label string, expectedFileType uint32, identifier string) (*machoFile, error) {
	info, err := parseMacho(data)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", label, err)
	}
	if info.cpuType != cpuTypeArm64 {
		return nil, fmt.Errorf("%s is not arm64 (CPU type %#x); arm64-only package required", label, info.cpuType)
	}
	if info.fileType != expectedFileType {
		return nil, fmt.Errorf("%s has Mach-O file type %d, expected %d", label, info.fileType, expectedFileType)
	}
	if !info.hasSig {
		return nil, fmt.Errorf("%s is missing an ad-hoc code signature", label)
	}
	if err := verifyCodeSignature(info, identifier); err != nil {
		return nil, fmt.Errorf("%s has an invalid ad-hoc code signature: %w", label, err)
	}
	return info, nil
}

func verifyCodeSignature(m *machoFile, expectedIdentifier string) error {
	sig := m.data[m.sigOffset : m.sigOffset+m.sigSize]
	if len(sig) < 12 {
		return fmt.Errorf("code signature too short")
	}
	if binary.BigEndian.Uint32(sig[0:4]) != sigSuperBlobMagic {
		return fmt.Errorf("code signature superblob magic = %#x", binary.BigEndian.Uint32(sig[0:4]))
	}
	superLength := int(binary.BigEndian.Uint32(sig[4:8]))
	count := binary.BigEndian.Uint32(sig[8:12])
	if superLength > len(sig) || superLength < 12 {
		return fmt.Errorf("code signature superblob length %d does not fit LC_CODE_SIGNATURE size %d", superLength, len(sig))
	}
	for _, padding := range sig[superLength:] {
		if padding != 0 {
			return fmt.Errorf("code signature has non-zero trailing padding")
		}
	}
	cdOffset := -1
	for i := uint32(0); i < count; i++ {
		entry := 12 + int(i)*8
		if entry+8 > superLength {
			return fmt.Errorf("truncated code signature index")
		}
		if binary.BigEndian.Uint32(sig[entry:entry+4]) == 0 {
			cdOffset = int(binary.BigEndian.Uint32(sig[entry+4 : entry+8]))
		}
	}
	if cdOffset < 0 || cdOffset+44 > superLength {
		return fmt.Errorf("missing code directory in signature")
	}
	cd := sig[cdOffset:superLength]
	if binary.BigEndian.Uint32(cd[0:4]) != sigCodeDirectory {
		return fmt.Errorf("code directory magic = %#x", binary.BigEndian.Uint32(cd[0:4]))
	}
	length := int(binary.BigEndian.Uint32(cd[4:8]))
	if length > len(cd) || length < 44 {
		return fmt.Errorf("invalid code directory length %d", length)
	}
	flags := binary.BigEndian.Uint32(cd[12:16])
	if flags&adhocFlag == 0 {
		return fmt.Errorf("code signature flags = %#x, want ad-hoc bit set", flags)
	}
	hashOffset := int(binary.BigEndian.Uint32(cd[16:20]))
	identOffset := int(binary.BigEndian.Uint32(cd[20:24]))
	nSpecialSlots := int(binary.BigEndian.Uint32(cd[24:28]))
	nCodeSlots := int(binary.BigEndian.Uint32(cd[28:32]))
	codeLimit := int(binary.BigEndian.Uint32(cd[32:36]))
	hashSize := int(cd[36])
	hashType := cd[37]
	pageSizeLog := cd[39]
	if hashSize != hashSizeSHA256 || hashType != hashTypeSHA256 {
		return fmt.Errorf("unsupported code directory hash type %d/%d", hashSize, hashType)
	}
	if pageSizeLog < 12 || pageSizeLog > 14 {
		return fmt.Errorf("unsupported code directory page size 2^%d", pageSizeLog)
	}
	pageSize := 1 << pageSizeLog
	if nSpecialSlots != 0 {
		return fmt.Errorf("unexpected code directory special slots: %d", nSpecialSlots)
	}
	if codeLimit < 0 || codeLimit > m.sigOffset {
		return fmt.Errorf("code directory code limit out of range")
	}
	if identOffset < 0 || identOffset >= len(cd) {
		return fmt.Errorf("code directory identifier offset out of range")
	}
	ident := cd[identOffset:]
	if nul := bytes.IndexByte(ident, 0); nul >= 0 {
		ident = ident[:nul]
	}
	if expectedIdentifier != "" && string(ident) != expectedIdentifier {
		return fmt.Errorf("code signature identifier = %q, want %s", ident, expectedIdentifier)
	}
	expectedSlots := (codeLimit + pageSize - 1) / pageSize
	if nCodeSlots != expectedSlots {
		return fmt.Errorf("code directory has %d code slots, expected %d", nCodeSlots, expectedSlots)
	}
	if hashOffset < 0 || hashOffset+nCodeSlots*hashSize > len(cd) {
		return fmt.Errorf("code directory hash slots out of range")
	}
	for i := 0; i < nCodeSlots; i++ {
		start := i * pageSize
		end := start + pageSize
		if end > codeLimit {
			end = codeLimit
		}
		actual := sha256.Sum256(m.data[start:end])
		expected := cd[hashOffset+i*hashSize : hashOffset+(i+1)*hashSize]
		if !bytes.Equal(actual[:], expected) {
			return fmt.Errorf("code directory page %d hash mismatch", i)
		}
	}
	return nil
}

func adhocSign(data []byte, identifier string) ([]byte, error) {
	info, err := parseMacho(data)
	if err != nil {
		return nil, err
	}
	if info.cpuType != cpuTypeArm64 {
		return nil, fmt.Errorf("cannot sign non-arm64 Mach-O (CPU type %#x)", info.cpuType)
	}
	if info.hasSig {
		if err := verifyCodeSignature(info, identifier); err != nil {
			return nil, fmt.Errorf("existing code signature is invalid: %w", err)
		}
		cloned := make([]byte, len(data))
		copy(cloned, data)
		return cloned, nil
	}
	if info.linkeditOffset == 0 {
		return nil, fmt.Errorf("Mach-O file is missing LC_SEGMENT_64 __LINKEDIT")
	}
	linkeditFileoff := int(binary.LittleEndian.Uint64(data[info.linkeditOffset+40 : info.linkeditOffset+48]))
	firstData, err := info.firstDataOffset()
	if err != nil {
		return nil, err
	}
	if firstData-info.headerEndsAt < 16 {
		return nil, fmt.Errorf("Mach-O header has insufficient padding for LC_CODE_SIGNATURE")
	}
	for _, value := range data[info.headerEndsAt : info.headerEndsAt+16] {
		if value != 0 {
			return nil, fmt.Errorf("Mach-O header padding is not empty")
		}
	}
	work := make([]byte, len(data))
	copy(work, data)
	commandOffset := info.headerEndsAt
	binary.LittleEndian.PutUint32(work[commandOffset:commandOffset+4], lcCodeSignature)
	binary.LittleEndian.PutUint32(work[commandOffset+4:commandOffset+8], 16)
	binary.LittleEndian.PutUint32(work[16:20], binary.LittleEndian.Uint32(work[16:20])+1)
	binary.LittleEndian.PutUint32(work[20:24], binary.LittleEndian.Uint32(work[20:24])+16)
	dataoff := len(work)
	if remainder := dataoff % 16; remainder != 0 {
		dataoff += 16 - remainder
	}
	if dataoff > len(work) {
		work = append(work, make([]byte, dataoff-len(work))...)
	}
	code := append([]byte(nil), work...)
	dataoff = len(code)
	identifierBytes := append([]byte(identifier), 0)
	headerSize := 88
	hashOffset := headerSize + len(identifierBytes)
	if remainder := hashOffset % 8; remainder != 0 {
		hashOffset += 8 - remainder
	}
	codeSlots := (dataoff + pageSize - 1) / pageSize
	codeDirectoryLength := hashOffset + codeSlots*hashSizeSHA256
	superLength := codeSignatureHeader + codeDirectoryLength
	binary.LittleEndian.PutUint32(code[commandOffset+8:commandOffset+12], uint32(dataoff))
	binary.LittleEndian.PutUint32(code[commandOffset+12:commandOffset+16], uint32(superLength))
	finalSize := dataoff + superLength
	binary.LittleEndian.PutUint64(code[info.linkeditOffset+48:info.linkeditOffset+56], uint64(finalSize-linkeditFileoff))
	vmsize := alignUp(uint64(finalSize-linkeditFileoff), linkeditPageSize)
	binary.LittleEndian.PutUint64(code[info.linkeditOffset+32:info.linkeditOffset+40], vmsize)
	cd := make([]byte, codeDirectoryLength)
	binary.BigEndian.PutUint32(cd[0:4], sigCodeDirectory)
	binary.BigEndian.PutUint32(cd[4:8], uint32(codeDirectoryLength))
	binary.BigEndian.PutUint32(cd[8:12], codeDirectoryVer)
	binary.BigEndian.PutUint32(cd[12:16], adhocFlag)
	binary.BigEndian.PutUint32(cd[16:20], uint32(hashOffset))
	binary.BigEndian.PutUint32(cd[20:24], uint32(headerSize))
	binary.BigEndian.PutUint32(cd[24:28], 0)
	binary.BigEndian.PutUint32(cd[28:32], uint32(codeSlots))
	binary.BigEndian.PutUint32(cd[32:36], uint32(dataoff))
	cd[36] = hashSizeSHA256
	cd[37] = hashTypeSHA256
	cd[38] = 0
	cd[39] = pageSizeLog2
	if info.textOffset != 0 && info.textSize >= 72 {
		textFileoff := binary.LittleEndian.Uint64(code[info.textOffset+40 : info.textOffset+48])
		textFilesize := binary.LittleEndian.Uint64(code[info.textOffset+48 : info.textOffset+56])
		binary.BigEndian.PutUint64(cd[64:72], textFileoff)
		binary.BigEndian.PutUint64(cd[72:80], textFilesize)
		if info.fileType == fileTypeExecute {
			binary.BigEndian.PutUint64(cd[80:88], 1)
		}
	}
	copy(cd[headerSize:], identifierBytes)
	for i := 0; i < codeSlots; i++ {
		start := i * pageSize
		end := start + pageSize
		if end > dataoff {
			end = dataoff
		}
		sum := sha256.Sum256(code[start:end])
		copy(cd[hashOffset+i*hashSizeSHA256:hashOffset+(i+1)*hashSizeSHA256], sum[:])
	}
	super := make([]byte, superLength)
	binary.BigEndian.PutUint32(super[0:4], sigSuperBlobMagic)
	binary.BigEndian.PutUint32(super[4:8], uint32(superLength))
	binary.BigEndian.PutUint32(super[8:12], 1)
	binary.BigEndian.PutUint32(super[12:16], 0)
	binary.BigEndian.PutUint32(super[16:20], codeSignatureHeader)
	copy(super[codeSignatureHeader:], cd)
	result := append(code, super...)
	signed, err := parseMacho(result)
	if err != nil {
		return nil, err
	}
	if err := verifyCodeSignature(signed, identifier); err != nil {
		return nil, fmt.Errorf("new code signature is invalid: %w", err)
	}
	return result, nil
}

func ensureAdhocSigned(data []byte, identifier string) ([]byte, error) {
	info, err := parseMacho(data)
	if err != nil {
		return nil, err
	}
	if info.hasSig {
		if err := verifyCodeSignature(info, identifier); err != nil {
			return nil, fmt.Errorf("existing code signature is invalid: %w", err)
		}
		cloned := make([]byte, len(data))
		copy(cloned, data)
		return cloned, nil
	}
	return adhocSign(data, identifier)
}

func alignUp(value uint64, alignment uint64) uint64 {
	if value == 0 {
		return 0
	}
	remainder := value % alignment
	if remainder == 0 {
		return value
	}
	return value + alignment - remainder
}

func checkObsPluginMacho(info *machoFile, label string) error {
	for _, required := range []string{
		"_obs_module_load",
		"_obs_module_unload",
		"_obs_module_set_pointer",
		"_obs_module_ver",
		"_obs_current_module",
	} {
		if !info.hasDefined(required) {
			return fmt.Errorf("%s is missing required OBS plugin symbol %s", label, required)
		}
	}
	if !info.hasUndefined("_obs_register_output_s") {
		return fmt.Errorf("%s must import _obs_register_output_s", label)
	}
	for _, dylib := range info.dylibs {
		if dylib != "/usr/lib/libSystem.B.dylib" {
			return fmt.Errorf("%s links unexpected dylib %q", label, dylib)
		}
	}
	for name := range info.symbols {
		lower := strings.ToLower(name)
		for _, forbidden := range []string{"_avcodec", "_avformat", "_avutil", "_swscale", "_swresample", "_libav", "_ff_"} {
			if strings.HasPrefix(lower, forbidden) {
				return fmt.Errorf("%s contains forbidden FFmpeg symbol %s", label, name)
			}
		}
	}
	return nil
}
