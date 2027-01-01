package main

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

const (
	defaultPrefix      = "strimserver-deploy-macos-arm64"
	deployBinaryName   = "strimserver-deploy"
	obsBundleName      = "strimserver-output.plugin"
	obsExecutableName  = "strimserver-output"
	streamDeckBundle   = "cc.cmposer.strimserver.sdPlugin"
	streamDeckUUID     = "cc.cmposer.strimserver"
	streamDeckAction   = "cc.cmposer.strimserver.egress"
	streamDeckCodePath = "bin/plugin.js"
)

var fixedModTime = time.Date(2000, 1, 1, 0, 0, 0, 0, time.UTC)

type archiveEntry struct {
	name string
	mode int64
	data []byte
	dir  bool
}

type streamDeckManifest struct {
	UUID     string `json:"UUID"`
	CodePath string `json:"CodePath"`
	Actions  []struct {
		UUID string `json:"UUID"`
	} `json:"Actions"`
}

func BuildArchive(outPath, deployPath, obsDir, streamDeckTar string) error {
	deployData, err := os.ReadFile(deployPath)
	if err != nil {
		return fmt.Errorf("read deploy binary: %w", err)
	}
	rawDeploy, err := parseMacho(deployData)
	if err != nil {
		return fmt.Errorf("strimserver-deploy: %w", err)
	}
	if rawDeploy.cpuType != cpuTypeArm64 {
		return fmt.Errorf("strimserver-deploy is not arm64 (CPU type %#x); arm64-only package required", rawDeploy.cpuType)
	}
	if rawDeploy.fileType != fileTypeExecute {
		return fmt.Errorf("strimserver-deploy has Mach-O file type %d, expected %d", rawDeploy.fileType, fileTypeExecute)
	}
	signedDeploy, err := ensureAdhocSigned(deployData, deployBinaryName)
	if err != nil {
		return fmt.Errorf("sign deploy binary: %w", err)
	}
	deployInfo, err := verifyMacho(signedDeploy, "strimserver-deploy", fileTypeExecute, deployBinaryName)
	if err != nil {
		return err
	}
	if err := checkDeployMacho(deployInfo, "strimserver-deploy"); err != nil {
		return err
	}
	files := map[string][]byte{}
	dirs := map[string]bool{}
	addFile := func(name string, mode int64, data []byte) {
		files[name] = data
	}
	addDirs := func(name string) {
		current := path.Dir(name)
		for current != "." && current != "/" && current != "" {
			if current == defaultPrefix {
				break
			}
			if strings.HasPrefix(current, defaultPrefix+"/") {
				dirs[current] = true
			}
			current = path.Dir(current)
		}
	}
	root := defaultPrefix
	dirs[root] = true
	addFile(path.Join(root, deployBinaryName), 0o755, signedDeploy)
	if err := addObsBundle(obsDir, root, &files, &dirs); err != nil {
		return err
	}
	if err := addStreamDeckBundle(streamDeckTar, root, &files, &dirs); err != nil {
		return err
	}
	for name := range files {
		if forbiddenSecretName(name) {
			return fmt.Errorf("refusing to package secret-like file %s", name)
		}
		if !isMachO(files[name]) && containsSecretMarker(files[name]) {
			return fmt.Errorf("refusing to package secret-like content in %s", name)
		}
		addDirs(name)
	}
	entries := make([]archiveEntry, 0, len(files)+len(dirs))
	for dir := range dirs {
		entries = append(entries, archiveEntry{name: dir + "/", mode: 0o755, dir: true})
	}
	for name, data := range files {
		mode := int64(0o644)
		if name == path.Join(root, deployBinaryName) || name == path.Join(root, obsBundleName, "Contents", "MacOS", obsExecutableName) {
			mode = 0o755
		}
		entries = append(entries, archiveEntry{name: name, mode: mode, data: data})
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].name < entries[j].name })
	return writeArchive(outPath, entries)
}

func checkDeployMacho(info *machoFile, label string) error {
	for _, dylib := range info.dylibs {
		if dylib != "/usr/lib/libSystem.B.dylib" {
			return fmt.Errorf("%s links unexpected dylib %q", label, dylib)
		}
	}
	return nil
}

