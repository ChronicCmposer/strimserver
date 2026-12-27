package shell_userland

import (
	"debug/elf"
	"encoding/base64"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

const xzFixtureBase64 = "/Td6WFoAAATm1rRGAgAhARYAAAB0L+Wj4Cf/AKpdABcL3ASAUDIm7h19G/PyyzPs7Pg38OrWeznBvBtWH3VunhnX8ZVi1dutW8VtrRSGQpkg6gBUZhYzjFPmRgpt8ZfpvEVYKhIPyJlHpyasoRLvBi6M8ykfbHV3+TxXC5r85PczPLgH7DGkmqYsahTiKVHWABDTqp3j8HoiP1Ut+SUdxFJzE2wOnYuisY2O2hVwicKu2iZnnUqqjLe5QGH0nSwzFt3Zy/3NskcAAAAAji78m3VjDQkAAcYBgFAAAE+YYbixxGf7AgAAAAAEWVo="

func workspacePath(t *testing.T, elems ...string) string {
	t.Helper()
	srcdir := os.Getenv("TEST_SRCDIR")
	if srcdir == "" {
		t.Fatal("TEST_SRCDIR is not set")
	}
	roots := []string{}
	if workspace := os.Getenv("TEST_WORKSPACE"); workspace != "" {
		roots = append(roots, filepath.Join(srcdir, workspace))
	}
	roots = append(roots, filepath.Join(srcdir, "_main"))
	var tried []string
	for _, root := range roots {
		candidate := filepath.Join(append([]string{root}, elems...)...)
		tried = append(tried, candidate)
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	t.Fatalf("runfile %v not found; tried %v", elems, tried)
	return ""
}

func binDir(t *testing.T) string {
	t.Helper()
	srcdir := os.Getenv("TEST_SRCDIR")
	if srcdir == "" {
		t.Fatal("TEST_SRCDIR is not set")
	}
	roots := []string{}
	if workspace := os.Getenv("TEST_WORKSPACE"); workspace != "" {
		roots = append(roots, filepath.Join(srcdir, workspace))
	}
	roots = append(roots, filepath.Join(srcdir, "_main"))
	var tried []string
	for _, root := range roots {
		candidate := filepath.Join(root, "third_party", "shell-userland", "bin")
		tried = append(tried, candidate)
		if info, err := os.Stat(candidate); err == nil && info.IsDir() {
			return candidate
		}
	}
	t.Fatalf("staged bin directory not found; tried %v", tried)
	return ""
}

func TestPinMetadata(t *testing.T) {
	data, err := os.ReadFile(workspacePath(t, "third_party", "shell-userland", "pin.json"))
	if err != nil {
		t.Fatal(err)
	}
	var doc struct {
		Name     string `json:"name"`
		Version  string `json:"version"`
		Snapshot string `json:"snapshot"`
		Upstream string `json:"upstream"`
		TestOnly bool   `json:"test_only"`
		Packages map[string]struct {
			Version string `json:"version"`
			Binary  string `json:"binary"`
			Amd64   struct {
				URL    string `json:"url"`
				SHA256 string `json:"sha256"`
			} `json:"amd64"`
			Arm64 struct {
				URL    string `json:"url"`
				SHA256 string `json:"sha256"`
			} `json:"arm64"`
		} `json:"packages"`
	}
	if err := json.Unmarshal(data, &doc); err != nil {
		t.Fatalf("parse pin.json: %v", err)
	}
	if doc.Name != "shell-userland" || doc.Version != "20261104T000000Z" || doc.Snapshot != doc.Version {
		t.Fatalf("unexpected pin identity: %+v", doc)
	}
	if !doc.TestOnly {
		t.Fatal("pin must be marked test_only")
	}
	wantUpstream := "https://snapshot.debian.org/archive/debian/" + doc.Snapshot
	if doc.Upstream != wantUpstream {
		t.Fatalf("upstream = %q, want %q", doc.Upstream, wantUpstream)
	}
	wantPackages := map[string]struct {
		version string
		binary  string
	}{
		"bash-static":    {version: "5.3-4", binary: "usr/bin/bash-static"},
		"busybox-static": {version: "1.38.0-3+b1", binary: "usr/bin/busybox"},
	}
	if len(doc.Packages) != len(wantPackages) {
		t.Fatalf("packages = %d, want %d", len(doc.Packages), len(wantPackages))
	}
	for name, want := range wantPackages {
		pkg, ok := doc.Packages[name]
		if !ok {
			t.Fatalf("missing package %s", name)
		}
		if pkg.Version != want.version || pkg.Binary != want.binary {
			t.Errorf("package %s = %+v, want version %s binary %s", name, pkg, want.version, want.binary)
		}
		for arch, spec := range map[string]struct {
			url    string
			sha256 string
		}{
			"amd64": {url: pkg.Amd64.URL, sha256: pkg.Amd64.SHA256},
			"arm64": {url: pkg.Arm64.URL, sha256: pkg.Arm64.SHA256},
		} {
			if !strings.HasPrefix(spec.url, wantUpstream+"/pool/main/") {
				t.Errorf("%s/%s url = %q, want snapshot pool URL", name, arch, spec.url)
			}
			wantBase := name + "_" + pkg.Version + "_" + arch + ".deb"
			if filepath.Base(spec.url) != wantBase {
				t.Errorf("%s/%s url basename = %q, want %q", name, arch, filepath.Base(spec.url), wantBase)
			}
			if len(spec.sha256) != 64 || strings.Trim(spec.sha256, "0123456789abcdef") != "" {
				t.Errorf("%s/%s sha256 = %q, want 64 lowercase hex digits", name, arch, spec.sha256)
			}
		}
	}
}

func TestStagedBinLayout(t *testing.T) {
	bin := binDir(t)
	entries, err := os.ReadDir(bin)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) == 0 {
		t.Fatal("staged bin directory is empty")
	}
	names := map[string]bool{}
	for _, entry := range entries {
		names[entry.Name()] = true
		info, err := os.Stat(filepath.Join(bin, entry.Name()))
		if err != nil {
			t.Errorf("stat %s: %v", entry.Name(), err)
			continue
		}
		if !info.Mode().IsRegular() {
			t.Errorf("%s is not a regular file", entry.Name())
		}
		if info.Mode()&0o111 == 0 {
			t.Errorf("%s is not executable", entry.Name())
		}
	}
	for _, required := range []string{"bash", "busybox", "sh", "awk", "find", "grep", "sed", "stat", "sha256sum", "tar", "tee", "timeout", "xz"} {
		if !names[required] {
			t.Errorf("staged bin is missing %s", required)
		}
	}
}

func assertStaticELF(t *testing.T, path string) {
	t.Helper()
	f, err := elf.Open(path)
	if err != nil {
		t.Fatalf("open %s as ELF: %v", path, err)
	}
	defer f.Close()
	for _, prog := range f.Progs {
		if prog.Type == elf.PT_INTERP {
			t.Errorf("%s has a PT_INTERP program header", path)
		}
	}
	if f.Section(".dynamic") != nil {
		needed, err := f.DynString(elf.DT_NEEDED)
		if err != nil {
			t.Fatalf("read DT_NEEDED from %s: %v", path, err)
		}
		if len(needed) != 0 {
			t.Errorf("%s needs shared libraries %v", path, needed)
		}
	}
}

func TestStaticBinaries(t *testing.T) {
	bin := binDir(t)
	assertStaticELF(t, filepath.Join(bin, "bash"))
	assertStaticELF(t, filepath.Join(bin, "busybox"))
}

func TestRunsWithBundledPath(t *testing.T) {
	bin := binDir(t)
	script := `set -euo pipefail
umask 022
bin=${PATH:?}
for tool in bash busybox sh awk basename cat chmod chown cmp cp cut date dirname env find grep head hostname id install ln ls mkdir mktemp mv od realpath rm rmdir sed seq sha256sum sleep sort stat tail tar tee test timeout touch tr uname wc which xz; do
  resolved="$(type -P "$tool")" || { echo "missing $tool" >&2; exit 1; }
  case "$resolved" in
    "$bin"/*) ;;
    *) echo "$tool resolved to $resolved outside $bin" >&2; exit 1 ;;
  esac
done
if type -P python3 >/dev/null 2>&1; then
  echo "unexpected host tool python3 is reachable" >&2
  exit 1
fi
[ "${BASH_VERSINFO[0]}" = 5 ]
[ "$(sh -c 'printf sh-ok')" = sh-ok ]
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
printf 'hello\n' >"$tmp/file"
[ "$(stat -c '%a' "$tmp/file")" = 644 ]
sum=$(sha256sum "$tmp/file" | awk '{print $1}')
[ "$sum" = 5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 ]
printf 'x\n' | tee -a "$tmp/file" >/dev/null
[ "$(wc -l <"$tmp/file")" = 2 ]
grep -q '^x$' "$tmp/file"
sed -n '1p' "$tmp/file" | grep -qx hello
head -n 1 "$tmp/file" | grep -qx hello
tail -n 1 "$tmp/file" | grep -qx x
cut -d' ' -f1 "$tmp/file" | head -n 1 | grep -qx hello
awk 'END { print NR }' "$tmp/file" | grep -qx 2
seq 1 3 | sort | tr '\n' ' ' | grep -q '^1 2 3 '
printf 'abcd' | od -An -v -tx1 | grep -qE '61 62 63 64'
cp "$tmp/file" "$tmp/copy"
mv "$tmp/copy" "$tmp/moved"
ln "$tmp/moved" "$tmp/link"
rm "$tmp/link" "$tmp/moved"
mkdir -p "$tmp/dir"
rmdir "$tmp/dir"
install -m 0644 "$tmp/file" "$tmp/installed"
cmp "$tmp/file" "$tmp/installed"
chmod 0600 "$tmp/installed"
chown 0:0 "$tmp/installed" 2>/dev/null || true
find "$tmp" -maxdepth 1 -type f -name file -print -quit | grep -q .
[ -n "$(realpath "$tmp/file")" ]
tar -cf "$tmp/archive.tar" -C "$tmp" file
mkdir "$tmp/tarout"
tar -xf "$tmp/archive.tar" -C "$tmp/tarout"
cmp "$tmp/file" "$tmp/tarout/file"
printf 'hello\n' >"$tmp/expected"
xz -t "$XZ_FIXTURE"
mkdir "$tmp/out"
tar -xJf "$XZ_FIXTURE" -C "$tmp/out"
cmp "$tmp/expected" "$tmp/out/file"
timeout 5 sleep 0
timeout 5 true
env PROBE=value bash -c '[ "$PROBE" = value ]'
date -u +%Y%m%d >/dev/null
uname -s | grep -q Linux
[ -n "$(id -u)" ]
[ -n "$(hostname)" ]
which sed >/dev/null
printf 'ok\n'
`
	fixtureData, err := base64.StdEncoding.DecodeString(xzFixtureBase64)
	if err != nil {
		t.Fatal(err)
	}
	fixture := filepath.Join(t.TempDir(), "fixture.tar.xz")
	if err := os.WriteFile(fixture, fixtureData, 0o644); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(filepath.Join(bin, "bash"), "--noprofile", "--norc", "-c", script)
	cmd.Env = []string{
		"PATH=" + bin,
		"XZ_FIXTURE=" + fixture,
		"HOME=" + t.TempDir(),
		"TMPDIR=" + t.TempDir(),
		"LC_ALL=C",
		"LANG=C",
		"TZ=UTC",
	}
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("staged userland script failed: %v\n%s", err, out)
	}
	if strings.TrimSpace(string(out)) != "ok" {
		t.Fatalf("staged userland output = %q, want ok", out)
	}
}
