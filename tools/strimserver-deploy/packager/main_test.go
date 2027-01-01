package main

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"encoding/binary"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

type fixtureSymbol struct {
	name  string
	nType byte
}

func fixtureMachO(cpuType, fileType uint32, dylibs []string, symbols []fixtureSymbol) []byte {
	var commands bytes.Buffer
	linkedit := make([]byte, 72)
	binary.LittleEndian.PutUint32(linkedit[0:4], lcSegment64)
	binary.LittleEndian.PutUint32(linkedit[4:8], 72)
	copy(linkedit[8:24], "__LINKEDIT")
	binary.LittleEndian.PutUint64(linkedit[40:48], 0x2000)
	binary.LittleEndian.PutUint32(linkedit[56:60], 7)
	binary.LittleEndian.PutUint32(linkedit[60:64], 7)
	commands.Write(linkedit)
	for _, dylib := range dylibs {
		size := alignInt(24+len(dylib)+1, 8)
		command := make([]byte, size)
		binary.LittleEndian.PutUint32(command[0:4], lcLoadDylib)
		binary.LittleEndian.PutUint32(command[4:8], uint32(size))
		binary.LittleEndian.PutUint32(command[8:12], 24)
		copy(command[24:], dylib+"\x00")
		commands.Write(command)
	}
	symtabCommandOffset := commands.Len()
	symtab := make([]byte, 24)
	binary.LittleEndian.PutUint32(symtab[0:4], lcSymtab)
	binary.LittleEndian.PutUint32(symtab[4:8], 24)
	commands.Write(symtab)
	var stringsTable bytes.Buffer
	stringsTable.WriteByte(0)
	nlist := make([]byte, 0, len(symbols)*16)
	for _, symbol := range symbols {
		nameIndex := uint32(stringsTable.Len())
		stringsTable.WriteString(symbol.name)
		stringsTable.WriteByte(0)
		entry := make([]byte, 16)
		binary.LittleEndian.PutUint32(entry[0:4], nameIndex)
		entry[4] = symbol.nType
		if symbol.nType&nTypeMask == nTypeSection {
			entry[5] = 1
		}
		nlist = append(nlist, entry...)
	}
	symoff := 0x2000
	stroff := symoff + len(nlist)
	strsize := stringsTable.Len()
	fileSize := stroff + strsize
	data := make([]byte, fileSize)
	binary.LittleEndian.PutUint32(data[0:4], machMagic64)
	binary.LittleEndian.PutUint32(data[4:8], cpuType)
	binary.LittleEndian.PutUint32(data[12:16], fileType)
	binary.LittleEndian.PutUint32(data[16:20], uint32(1+len(dylibs)+1))
	binary.LittleEndian.PutUint32(data[20:24], uint32(commands.Len()))
	copy(data[32:], commands.Bytes())
	copy(data[32+symtabCommandOffset+8:32+symtabCommandOffset+12], uint32Bytes(uint32(symoff)))
	copy(data[32+symtabCommandOffset+12:32+symtabCommandOffset+16], uint32Bytes(uint32(len(symbols))))
	copy(data[32+symtabCommandOffset+16:32+symtabCommandOffset+20], uint32Bytes(uint32(stroff)))
	copy(data[32+symtabCommandOffset+20:32+symtabCommandOffset+24], uint32Bytes(uint32(strsize)))
	copy(data[symoff:], nlist)
	copy(data[stroff:], stringsTable.Bytes())
	binary.LittleEndian.PutUint64(data[32+48:32+56], uint64(fileSize-0x2000))
	return data
}

func alignInt(value, alignment int) int {
	if remainder := value % alignment; remainder != 0 {
		return value + alignment - remainder
	}
	return value
}

func uint32Bytes(value uint32) []byte {
	result := make([]byte, 4)
	binary.LittleEndian.PutUint32(result, value)
	return result
}

