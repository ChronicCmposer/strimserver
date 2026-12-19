package linker_test

import (
	"debug/elf"
	"os"
	"path/filepath"
	"testing"
)

func TestStaticMuslBinaries(t *testing.T) {
	cases := []struct {
		name    string
		machine elf.Machine
	}{
		{name: "strimserver-cli-amd64", machine: elf.EM_X86_64},
		{name: "strimserver-cli-arm64", machine: elf.EM_AARCH64},
	}
	srcdir := os.Getenv("TEST_SRCDIR")
	workspace := os.Getenv("TEST_WORKSPACE")
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			path := filepath.Join(srcdir, workspace, "core/cli", tc.name)
			f, err := elf.Open(path)
			if err != nil {
				t.Fatalf("open %s: %v", path, err)
			}
			defer f.Close()
			if f.Class != elf.ELFCLASS64 {
				t.Fatalf("%s class = %v, want ELFCLASS64", tc.name, f.Class)
			}
			if f.Machine != tc.machine {
				t.Fatalf("%s machine = %v, want %v", tc.name, f.Machine, tc.machine)
			}
			if f.Type != elf.ET_EXEC && f.Type != elf.ET_DYN {
				t.Fatalf("%s type = %v, want executable", tc.name, f.Type)
			}
			for _, p := range f.Progs {
				if p.Type == elf.PT_INTERP {
					t.Fatalf("%s has PT_INTERP", tc.name)
				}
			}
			if f.SectionByType(elf.SHT_DYNAMIC) != nil {
				needed, err := f.DynString(elf.DT_NEEDED)
				if err != nil {
					t.Fatalf("%s dyn needed: %v", tc.name, err)
				}
				if len(needed) != 0 {
					t.Fatalf("%s DT_NEEDED = %v, want none", tc.name, needed)
				}
			}
		})
	}
}
