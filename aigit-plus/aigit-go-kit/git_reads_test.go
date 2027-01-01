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

func TestRepeatedObjectReadsHaveBoundedStorage(t *testing.T) {
	root := t.TempDir()
	cmd := exec.Command("git", "init", "-q", root)
	if err := cmd.Run(); err != nil {
		t.Fatal(err)
	}
	g, err := Discover(root)
	if err != nil {
		t.Fatal(err)
	}
	defer closeObjectReaders()
	reader := g.reader()
	var child *exec.Cmd
	var ids []string
	peak := 0
	for round := range 40 {
		data := bytes.Repeat([]byte{byte(round)}, 512*1024)
		id, err := g.WriteBlob(data)
		if err != nil {
			t.Fatal(err)
		}
		rows, err := g.Objects([]string{id, id})
		if err != nil || !bytes.Equal(rows[0], data) || !bytes.Equal(rows[1], data) {
			t.Fatalf("round %d: %v", round, err)
		}
		ids = append(ids, id)
		if !bytes.Equal(reader.bodies[id], data) {
			t.Fatalf("round %d: current object was not cached", round)
		}
		if round == 0 {
			child = reader.cmd
		}
		if child == nil || child != reader.cmd {
			t.Fatal("cat-file was restarted")
		}
		size := 0
		for _, body := range reader.bodies {
			size += len(body)
		}
		peak = max(peak, size)
	}
	t.Logf("peak retained object bytes: %d", peak)
	if peak > objectCacheBytes {
		t.Fatal("retained more than 8 MiB")
	}

	// 超过上限的一批里，新旧对象混在一起，结果仍须完整且有序。
	rows, err := g.Objects(ids)
	if err != nil || len(rows) != len(ids) {
		t.Fatalf("got %d objects: %v", len(rows), err)
	}
	for round, row := range rows {
		if !bytes.Equal(row, bytes.Repeat([]byte{byte(round)}, 512*1024)) {
			t.Fatalf("incorrect object %d", round)
		}
	}
	if len(reader.bodies) != 0 || reader.retained != 0 {
		t.Fatal("kept oversized batch")
	}
}

func TestReadCommitsReusesReaderAndChecksActualType(t *testing.T) {
	root := t.TempDir()
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	t.Setenv("GIT_CONFIG_GLOBAL", filepath.Join(root, "no-global-config"))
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
	git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "--allow-empty", "-qm", "base")
	base := git("rev-parse", "HEAD")
	tree := git("rev-parse", "HEAD^{tree}")
	missing := strings.Repeat("1", len(base))
	g, err := Discover(root)
	if err != nil {
		t.Fatal(err)
	}
	defer closeObjectReaders()
	got, err := g.ReadCommits([]string{base, tree, missing}, false)
	body, present := got[base]
	if err != nil || len(got) != 1 || !present || body != nil {
		t.Fatalf("types: %q, %v", got, err)
	}
	reader := g.reader().cmd
	got, err = g.ReadCommits([]string{base, tree, missing}, true)
	if err != nil || len(got) != 1 || !bytes.HasPrefix(got[base], []byte("tree "+tree+"\n")) {
		t.Fatalf("contents: %q, %v", got, err)
	}
	if reader == nil || g.reader().cmd != reader {
		t.Fatal("cat-file was restarted")
	}
}