func addObsBundle(obsDir, root string, files *map[string][]byte, dirs *map[string]bool) error {
	info, err := os.Stat(obsDir)
	if err != nil {
		return fmt.Errorf("inspect OBS bundle: %w", err)
	}
	if !info.IsDir() {
		return fmt.Errorf("OBS bundle is not a directory: %s", obsDir)
	}
	bundlePrefix := path.Join(root, obsBundleName)
	(*dirs)[bundlePrefix] = true
	seen := map[string]bool{}
	err = filepath.WalkDir(obsDir, func(current string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		rel, err := filepath.Rel(obsDir, current)
		if err != nil {
			return err
		}
		if rel == "." {
			return nil
		}
		rel = filepath.ToSlash(rel)
		if strings.HasPrefix(rel, "/") || rel == ".." || strings.HasPrefix(rel, "../") || strings.Contains(rel, "/../") {
			return fmt.Errorf("unsafe path in OBS bundle: %s", rel)
		}
		name := path.Join(bundlePrefix, rel)
		if entry.IsDir() {
			(*dirs)[name] = true
			return nil
		}
		if entry.Type()&os.ModeSymlink != 0 {
			target, err := os.Stat(current)
			if err != nil {
				return fmt.Errorf("resolve symlink in OBS bundle %s: %w", rel, err)
			}
			if target.IsDir() || !target.Mode().IsRegular() {
				return fmt.Errorf("unsupported symlink target in OBS bundle: %s", rel)
			}
		} else if !entry.Type().IsRegular() {
			return fmt.Errorf("unsupported file type in OBS bundle: %s", rel)
		}
		data, err := os.ReadFile(current)
		if err != nil {
			return err
		}
		seen[rel] = true
		(*files)[name] = data
		return nil
	})
	if err != nil {
		return fmt.Errorf("read OBS bundle: %w", err)
	}
	for _, required := range []string{"Contents/Info.plist", "Contents/MacOS/" + obsExecutableName} {
		if !seen[required] {
			return fmt.Errorf("OBS bundle is missing %s", required)
		}
	}
	plist := string((*files)[path.Join(bundlePrefix, "Contents", "Info.plist")])
	for _, required := range []string{
		"<key>CFBundleExecutable</key>",
		"<string>strimserver-output</string>",
		"<string>cc.cmposer.strimserver.output</string>",
		"<string>BNDL</string>",
	} {
		if !strings.Contains(plist, required) {
			return fmt.Errorf("OBS bundle Info.plist is missing %s", required)
		}
	}
	binaryName := path.Join(bundlePrefix, "Contents", "MacOS", obsExecutableName)
	binary := (*files)[binaryName]
	signedBinary, err := ensureAdhocSigned(binary, obsExecutableName)
	if err != nil {
		return fmt.Errorf("sign OBS plugin binary: %w", err)
	}
	(*files)[binaryName] = signedBinary
	obsInfo, err := verifyMacho(signedBinary, "OBS plugin binary", fileTypeBundle, obsExecutableName)
	if err != nil {
		return err
	}
	if err := checkObsPluginMacho(obsInfo, "OBS plugin binary"); err != nil {
		return err
	}
	return nil
}

