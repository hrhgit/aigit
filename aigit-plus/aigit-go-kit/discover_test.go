package kit

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

// 测试建库只用临时目录，不能继承调用方的仓库位置和配置。
func testGit(args ...string) *exec.Cmd {
	cmd := exec.Command("git", args...)
	IsolateEnv(cmd)
	cmd.Env = append(cmd.Env, "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull)
	return cmd
}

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
		if out, err := testGit(args...).CombinedOutput(); err != nil {
			t.Fatalf("git %v: %s %v", args, out, err)
		}
	}
	for _, path := range []string{repo, filepath.Join(repo, ".git"), linked, filepath.Join(linked, ".git"), bare} {
		want, err := discover(path, true)
		if err != nil {
			t.Fatal(err)
		}
		got, err := DiscoverLocal(path)
		if err != nil || *want != *got {
			t.Errorf("%s: git=%+v local=%+v err=%v", path, want, got, err)
		}
	}
}
