package main

import (
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"mvdan.cc/sh/v3/syntax"
	"os/exec"
	"slices"
	"strings"
)

var queuePlugin = kit.PeerPlugin[question]{Name: "run", About: "让直接执行的前台命令排队", Listen: `{"v":1,"match":{"type":"tool.ask","kind":"run"},"answer":true}`, Handle: intercept}

type question struct {
	kit.PeerEvent
	Can []string `json:"can"`
}

var queuedChecks = []string{
	"cargo test", "cargo check", "cargo build", "cargo clippy", "cargo nextest run", "cargo-nextest nextest run", "lake build",
	"pytest", "python -m pytest", "python3 -m pytest", "npm test", "npm run test", "npm run build", "npm run typecheck", "npm run check",
	"yarn test", "yarn build", "pnpm test", "pnpm build", "bun test", "go test", "go build", "go vet",
}

func changesExecution(name string) bool {
	switch name {
	case "PATH", "HOME", "TMP", "TMPDIR", "TEMP", "CODEX_THREAD_ID", "DSH_SESSION_ID":
		return true
	case "AIGIT_NO_LIB", "AIGIT_TEST_LONG":
		return false
	}
	for _, prefix := range []string{"GIT_", "XDG_", "CLAUDE_CODE_", "ANTIGRAVITY_", "AIGIT_"} {
		if strings.HasPrefix(name, prefix) {
			return true
		}
	}
	return false
}

// 只在一个确定的前台命令前插入前缀，保留赋值、引号和转义的原文。
func queuedCommand(src string) string {
	if strings.ContainsAny(src, "\n\r\x00\x60") || strings.Contains(src, "$(") || strings.Contains(src, "$"+"{") {
		return ""
	}
	f, err := syntax.NewParser(syntax.KeepComments(true)).Parse(strings.NewReader(src), "")
	if err != nil || len(f.Stmts) != 1 || len(f.Last) > 0 {
		return ""
	}
	stmt := f.Stmts[0]
	call, ok := stmt.Cmd.(*syntax.CallExpr)
	if !ok || stmt.Background || stmt.Negated || stmt.Semicolon.IsValid() || len(stmt.Redirs)+len(stmt.Comments) > 0 {
		return ""
	}
	for _, a := range call.Assigns {
		if a.Name == nil || changesExecution(a.Name.Value) || a.Append || a.Index != nil || a.Array != nil {
			return ""
		}
	}
	args := call.Args
	if len(args) > 0 && args[0].Lit() == "env" {
		args = args[1:]
		for len(args) > 0 {
			raw := src[args[0].Pos().Offset():args[0].End().Offset()]
			name, _, assign := strings.Cut(raw, "=")
			if !assign {
				break
			}
			if !syntax.ValidName(name) || changesExecution(name) || strings.ContainsAny(raw, "$*?[") {
				return ""
			}
			args = args[1:]
		}
	}
	words := make([]string, len(args))
	for i, arg := range args {
		for _, part := range arg.Parts {
			switch p := part.(type) {
			case *syntax.Lit:
				words[i] += p.Value
			case *syntax.SglQuoted:
				words[i] += p.Value
			case *syntax.DblQuoted:
				for _, q := range p.Parts {
					if l, ok := q.(*syntax.Lit); ok {
						words[i] += l.Value
					} else {
						words[i] += "$"
					}
				}
			case *syntax.ParamExp:
				words[i] += "$"
			default:
				return ""
			}
		}
		switch words[i] {
		case "--help", "-h", "--version", "-V":
			return ""
		}
	}
	for _, prefix := range queuedChecks {
		fields := strings.Fields(prefix)
		if len(words) >= len(fields) && slices.Equal(words[:len(fields)], fields) {
			at := args[0].Pos().Offset()
			return src[:at] + "aigit run -- " + src[at:]
		}
	}
	return ""
}

func intercept(_ *kit.Peer, e *question) (any, error) {
	var t struct {
		Command    *string   `json:"command" kit:"nullable"`
		Background *bool     `json:"background" kit:"nullable"`
		Writes     *[]string `json:"writes" kit:"nullable"`
		Nested     bool      `json:"nested" kit:"default"`
	}
	if err := kit.Decode(e.Data, &t); err != nil {
		return nil, err
	}
	if e.Late || t.Nested || t.Command == nil || kit.Says(t.Background) || t.Writes != nil && len(*t.Writes) > 0 {
		return nil, nil
	}
	cmd := queuedCommand(*t.Command)
	if cmd == "" {
		return nil, nil
	}
	if _, err := exec.LookPath("aigit"); err != nil {
		return nil, nil
	}
	g, err := kit.Discover(e.Dir)
	if err != nil {
		return nil, err
	}
	entries, err := g.ConfigRegexp(`^(aigit-agent\.testqueue|aigit-setup\.test\.enabled|aigit-test\.mode|aigit\.(onevent|status))$`, false)
	if err != nil {
		return nil, err
	}
	values := map[string]string{}
	points := map[string]bool{}
	for _, entry := range entries {
		values[entry.Key] = strings.ToLower(strings.TrimSpace(entry.Value))
		if entry.Value == "test" {
			points[entry.Key] = true
		}
	}
	if !points["aigit.onevent"] || !points["aigit.status"] {
		return nil, nil
	}
	for _, key := range []string{"aigit-agent.testqueue", "aigit-setup.test.enabled"} {
		if v, ok := values[key]; ok && !slices.Contains([]string{"true", "1", "yes", "on"}, v) {
			return nil, nil
		}
	}
	if mode, ok := values["aigit-test.mode"]; ok && mode != "part" && mode != "all" {
		return nil, nil
	}
	if slices.Contains(e.Can, "rewrite") {
		return map[string]any{"rewrite": map[string]string{"command": cmd}}, nil
	}
	if slices.Contains(e.Can, "deny") {
		return map[string]string{"deny": "请在同一工作目录用本机队列重跑这条命令：\n" + cmd}, nil
	}
	return nil, nil
}
