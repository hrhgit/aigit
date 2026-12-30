package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

// 用真实的打包脚本打出这个插件的包，再用 aigit plugins 装上，经 aigit logs 跑起来。
func TestThePackageInstallsAndRuns(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("打包脚本在 Linux 和 macOS 上跑")
	}
	t.Parallel()
	r := kittest.New(t)
	r.Aigit("init")
	out := filepath.Join(r.Root, "out")
	pack := exec.Command("bash", "release/package.sh", "--plugin", "logs", "--out", out)
	pack.Dir = kittest.Workspace(t)
	if said, err := pack.CombinedOutput(); err != nil {
		t.Fatalf("打包失败：%v\n%s", err, said)
	}
	archives, _ := filepath.Glob(filepath.Join(out, "aigit-logs-*.tar.gz"))
	if len(archives) != 1 {
		t.Fatalf("应当只有一个包：%q", archives)
	}
	r.Aigit("plugins", "install", "logs", "--from", archives[0])
	installed := filepath.Join(r.Root, ".local/aigit/bin", "aigit-logs")
	if _, err := os.Stat(installed); err != nil {
		t.Fatal(err)
	}
	version := r.Run(r.Dir, installed, "--version", "--json")
	if !strings.Contains(filepath.Base(archives[0]), version.JSON["version"].(string)) ||
		version.JSON["name"] != "aigit-logs" || version.JSON["commit"] == "unknown" {
		t.Errorf("打包时没有填好版本：%v", version.JSON)
	}
	expect(t, ask(r))
}

// aigit plugins dev 从源码编好 Go 程序并装上，版本和提交都填好。
func TestTheSourceInstallBuildsTheGoProgram(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("装好的入口在 Windows 上不是符号链接，另有测试")
	}
	t.Parallel()
	r := kittest.New(t)
	home, err := os.UserHomeDir()
	if err != nil {
		t.Fatal(err)
	}
	// HOME 换成临时的，工具链和下载好的依赖仍用本机的。
	env := append(os.Environ(), "HOME="+r.Root)
	for name, usual := range map[string]string{"CARGO_HOME": ".cargo", "RUSTUP_HOME": ".rustup"} {
		if os.Getenv(name) == "" {
			env = append(env, name+"="+filepath.Join(home, usual))
		}
	}
	for _, name := range []string{"GOMODCACHE", "GOCACHE", "GOPATH"} {
		value, err := exec.Command("go", "env", name).Output()
		if err != nil {
			t.Fatal(err)
		}
		env = append(env, name+"="+strings.TrimSpace(string(value)))
	}
	dev := exec.Command(kittest.Program(t, "aigit", ""), "plugins", "dev", "logs", "--no-repos", "--json")
	dev.Dir, dev.Env = kittest.Workspace(t), env
	if said, err := dev.CombinedOutput(); err != nil {
		t.Fatalf("从源码安装失败：%v\n%s", err, said)
	}
	installed := filepath.Join(r.Root, ".local/aigit/bin", "aigit-logs")
	version := r.Run(r.Dir, installed, "--version", "--json")
	if version.JSON["name"] != "aigit-logs" || version.JSON["version"] == "unknown" || version.JSON["commit"] == "unknown" {
		t.Errorf("没有填好版本：%+v", version)
	}
}