func addStreamDeckBundle(tarPath, root string, files *map[string][]byte, dirs *map[string]bool) error {
	file, err := os.Open(tarPath)
	if err != nil {
		return fmt.Errorf("open Stream Deck bundle %s: %w", tarPath, err)
	}
	defer file.Close()
	gz, err := gzip.NewReader(file)
	if err != nil {
		return fmt.Errorf("read Stream Deck bundle gzip: %w", err)
	}
	defer gz.Close()
	reader := tar.NewReader(gz)
	bundlePrefix := path.Join(root, streamDeckBundle)
	(*dirs)[bundlePrefix] = true
	seen := map[string]bool{}
	for {
		header, err := reader.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return fmt.Errorf("read Stream Deck bundle: %w", err)
		}
		name := header.Name
		if name == "" || strings.HasPrefix(name, "/") || strings.Contains(name, "\\") {
			return fmt.Errorf("unsafe path in Stream Deck bundle: %q", name)
		}
		clean := path.Clean(strings.TrimSuffix(name, "/"))
		if clean == "." || clean == ".." || strings.HasPrefix(clean, "../") {
			return fmt.Errorf("unsafe path in Stream Deck bundle: %q", name)
		}
		if clean != streamDeckBundle && !strings.HasPrefix(clean, streamDeckBundle+"/") {
			return fmt.Errorf("unexpected Stream Deck bundle path %q", name)
		}
		switch header.Typeflag {
		case tar.TypeDir:
			if clean == streamDeckBundle {
				continue
			}
			rel := strings.TrimPrefix(clean, streamDeckBundle+"/")
			(*dirs)[path.Join(bundlePrefix, rel)] = true
		case tar.TypeReg, tar.TypeRegA:
			rel := strings.TrimPrefix(clean, streamDeckBundle+"/")
			if rel == clean {
				return fmt.Errorf("Stream Deck bundle entry outside bundle: %q", name)
			}
			data, err := io.ReadAll(reader)
			if err != nil {
				return fmt.Errorf("read Stream Deck bundle entry %s: %w", name, err)
			}
			seen[rel] = true
			(*files)[path.Join(bundlePrefix, rel)] = data
		default:
			return fmt.Errorf("unsupported Stream Deck bundle entry type %d for %q", header.Typeflag, name)
		}
	}
	manifestData, ok := (*files)[path.Join(bundlePrefix, "manifest.json")]
	if !ok {
		return fmt.Errorf("Stream Deck bundle is missing manifest.json")
	}
	var manifest streamDeckManifest
	if err := json.Unmarshal(manifestData, &manifest); err != nil {
		return fmt.Errorf("parse Stream Deck manifest.json: %w", err)
	}
	if manifest.UUID != streamDeckUUID {
		return fmt.Errorf("Stream Deck manifest UUID = %q, want %s", manifest.UUID, streamDeckUUID)
	}
	if manifest.CodePath != streamDeckCodePath {
		return fmt.Errorf("Stream Deck manifest CodePath = %q, want %s", manifest.CodePath, streamDeckCodePath)
	}
	if !seen[manifest.CodePath] {
		return fmt.Errorf("Stream Deck manifest CodePath %s is missing from bundle", manifest.CodePath)
	}
	foundAction := false
	for _, action := range manifest.Actions {
		if action.UUID == streamDeckAction {
			foundAction = true
		}
	}
	if !foundAction {
		return fmt.Errorf("Stream Deck manifest is missing action %s", streamDeckAction)
	}
	return nil
}

func writeArchive(outPath string, entries []archiveEntry) error {
	var buffer bytes.Buffer
	gz, err := gzip.NewWriterLevel(&buffer, gzip.BestCompression)
	if err != nil {
		return err
	}
	gz.Header.ModTime = fixedModTime
	gz.Header.OS = 255
	writer := tar.NewWriter(gz)
	for _, entry := range entries {
		header := &tar.Header{
			Name:     entry.name,
			Mode:     entry.mode,
			Uid:      0,
			Gid:      0,
			ModTime:  fixedModTime,
			Typeflag: tar.TypeReg,
			Format:   tar.FormatUSTAR,
		}
		if entry.dir {
			header.Typeflag = tar.TypeDir
			header.Size = 0
		} else {
			header.Size = int64(len(entry.data))
		}
		if err := writer.WriteHeader(header); err != nil {
			return fmt.Errorf("write tar header %s: %w", entry.name, err)
		}
		if !entry.dir {
			if _, err := writer.Write(entry.data); err != nil {
				return fmt.Errorf("write tar entry %s: %w", entry.name, err)
			}
		}
	}
	if err := writer.Close(); err != nil {
		return err
	}
	if err := gz.Close(); err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(outPath), 0o755); err != nil {
		return err
	}
	return os.WriteFile(outPath, buffer.Bytes(), 0o644)
}

