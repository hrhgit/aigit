package match

import (
	"reflect"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
)

func TestSplit(t *testing.T) {
	wraps := []Wrap{{"aigit", "test", "exec", "--"}}
	for line, want := range map[string]event.Commands{
		"cd x && git push origin main":         {{"cd", "x"}, {"git", "push", "origin", "main"}},
		`echo "git push"`:                      {{"echo", "git push"}},
		"A=1 B=2 git push":                     {{"git", "push"}},
		"env A=1 git push":                     {{"git", "push"}},
		"aigit test exec -- cargo test -p x":   {{"cargo", "test", "-p", "x"}},
		"nohup time git push &":                {{"git", "push"}},
		"cat a | grep 'x y' > out 2>&1; ls":    {{"cat", "a"}, {"grep", "x y"}, {"ls"}},
		"if true; then git push; fi":           {{"true"}, {"git", "push"}},
		"(git push)":                           {{"git", "push"}},
		"cat <<EOF\ngit push\nEOF":             {{"cat"}},
		`git\ push`:                            {{"git push"}},
		"git pu\\\nsh":                         {{"git", "push"}},
		"X=1":                                  {},
		"echo 'unclosed":                       nil,
		"git push \"$(git branch)\" ${remote}": {{"git", "push", "$(git branch)", "${remote}"}, {"git", "branch"}},
	} {
		if got := Split(line, wraps); !reflect.DeepEqual(got, want) {
			t.Errorf("%q 拆成 %q，应当是 %q", line, got, want)
		}
	}
}

func TestPath(t *testing.T) {
	for _, c := range []struct {
		pattern, path string
		want          bool
	}{
		{"docs/**", "docs/a/b.md", true},
		{"docs/**", "x/docs/a.md", false},
		{"docs", "docs/a/b.md", true},
		{"docs/", "x/docs/a.md", true},
		{"/docs", "x/docs/a.md", false},
		{"*.rs", "src/a.rs", true},
		{"*.rs", "src/a.rs.bak", false},
		{"src/*.rs", "src/x/a.rs", false},
		{"src/**/a.rs", "src/a.rs", true},
		{"src/**/a.rs", "src/x/y/a.rs", true},
		{"a[0-9].txt", "a3.txt", true},
		{"a[!0-9].txt", "a3.txt", false},
		{`a\*b`, "a*b", true},
		{"a+b", "a+b", true},
		{"a.b", "axb", false},
	} {
		rule, err := newPathRule(c.pattern)
		if err != nil {
			t.Fatal(err)
		}
		if rule.hits(c.path) != c.want {
			t.Errorf("%s 对 %s 应当是 %v", c.pattern, c.path, c.want)
		}
	}
}

func TestHits(t *testing.T) {
	sub := "a1"
	run := &event.Event{Type: event.ToolEnd, Session: "claude/s1", Dir: "/w", Actor: &sub, Data: event.Tool{
		Tool: "Bash", Kind: []string{"run"}, Commands: event.Commands{{"cargo", "test"}}, OK: event.Ptr(false),
		Outcome: event.Ptr(event.Failed), Reads: []event.Read{{Path: "src/a.rs"}}, Writes: &event.Paths{"out/b.txt"},
	}}
	end := &event.Event{Type: event.TurnEnd, Session: "codex/s2", Dir: "/w", Data: event.Turned{Outcome: event.Normal}}
	for text, want := range map[string][2]bool{
		`{}`:                               {true, true},
		`{"type":"tool.*"}`:                {true, false},
		`{"type":["turn.end","tool.end"]}`: {true, true},
		`{"host":"codex"}`:                 {false, true},
		`{"session":"claude/s1"}`:          {true, false},
		`{"actor":"main"}`:                 {false, true},
		`{"actor":"sub"}`:                  {true, false},
		`{"kind":"run","command":"cargo test","ok":false}`: {true, false},
		`{"command":"cargo"}`:                              {true, false},
		`{"command":"cargo tes"}`:                          {false, false},
		`{"path":"src/**"}`:                                {true, false},
		`{"path":"*.txt"}`:                                 {true, false},
		`{"outcome":["normal","failed"]}`:                  {true, true},
		`{"data":{"again":false}}`:                         {false, true},
		`{"not":{"host":"claude"}}`:                        {false, true},
		`{"type":"tool.end","not":{"ok":false}}`:           {false, false},
		`{"type":"card.done"}`:                             {false, false},
	} {
		m, err := Parse([]byte(text))
		if err != nil {
			t.Fatal(err)
		}
		if got := [2]bool{m.Hits(run), m.Hits(end)}; got != want {
			t.Errorf("%s 得到 %v，应当是 %v", text, got, want)
		}
	}
	for _, wrong := range []string{`{"typ":"x"}`, `{"type":"tool.done"}`, `{"path":"!a"}`, `{"command":" "}`, `[]`, `{"tag":{"card":"1"}}`} {
		if _, err := Parse([]byte(wrong)); err == nil {
			t.Errorf("%s 应当报错", wrong)
		}
	}
}
