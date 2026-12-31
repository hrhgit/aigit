package kit

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestRequestStream(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("test uses an executable Python script")
	}
	root := t.TempDir()
	other := filepath.Join(root, "other")
	if err := os.Mkdir(other, 0700); err != nil {
		t.Fatal(err)
	}
	script, err := os.ReadFile("../aigit-plugin-kit/samples/request-stream.py")
	if err != nil {
		t.Fatal(err)
	}
	fake := filepath.Join(root, "fake")
	if err := os.WriteFile(fake, script, 0700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("AIGIT_EXE", fake)
	t.Setenv("AIGIT_AGENT", "codex/a")
	type reply struct {
		PID   int    `json:"pid"`
		Agent string `json:"agent"`
	}
	ask := func(dir, op string) reply {
		t.Helper()
		var got reply
		if err := Request(dir, map[string]any{"op": op}, &got); err != nil {
			t.Fatal(err)
		}
		if got.Agent != os.Getenv("AIGIT_AGENT") {
			t.Fatal(got)
		}
		return got
	}
	func() {
		app := &App{}
		defer app.Recover()
		first := ask(root, "main")
		t.Setenv("AIGIT_AGENT", "codex/b")
		if ask(root, "main").PID == first.PID {
			t.Fatal("identity shared")
		}
		t.Setenv("AIGIT_AGENT", "codex/a")
		if ask(other, "main").PID == first.PID || ask(root, "main") != first {
			t.Fatal("wrong stream")
		}
		retried := ask(root, "merge")
		if retried == first {
			t.Fatal("expected a new process")
		}
		if err := Request(root, map[string]any{"op": "advance"}, nil); !IsCode(err, "changed") || ask(root, "main") != retried {
			t.Fatalf("refusal: %v", err)
		}
		for _, op := range []string{"publish", "close"} {
			req := map[string]any{"op": op, "expect": map[string]any{"queued": false}}
			if err := Request(root, req, nil); !IsCode(err, "result_unknown") {
				t.Fatalf("%s: %v", op, err)
			}
		}
		ask(root, "main")
	}()
	log, err := os.ReadFile(filepath.Join(root, "calls"))
	if err != nil {
		t.Fatal(err)
	}
	for op, count := range map[string]int{"merge": 2, "publish": 1, "close": 1, "eof": 3} {
		if strings.Count(string(log), op+"\n") != count {
			t.Fatalf("%s: %s", op, log)
		}
	}
}
