package multi

import (
	"os"
	"path/filepath"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func TestEmptyDraftDirectoryIsWatchedUntilRemoved(t *testing.T) {
	dir := t.TempDir()
	watch := NewRefWatch(dir, VersionPrefix)
	initial := watch.Count()
	group := filepath.Join(dir, VersionPrefix, "late")
	if err := os.MkdirAll(group, 0o755); err != nil {
		t.Fatal(err)
	}
	var scanned kit.FileStamp
	refresh := func(count int) {
		t.Helper()
		if !watch.Changed() {
			t.Fatal("missed directory change")
		}
		if err := watch.draftDirs(&scanned); err != nil {
			t.Fatal(err)
		}
		if watch.Count() != count || watch.Changed() {
			t.Fatalf("unstable watch, got %d paths, want %d", watch.Count(), count)
		}
	}
	refresh(initial + 1)
	if err := os.WriteFile(filepath.Join(group, "tip"), []byte("v"), 0o644); err != nil {
		t.Fatal(err)
	}
	refresh(initial + 1)
	if err := os.RemoveAll(group); err != nil {
		t.Fatal(err)
	}
	refresh(initial)
}
