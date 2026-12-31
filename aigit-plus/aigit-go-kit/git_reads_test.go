package kit

import (
	"bytes"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestSharedReadsAndMovingMain(t *testing.T) {
	root := t.TempDir()
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	t.Setenv("GIT_CONFIG_GLOBAL", filepath.Join(t.TempDir(), "global"))
	git := func(args ...string) string {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %s %v", args, out, err)
		}
		return strings.TrimSpace(string(out))
	}
	git("init", "-q")
	git("config", "user.name", "test")
	git("config", "user.email", "test@example.invalid")
	if err := os.WriteFile(filepath.Join(root, "a"), []byte("a\x00b"), 0600); err != nil {
		t.Fatal(err)
	}
	git("add", "a")
	git("commit", "-qm", "one")
	one := git("rev-parse", "HEAD")
	tree := git("rev-parse", "HEAD^{tree}")
	git("commit", "--allow-empty", "-qm", "two")
	two := git("rev-parse", "HEAD")
	git("update-ref", mainRef, one)
	trace := filepath.Join(t.TempDir(), "trace")
	t.Setenv("GIT_TRACE2_EVENT", trace)
	func() {
		app := &App{}
		defer app.Recover()
		for i, tip := range []string{one, two} {
			g, err := Discover(root)
			if err != nil {
				t.Fatal(err)
			}
			if i == 1 {
				git("update-ref", mainRef, two, one)
			}
			result, err := g.ObjectSpecs([]string{one, one + ":a", one + ":a"})
			if err != nil || !bytes.Equal(result[1], []byte("a\x00b")) || !bytes.Equal(result[2], result[1]) {
				t.Fatal(result, err)
			}
			result[1][0] = 'x'
			trees, err := g.OpenTrees()
			if err != nil {
				t.Fatal(err)
			}
			got, err := trees.Tree(one)
			trees.Close()
			if err != nil || got != tree {
				t.Fatal(got, err)
			}
			if user, err := g.Config("user.name"); err != nil || user == nil || *user != "test" {
				t.Fatal(user, err)
			}
			values, err := g.ConfigAll("user.name", true)
			if err != nil || len(values) != 1 || values[0] != "test" {
				t.Fatal(values, err)
			}
			current, err := g.ReadRef(mainRef)
			if err != nil || current == nil || *current != tip {
				t.Fatal(current, err)
			}
			if _, err := g.Run(nil, "update-ref", "refs/aigit/observed", *current); err != nil {
				t.Fatal(err)
			}
		}
	}()
	if git("rev-parse", "refs/aigit/observed") != two {
		t.Fatal("wrote old main")
	}
	data, err := os.ReadFile(trace)
	if err != nil {
		t.Fatal(err)
	}
	counts := map[string]int{}
	for line := range bytes.SplitSeq(data, []byte("\n")) {
		if len(line) == 0 {
			continue
		}
		var row struct {
			Event string   `json:"event"`
			Args  []string `json:"argv" kit:"optional"`
		}
		if err := Decode(line, &row); err != nil {
			t.Fatal(err)
		}
		if row.Event == "start" {
			for _, arg := range row.Args {
				counts[arg]++
			}
		}
	}
	if counts["cat-file"] != 1 || counts["config"] != 1 || counts["--git-common-dir"] > 1 {
		t.Fatalf("Git starts: %v", counts)
	}

	g, err := Discover(root)
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range []string{"one", "two"} {
		git("config", "user.name", value)
		if got, err := g.Config("user.name"); err != nil || got == nil || *got != value {
			t.Fatal(got, err)
		}
	}
}
