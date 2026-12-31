package kit

import (
	"os/exec"
	"path/filepath"
	"testing"
)

func TestDiscoverLocalMatchesGit(t *testing.T) {
	root := t.TempDir()
	repo := filepath.Join(root, "main")
	linked := filepath.Join(root, "linked")
	bare := filepath.Join(root, "bare")
	for _, args := range [][]string{
		{"init", "-q", repo},
		{"-C", repo, "-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "--allow-empty", "-qm", "initial"},
		{"-C", repo, "worktree", "add", "--detach", "-q", linked},
		{"init", "-q", "--bare", bare},
	} {
		if out, err := exec.Command("git", args...).CombinedOutput(); err != nil {
			t.Fatalf("git %v: %s %v", args, out, err)
		}
	}
	for _, path := range []string{repo, filepath.Join(repo, ".git"), linked, filepath.Join(linked, ".git"), bare} {
		want, err := DiscoverWorktree(path)
		if err != nil {
			t.Fatal(err)
		}
		got, err := DiscoverLocal(path)
		if err != nil || *want != *got {
			t.Errorf("%s: git=%+v local=%+v err=%v", path, want, got, err)
		}
	}
}
