package multi

import (
	"fmt"
	"maps"
	"os/exec"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func TestExpiryAndMergeTime(t *testing.T) {
	dir := t.TempDir()
	run := func(ts int64, args ...string) string {
		cmd := exec.Command("git", args...)
		cmd.Dir = dir
		date := fmt.Sprintf("%d +0000", ts)
		cmd.Env = []string{
			"GIT_CONFIG_NOSYSTEM=1", "HOME=" + dir,
			"GIT_AUTHOR_NAME=t", "GIT_AUTHOR_EMAIL=t@example.invalid",
			"GIT_COMMITTER_NAME=t", "GIT_COMMITTER_EMAIL=t@example.invalid",
			"GIT_AUTHOR_DATE=" + date, "GIT_COMMITTER_DATE=" + date,
		}
		data, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("%v %v %s", args, err, data)
		}
		return strings.TrimSpace(string(data))
	}
	const now, old = 1700000000, 1577923200
	run(now, "init", "-q", "-b", "main")
	tree := run(now, "write-tree")
	commit := func(ts int64, id string, parents ...string) string {
		args := []string{"commit-tree", tree, "-m", "land\n\nAigit-Change: " + id}
		for _, parent := range parents {
			args = append(args, "-p", parent)
		}
		return run(ts, args...)
	}
	first := commit(old, "c1")
	second := commit(now-60, "c2", first)
	tip := commit(now-30, "c3", second)
	repo, err := kit.Discover(dir)
	if err != nil {
		t.Fatal(err)
	}
	check := func(main string, shared *string, days uint64, want map[string]string) {
		t.Helper()
		got, err := (LandedQuery{shared, days, now}).candidates(repo, main)
		if err != nil || !maps.Equal(got, want) {
			t.Fatalf("got %v err %v want %v", got, err, want)
		}
	}
	recent := map[string]string{second: "c2", tip: "c3"}
	check(tip, &tip, 1, recent)
	check(tip, &tip, 0, nil)
	check(tip, &first, 0, recent)
	check(tip, nil, 14, recent)
	side := commit(old+3600, "side", first)
	merged := commit(now-10, "merge", tip, side)
	check(merged, &merged, 14, map[string]string{second: "c2", tip: "c3", merged: "merge", side: "side"})
	expired := commit(old+7200, "expired", first, side)
	last := commit(now, "last", expired)
	check(last, &last, 14, map[string]string{last: "last"})
}
