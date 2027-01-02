package dsh

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
)

// 转接模块真的开口子收话：口令不对、会话不在、正忙都拒绝，闲着才开一轮。
func TestBridgeTakesMessages(t *testing.T) {
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("没有 node")
	}
	module, err := filepath.Abs("../hosts/dsh/lib/index.js")
	if err != nil {
		t.Fatal(err)
	}
	// 假的 aigit-agent-hook 把转来的内容写到一个文件，从里面读端口和口令。
	dir := t.TempDir()
	got := filepath.Join(dir, "got")
	if err := os.WriteFile(filepath.Join(dir, "aigit-agent-hook"), []byte("#!/bin/sh\ncat > "+got+".new && mv "+got+".new "+got+"\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	script := `
import { apply } from 'file://` + filepath.ToSlash(module) + `'
const on = {}
const session = { id: 's1', header: { cwd: '/' } }
const agent = { session, status: 'idle', followup: m => { console.log('took ' + m.content[0].text); agent.status = 'running' } }
apply({ on: (name, f) => { on[name] = f }, get: name => name === 'agents' ? new Map([['s1', agent]]) : undefined })
setTimeout(() => { on['agent/created']({ agent, source: 'startup' }); console.log('ready') }, 100)
setTimeout(() => process.exit(), 20000)
`
	cmd := exec.Command(node, "--input-type=module", "-e", script)
	cmd.Env = append(os.Environ(), "PATH="+dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	cmd.Stderr = os.Stderr
	out, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = cmd.Process.Kill(); _ = cmd.Wait() }()
	line := make([]byte, 100)
	if n, err := out.Read(line); err != nil || strings.TrimSpace(string(line[:n])) != "ready" {
		t.Fatalf("没起来：%s %v", line[:n], err)
	}
	raw, err := os.ReadFile(got)
	if err != nil {
		t.Fatal(err)
	}
	r, err := Host{}.Read(raw, nil)
	if err != nil || r.Address["port"] == "" {
		t.Fatalf("没报端口：%s %v", raw, err)
	}
	wake := func(session, token string) host.Receipt {
		a := host.Address{"port": r.Address["port"], "token": token}
		return Host{}.Wake(context.Background(), host.Target{Session: session, Address: a}, "醒醒")
	}
	if got := wake("s1", "wrong"); got.Got != host.Refused {
		t.Errorf("口令不对应当拒绝：%+v", got)
	}
	if got := wake("s2", r.Address["token"]); got.Got != host.Refused {
		t.Errorf("会话不在应当拒绝：%+v", got)
	}
	if got := wake("s1", r.Address["token"]); got.Got != host.Took {
		t.Errorf("应当收下：%+v", got)
	}
	if n, _ := out.Read(line); strings.TrimSpace(string(line[:n])) != "took 醒醒" {
		t.Errorf("收到的是 %s", line[:n])
	}
	if got := wake("s1", r.Address["token"]); got.Got != host.Refused {
		t.Errorf("正忙应当拒绝：%+v", got)
	}
}