func VerifyArchive(archivePath string) error {
	entries, err := readArchive(archivePath)
	if err != nil {
		return err
	}
	required := []string{
		defaultPrefix + "/",
		defaultPrefix + "/" + deployBinaryName,
		defaultPrefix + "/" + obsBundleName + "/",
		defaultPrefix + "/" + obsBundleName + "/Contents/Info.plist",
		defaultPrefix + "/" + obsBundleName + "/Contents/MacOS/" + obsExecutableName,
		defaultPrefix + "/" + streamDeckBundle + "/manifest.json",
		defaultPrefix + "/" + streamDeckBundle + "/bin/plugin.js",
	}
	for _, name := range required {
		if _, ok := entries[name]; !ok {
			return fmt.Errorf("archive is missing required entry %s", name)
		}
	}
	for name := range entries {
		if name != defaultPrefix+"/" && !strings.HasPrefix(name, defaultPrefix+"/") {
			return fmt.Errorf("archive entry %s is outside %s/", name, defaultPrefix)
		}
		trimmed := strings.TrimSuffix(name, "/")
		top := strings.SplitN(trimmed, "/", 2)[0]
		if top != defaultPrefix {
			return fmt.Errorf("unexpected top-level archive entry %s", name)
		}
	}
	for name, entry := range entries {
		if entry.header.Typeflag != tar.TypeDir && entry.header.Typeflag != tar.TypeReg && entry.header.Typeflag != tar.TypeRegA {
			return fmt.Errorf("archive entry %s has unsupported type %d", name, entry.header.Typeflag)
		}
		if entry.header.Uid != 0 || entry.header.Gid != 0 || entry.header.Uname != "" || entry.header.Gname != "" {
			return fmt.Errorf("archive entry %s has non-deterministic ownership", name)
		}
		if !entry.header.ModTime.Equal(fixedModTime) {
			return fmt.Errorf("archive entry %s has non-deterministic mtime %s", name, entry.header.ModTime)
		}
		if entry.header.Typeflag == tar.TypeDir {
			if entry.header.Mode&0o7777 != 0o755 {
				return fmt.Errorf("archive directory %s has mode %#o, want 0755", name, entry.header.Mode)
			}
			continue
		}
		expectedMode := int64(0o644)
		if strings.HasSuffix(name, "/"+deployBinaryName) || strings.HasSuffix(name, "/"+obsExecutableName) {
			expectedMode = 0o755
		}
		if entry.header.Mode&0o7777 != expectedMode {
			return fmt.Errorf("archive file %s has mode %#o, want %#o", name, entry.header.Mode, expectedMode)
		}
		if forbiddenSecretName(name) {
			return fmt.Errorf("archive contains secret-like file %s", name)
		}
		if !isMachO(entry.data) && containsSecretMarker(entry.data) {
			return fmt.Errorf("archive contains secret-like content in %s", name)
		}
		if name == defaultPrefix+"/"+deployBinaryName {
			info, err := verifyMacho(entry.data, "strimserver-deploy", fileTypeExecute, deployBinaryName)
			if err != nil {
				return err
			}
			if err := checkDeployMacho(info, "strimserver-deploy"); err != nil {
				return err
			}
		}
		if name == defaultPrefix+"/"+obsBundleName+"/Contents/MacOS/"+obsExecutableName {
			info, err := verifyMacho(entry.data, "OBS plugin binary", fileTypeBundle, obsExecutableName)
			if err != nil {
				return err
			}
			if err := checkObsPluginMacho(info, "OBS plugin binary"); err != nil {
				return err
			}
		}
		if name == defaultPrefix+"/"+streamDeckBundle+"/manifest.json" {
			var manifest streamDeckManifest
			if err := json.Unmarshal(entry.data, &manifest); err != nil {
				return fmt.Errorf("parse Stream Deck manifest in archive: %w", err)
			}
			if manifest.UUID != streamDeckUUID || manifest.CodePath != streamDeckCodePath {
				return fmt.Errorf("Stream Deck manifest in archive has unexpected UUID/CodePath")
			}
		}
	}
	plist := entries[defaultPrefix+"/"+obsBundleName+"/Contents/Info.plist"].data
	if !strings.Contains(string(plist), "<string>cc.cmposer.strimserver.output</string>") {
		return fmt.Errorf("archive OBS Info.plist has unexpected bundle identifier")
	}
	return nil
}

