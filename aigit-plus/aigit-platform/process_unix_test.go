//go:build darwin || linux

package main

import (
	"golang.org/x/sys/unix"
	"os"
	"path/filepath"
	"slices"
	"testing"
)

func TestOpenAndMappedFiles(t *testing.T) {
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	open, err := os.Create(filepath.Join(dir, "open"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := open.Close(); err != nil {
			t.Error(err)
		}
	}()
	mapped, err := os.Create(filepath.Join(dir, "mapped"))
	if err != nil {
		t.Fatal(err)
	}
	if err := mapped.Truncate(4096); err != nil {
		t.Fatal(err)
	}
	data, err := unix.Mmap(int(mapped.Fd()), 0, 4096, unix.PROT_READ, unix.MAP_PRIVATE)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := unix.Munmap(data); err != nil {
			t.Error(err)
		}
	}()
	if err := mapped.Close(); err != nil {
		t.Fatal(err)
	}
	table, err := currentTable()
	if err != nil {
		t.Fatal(err)
	}
	for _, p := range table.Procs {
		if p.PID != uint32(os.Getpid()) {
			continue
		}
		if p.Exe == nil || p.Cwd == nil || p.PPID != uint32(os.Getppid()) || p.Start <= 0 {
			t.Fatal("进程信息不全")
		}
		for _, path := range []string{open.Name(), mapped.Name()} {
			if !slices.Contains(p.Files, path) {
				t.Error("缺少", path)
			}
		}
	}
}