func signedObsBinary(t *testing.T) []byte {
	t.Helper()
	raw := fixtureMachO(cpuTypeArm64, fileTypeBundle, []string{"/usr/lib/libSystem.B.dylib"}, []fixtureSymbol{
		{name: "_obs_module_load", nType: 0x0e},
		{name: "_obs_module_unload", nType: 0x0e},
		{name: "_obs_module_set_pointer", nType: 0x0e},
		{name: "_obs_module_ver", nType: 0x0e},
		{name: "_obs_current_module", nType: 0x0e},
		{name: "_obs_register_output_s", nType: 0x01},
	})
	signed, err := adhocSign(raw, obsExecutableName)
	if err != nil {
		t.Fatalf("sign OBS fixture: %v", err)
	}
	return signed
}

func writeFixtureStreamDeckTar(t *testing.T, entries map[string][]byte) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), "streamdeck.tar.gz")
	var buffer bytes.Buffer
	gz := gzip.NewWriter(&buffer)
	writer := tar.NewWriter(gz)
	names := make([]string, 0, len(entries))
	for name := range entries {
		names = append(names, name)
	}
	for i := 0; i < len(names); i++ {
		for j := i + 1; j < len(names); j++ {
			if names[j] < names[i] {
				names[i], names[j] = names[j], names[i]
			}
		}
	}
	for _, name := range names {
		data := entries[name]
		header := &tar.Header{
			Name:     name,
			Mode:     0o644,
			Size:     int64(len(data)),
			Typeflag: tar.TypeReg,
		}
		if err := writer.WriteHeader(header); err != nil {
			t.Fatalf("write fixture tar header: %v", err)
		}
		if _, err := writer.Write(data); err != nil {
			t.Fatalf("write fixture tar data: %v", err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatalf("close fixture tar: %v", err)
	}
	if err := gz.Close(); err != nil {
		t.Fatalf("close fixture gzip: %v", err)
	}
	if err := os.WriteFile(path, buffer.Bytes(), 0o644); err != nil {
		t.Fatalf("write fixture tar: %v", err)
	}
	return path
}

type archiveFixture struct {
	root          string
	deployPath    string
	obsDir        string
	streamDeckTar string
}

func newArchiveFixture(t *testing.T) *archiveFixture {
	t.Helper()
	root := t.TempDir()
	deployPath := filepath.Join(root, "strimserver-deploy")
	deploy := fixtureMachO(cpuTypeArm64, fileTypeExecute, []string{"/usr/lib/libSystem.B.dylib"}, nil)
	if err := os.WriteFile(deployPath, deploy, 0o755); err != nil {
		t.Fatalf("write deploy fixture: %v", err)
	}
	obsDir := filepath.Join(root, obsBundleName)
	if err := os.MkdirAll(filepath.Join(obsDir, "Contents", "MacOS"), 0o755); err != nil {
		t.Fatalf("create OBS fixture dir: %v", err)
	}
	plist := "<plist><dict><key>CFBundleExecutable</key><string>strimserver-output</string>" +
		"<key>CFBundleIdentifier</key><string>cc.cmposer.strimserver.output</string>" +
		"<key>CFBundlePackageType</key><string>BNDL</string></dict></plist>"
	if err := os.WriteFile(filepath.Join(obsDir, "Contents", "Info.plist"), []byte(plist), 0o644); err != nil {
		t.Fatalf("write OBS plist: %v", err)
	}
	if err := os.WriteFile(filepath.Join(obsDir, "Contents", "MacOS", obsExecutableName), signedObsBinary(t), 0o755); err != nil {
		t.Fatalf("write OBS binary: %v", err)
	}
	streamDeckTar := writeFixtureStreamDeckTar(t, map[string][]byte{
		streamDeckBundle + "/manifest.json":        []byte(`{"UUID":"cc.cmposer.strimserver","CodePath":"bin/plugin.js","Actions":[{"UUID":"cc.cmposer.strimserver.egress"}]}`),
		streamDeckBundle + "/bin/plugin.js":        []byte("console.log(1);"),
		streamDeckBundle + "/imgs/plugin/icon.png": []byte("png"),
	})
	return &archiveFixture{
		root:          root,
		deployPath:    deployPath,
		obsDir:        obsDir,
		streamDeckTar: streamDeckTar,
	}
}

func TestBuildArchiveVerifiesDeterministically(t *testing.T) {
	fixture := newArchiveFixture(t)
	first := filepath.Join(fixture.root, "first.tar.gz")
	second := filepath.Join(fixture.root, "second.tar.gz")
	if err := BuildArchive(first, fixture.deployPath, fixture.obsDir, fixture.streamDeckTar); err != nil {
		t.Fatalf("build first archive: %v", err)
	}
	if err := BuildArchive(second, fixture.deployPath, fixture.obsDir, fixture.streamDeckTar); err != nil {
		t.Fatalf("build second archive: %v", err)
	}
	firstBytes, err := os.ReadFile(first)
	if err != nil {
		t.Fatalf("read first archive: %v", err)
	}
	secondBytes, err := os.ReadFile(second)
	if err != nil {
		t.Fatalf("read second archive: %v", err)
	}
	if !bytes.Equal(firstBytes, secondBytes) {
		t.Fatal("archive build is not reproducible")
	}
	if err := VerifyArchive(first); err != nil {
		t.Fatalf("verify archive: %v", err)
	}
	entries, err := readArchive(first)
	if err != nil {
		t.Fatalf("read archive: %v", err)
	}
	for _, name := range []string{
		defaultPrefix + "/",
		defaultPrefix + "/strimserver-deploy",
		defaultPrefix + "/strimserver-output.plugin/",
		defaultPrefix + "/strimserver-output.plugin/Contents/Info.plist",
		defaultPrefix + "/strimserver-output.plugin/Contents/MacOS/strimserver-output",
		defaultPrefix + "/cc.cmposer.strimserver.sdPlugin/manifest.json",
		defaultPrefix + "/cc.cmposer.strimserver.sdPlugin/bin/plugin.js",
		defaultPrefix + "/cc.cmposer.strimserver.sdPlugin/imgs/plugin/icon.png",
	} {
		if _, ok := entries[name]; !ok {
			t.Errorf("archive missing %s", name)
		}
	}
	deploy := entries[defaultPrefix+"/strimserver-deploy"]
	if deploy.header.Mode&0o777 != 0o755 {
		t.Errorf("deploy mode = %#o, want 0755", deploy.header.Mode)
	}
	info, err := parseMacho(deploy.data)
	if err != nil {
		t.Fatalf("parse packaged deploy: %v", err)
	}
	if !info.hasSig {
		t.Fatal("packaged deploy is not signed")
	}
	if err := verifyCodeSignature(info, deployBinaryName); err != nil {
		t.Fatalf("verify packaged deploy signature: %v", err)
	}
	obs := entries[defaultPrefix+"/strimserver-output.plugin/Contents/MacOS/strimserver-output"]
	if obs.header.Mode&0o777 != 0o755 {
		t.Errorf("OBS binary mode = %#o, want 0755", obs.header.Mode)
	}
	plugin := entries[defaultPrefix+"/cc.cmposer.strimserver.sdPlugin/bin/plugin.js"]
	if plugin.header.Mode&0o777 != 0o644 {
		t.Errorf("plugin.js mode = %#o, want 0644", plugin.header.Mode)
	}
}

func TestBuildArchiveRejectsWrongArchitectureDeployBinary(t *testing.T) {
	fixture := newArchiveFixture(t)
	wrong := fixtureMachO(0x01000007, fileTypeExecute, []string{"/usr/lib/libSystem.B.dylib"}, nil)
	if err := os.WriteFile(fixture.deployPath, wrong, 0o755); err != nil {
		t.Fatalf("write wrong deploy: %v", err)
	}
	err := BuildArchive(filepath.Join(fixture.root, "out.tar.gz"), fixture.deployPath, fixture.obsDir, fixture.streamDeckTar)
	if err == nil || !strings.Contains(err.Error(), "not arm64") {
		t.Fatalf("expected arm64 rejection, got %v", err)
	}
}

func TestBuildArchiveSignsUnsignedObsBundle(t *testing.T) {
	fixture := newArchiveFixture(t)
	unsigned := fixtureMachO(cpuTypeArm64, fileTypeBundle, []string{"/usr/lib/libSystem.B.dylib"}, []fixtureSymbol{
		{name: "_obs_module_load", nType: 0x0e},
		{name: "_obs_module_unload", nType: 0x0e},
		{name: "_obs_module_set_pointer", nType: 0x0e},
		{name: "_obs_module_ver", nType: 0x0e},
		{name: "_obs_current_module", nType: 0x0e},
		{name: "_obs_register_output_s", nType: 0x01},
	})
	if err := os.WriteFile(filepath.Join(fixture.obsDir, "Contents", "MacOS", obsExecutableName), unsigned, 0o755); err != nil {
		t.Fatalf("write unsigned OBS: %v", err)
	}
	archive := filepath.Join(fixture.root, "out.tar.gz")
	if err := BuildArchive(archive, fixture.deployPath, fixture.obsDir, fixture.streamDeckTar); err != nil {
		t.Fatalf("build archive with unsigned OBS: %v", err)
	}
	if err := VerifyArchive(archive); err != nil {
		t.Fatalf("verify archive: %v", err)
	}
	entries, err := readArchive(archive)
	if err != nil {
		t.Fatalf("read archive: %v", err)
	}
	obs := entries[defaultPrefix+"/"+obsBundleName+"/Contents/MacOS/"+obsExecutableName]
	info, err := parseMacho(obs.data)
	if err != nil {
		t.Fatalf("parse packed OBS binary: %v", err)
	}
	if err := verifyCodeSignature(info, obsExecutableName); err != nil {
		t.Fatalf("packed OBS signature: %v", err)
	}
}

func TestBuildArchiveRejectsSecretsInObsTree(t *testing.T) {
	fixture := newArchiveFixture(t)
	if err := os.WriteFile(filepath.Join(fixture.obsDir, "Contents", "client.key"), []byte("secret"), 0o600); err != nil {
		t.Fatalf("write secret file: %v", err)
	}
	err := BuildArchive(filepath.Join(fixture.root, "out.tar.gz"), fixture.deployPath, fixture.obsDir, fixture.streamDeckTar)
	if err == nil || !strings.Contains(err.Error(), "secret-like") {
		t.Fatalf("expected secret rejection, got %v", err)
	}
}

func TestBuildArchiveRejectsSecretMarkerContent(t *testing.T) {
	fixture := newArchiveFixture(t)
	if err := os.WriteFile(filepath.Join(fixture.obsDir, "Contents", "notes.txt"), []byte("-----BEGIN PRIVATE KEY-----\nQUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo0NTY3\n-----END PRIVATE KEY-----\n"), 0o644); err != nil {
		t.Fatalf("write secret content: %v", err)
	}
	err := BuildArchive(filepath.Join(fixture.root, "out.tar.gz"), fixture.deployPath, fixture.obsDir, fixture.streamDeckTar)
	if err == nil || !strings.Contains(err.Error(), "secret-like content") {
		t.Fatalf("expected secret content rejection, got %v", err)
	}
}

func TestBuildArchiveRejectsWrongStreamDeckManifest(t *testing.T) {
	fixture := newArchiveFixture(t)
	fixture.streamDeckTar = writeFixtureStreamDeckTar(t, map[string][]byte{
		streamDeckBundle + "/manifest.json": []byte(`{"UUID":"com.chroniccmposer.strimserver","CodePath":"bin/plugin.js","Actions":[]}`),
		streamDeckBundle + "/bin/plugin.js": []byte("console.log(1);"),
	})
	err := BuildArchive(filepath.Join(fixture.root, "out.tar.gz"), fixture.deployPath, fixture.obsDir, fixture.streamDeckTar)
	if err == nil || !strings.Contains(err.Error(), "manifest UUID") {
		t.Fatalf("expected manifest UUID rejection, got %v", err)
	}
}

func TestBuildArchiveRejectsStreamDeckPathTraversal(t *testing.T) {
	fixture := newArchiveFixture(t)
	fixture.streamDeckTar = writeFixtureStreamDeckTar(t, map[string][]byte{
		streamDeckBundle + "/manifest.json": []byte(`{"UUID":"cc.cmposer.strimserver","CodePath":"bin/plugin.js","Actions":[{"UUID":"cc.cmposer.strimserver.egress"}]}`),
		streamDeckBundle + "/bin/plugin.js": []byte("console.log(1);"),
		streamDeckBundle + "/../evil":       []byte("evil"),
	})
	err := BuildArchive(filepath.Join(fixture.root, "out.tar.gz"), fixture.deployPath, fixture.obsDir, fixture.streamDeckTar)
	if err == nil || !strings.Contains(err.Error(), "unexpected Stream Deck bundle path") {
		t.Fatalf("expected path traversal rejection, got %v", err)
	}
}

func TestVerifyArchiveRejectsTamperedSignature(t *testing.T) {
	fixture := newArchiveFixture(t)
	archive := filepath.Join(fixture.root, "out.tar.gz")
	if err := BuildArchive(archive, fixture.deployPath, fixture.obsDir, fixture.streamDeckTar); err != nil {
		t.Fatalf("build archive: %v", err)
	}
	entries, err := readArchive(archive)
	if err != nil {
		t.Fatalf("read archive: %v", err)
	}
	deploy := append([]byte(nil), entries[defaultPrefix+"/strimserver-deploy"].data...)
	deploy[len(deploy)-1] ^= 0xff
	if _, err := verifyMacho(deploy, "strimserver-deploy", fileTypeExecute, deployBinaryName); err == nil {
		t.Fatal("tampered deploy signature unexpectedly verified")
	}
}

func TestAdhocSignRejectsTamperingAndIsIdempotent(t *testing.T) {
	raw := fixtureMachO(cpuTypeArm64, fileTypeExecute, []string{"/usr/lib/libSystem.B.dylib"}, nil)
	signed, err := adhocSign(raw, deployBinaryName)
	if err != nil {
		t.Fatalf("sign: %v", err)
	}
	if _, err := verifyMacho(signed, "deploy", fileTypeExecute, deployBinaryName); err != nil {
		t.Fatalf("verify signed: %v", err)
	}
	again, err := ensureAdhocSigned(signed, deployBinaryName)
	if err != nil {
		t.Fatalf("idempotent sign: %v", err)
	}
	if !bytes.Equal(again, signed) {
		t.Fatal("signing an already signed binary changed bytes")
	}
	tampered := append([]byte(nil), signed...)
	tampered[100] ^= 0x01
	if _, err := verifyMacho(tampered, "deploy", fileTypeExecute, deployBinaryName); err == nil {
		t.Fatal("tampered binary signature unexpectedly verified")
	}
}

func TestForbiddenSecretNames(t *testing.T) {
	for _, name := range []string{
		"x/strimserver-deploy-macos-arm64/cc.cmposer.strimserver.sdPlugin/client.crt",
		"x/ca.crt",
		"x/client.key",
		"x/strimserver-deploy-macos-arm64/strimserver-output.plugin/Contents/streamer.json",
		"x/local-encoder.env",
		"x/server.pem",
	} {
		if !forbiddenSecretName(name) {
			t.Errorf("expected secret name %s", name)
		}
	}
	for _, name := range []string{"manifest.json", "plugin.js", "Info.plist", "strimserver-deploy"} {
		if forbiddenSecretName(name) {
			t.Errorf("unexpected secret name %s", name)
		}
	}
}
