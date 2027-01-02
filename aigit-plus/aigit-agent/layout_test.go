package main

import (
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/serve"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
)

// 事件不认识任何宿主，适配器只依赖事件和宿主接口，不知道底座怎样用它们。
func TestWhoDependsOnWhom(t *testing.T) {
	const own = "github.com/hrhgit/aigit/aigit-plus/aigit-agent/"
	packages := map[string][]string{
		"event": {}, "match": {"event"}, "host": {"event"}, "store": {"event"}, "wire": {},
		"session": {"event", "host"}, "crash": {"wire"}, "message": {"event", "match", "store"}, "hook": {"wire"},
		// 脚本进程碰不到底座的任何状态，要什么都经 pipe 说。
		"pipe": {}, "command": {}, "script": {"match", "pipe", "command"}, "ask": {"event", "match", "message", "pipe", "store"},
	}
	for name := range serve.Hosts {
		packages[name] = []string{"event", "host"}
	}
	for pkg, allowed := range packages {
		out, err := exec.Command("go", "list", "-f", `{{join .Imports "\n"}}`, "./"+pkg).Output()
		if err != nil {
			t.Fatal(err)
		}
		for _, imported := range strings.Fields(string(out)) {
			if name, ours := strings.CutPrefix(imported, own); ours && !slices.Contains(allowed, name) {
				t.Errorf("%s 不该依赖 %s", pkg, name)
			}
		}
	}
	// hook 程序要小，不能带上共用库。
	out, err := exec.Command("go", "list", "-deps", "./hook").Output()
	if err != nil || slices.Contains(strings.Fields(string(out)), "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit") {
		t.Errorf("hook 程序带上了共用库：%v", err)
	}
	// 脚本引擎又大又慢起，底座和命令行不带它。
	out, err = exec.Command("go", "list", "-deps", ".").Output()
	if err != nil || strings.Contains(string(out), "goja") {
		t.Errorf("主程序带上了脚本引擎：%v", err)
	}
	for host := range serve.Hosts {
		if _, ok := wire.Env[host]; !ok {
			t.Errorf("hook 程序不认识宿主 %s", host)
		}
	}
}

// 底座不认识任何插件。
func TestNamesNoPlugin(t *testing.T) {
	names, err := filepath.Glob("../../aigit-p*/aigit-*")
	if err != nil {
		t.Fatal(err)
	}
	sources, err := filepath.Glob("*/*.go")
	if err != nil {
		t.Fatal(err)
	}
	for _, source := range append(sources, "main.go", "client.go") {
		data, err := os.ReadFile(source)
		if err != nil {
			t.Fatal(err)
		}
		for _, dir := range names {
			name := filepath.Base(dir)
			if strings.HasPrefix(name, "aigit-agent") || strings.HasSuffix(name, "-kit") || strings.HasSuffix(source, "_test.go") {
				continue
			}
			if strings.Contains(string(data), name) {
				t.Errorf("%s 里写了插件 %s", source, name)
			}
		}
	}
}

// 每个操作恰好有一种做法，参数不重名。格式说明写得出来，而且包含全部事件。
func TestOperationsAndSchema(t *testing.T) {
	for _, op := range serve.Ops {
		if (op.Run == nil) == (op.Local == nil) || op.About == "" {
			t.Errorf("操作 %s 没登记全", op.Name)
		}
		seen := map[string]bool{}
		for _, p := range op.Params {
			if seen[p.Name] || p.About == "" {
				t.Errorf("操作 %s 的参数 %s 重名或没说明", op.Name, p.Name)
			}
			seen[p.Name] = true
		}
	}
	data, err := event.Schema()
	if err != nil {
		t.Fatal(err)
	}
	var schema struct {
		Data map[string]any `json:"data"`
	}
	if err := json.Unmarshal(data, &schema); err != nil || len(schema.Data) != len(event.All) {
		t.Fatalf("格式说明里有 %d 种事件：%v", len(schema.Data), err)
	}
}