type archiveReadEntry struct {
	header tar.Header
	data   []byte
}

func readArchive(archivePath string) (map[string]*archiveReadEntry, error) {
	file, err := os.Open(archivePath)
	if err != nil {
		return nil, fmt.Errorf("open archive: %w", err)
	}
	defer file.Close()
	gz, err := gzip.NewReader(file)
	if err != nil {
		return nil, fmt.Errorf("read archive gzip: %w", err)
	}
	defer gz.Close()
	if !gz.ModTime.Equal(fixedModTime) {
		return nil, fmt.Errorf("archive gzip mtime = %s, want %s", gz.ModTime, fixedModTime)
	}
	reader := tar.NewReader(gz)
	entries := map[string]*archiveReadEntry{}
	for {
		header, err := reader.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return nil, fmt.Errorf("read archive: %w", err)
		}
		if _, duplicate := entries[header.Name]; duplicate {
			return nil, fmt.Errorf("duplicate archive entry %s", header.Name)
		}
		headerCopy := *header
		entry := &archiveReadEntry{header: headerCopy}
		if header.Typeflag == tar.TypeReg || header.Typeflag == tar.TypeRegA {
			data, err := io.ReadAll(reader)
			if err != nil {
				return nil, fmt.Errorf("read archive entry %s: %w", header.Name, err)
			}
			entry.data = data
		}
		entries[header.Name] = entry
	}
	return entries, nil
}

func isMachO(data []byte) bool {
	if len(data) < 4 {
		return false
	}
	magic := uint32(data[0])<<24 | uint32(data[1])<<16 | uint32(data[2])<<8 | uint32(data[3])
	be := uint32(data[0]) | uint32(data[1])<<8 | uint32(data[2])<<16 | uint32(data[3])<<24
	return magic == machMagic64 || magic == fatMagic || magic == fatMagic64 || be == machMagic64
}

func forbiddenSecretName(name string) bool {
	base := strings.ToLower(path.Base(strings.TrimSuffix(name, "/")))
	if strings.HasSuffix(base, ".pem") || strings.HasSuffix(base, ".key") || strings.HasSuffix(base, ".crt") ||
		strings.HasSuffix(base, ".p12") || strings.HasSuffix(base, ".pfx") || strings.HasSuffix(base, ".env") {
		return true
	}
	switch base {
	case "client.crt", "client.key", "ca.crt", "server.crt", "server.key", "streamer.json",
		"local-encoder.env", ".strimserver-local-encoder.env", "id_rsa", "id_ed25519", "authorized_keys":
		return true
	}
	return false
}

func containsSecretMarker(data []byte) bool {
	rest := data
	for {
		index := bytes.Index(rest, []byte("-----BEGIN "))
		if index < 0 {
			return false
		}
		candidate := rest[index+len("-----BEGIN "):]
		end := bytes.Index(candidate, []byte("-----"))
		if end > 0 {
			label := candidate[:end]
			validLabel := true
			for _, value := range label {
				if !(value >= 'A' && value <= 'Z') && value != ' ' && !(value >= '0' && value <= '9') {
					validLabel = false
					break
				}
			}
			if validLabel && end+5 < len(candidate) {
				next := candidate[end+5]
				if next == '\n' || next == '\r' {
					body := candidate[end+5:]
					body = bytes.TrimLeft(body, "\r\n")
					if len(body) >= 16 {
						isBase64 := true
						for _, value := range body[:16] {
							if !((value >= 'A' && value <= 'Z') || (value >= 'a' && value <= 'z') ||
								(value >= '0' && value <= '9') || value == '+' || value == '/' || value == '=' || value == '\n' || value == '\r') {
								isBase64 = false
								break
							}
						}
						if isBase64 {
							return true
						}
					}
				}
			}
		}
		rest = rest[index+len("-----BEGIN "):]
	}
}
