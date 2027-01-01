package main

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func main() {
	app := kit.Start("aigit-platform", "aigit platform [status|same-dir <FIRST> <SECOND>]", "查看本机系统与 Git 文件设置，不修改仓库")
	defer app.Recover()
	cmd, args := app.Command(map[string]string{
		"status":   "查看系统和 Git 文件设置（默认）",
		"same-dir": "比较两个已有目录的实际位置，不授予写入权限",
	})
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	switch cmd {
	case "same-dir":
		if len(args) < 2 {
			missing := []string{"<FIRST>", "<SECOND>"}
			app.UsageError("the following required arguments were not provided:\n  "+strings.Join(missing[len(args):], "\n  "), app.Name+" same-dir"+app.OptionsUsed(cmd)+" <FIRST> <SECOND>")
		}
		if len(args) > 2 {
			app.Unexpected(cmd, args[2], "<FIRST> <SECOND>")
		}
		err = sameDir(app, dir, args)
	default:
		if len(args) > 0 {
			app.Unexpected(cmd, args[0], "")
		}
		err = report(app, dir)
	}
	if err != nil {
		app.Fail(err)
	}
}

func sameDir(app *kit.App, dir string, paths []string) error {
	var info [2]os.FileInfo
	for i, path := range paths {
		if !filepath.IsAbs(path) {
			path = dir + string(filepath.Separator) + path
		}
		stat, err := os.Stat(path)
		if err != nil {
			return kit.SystemError(err)
		}
		if !stat.IsDir() {
			return kit.Errorf("not_dir", "只能比较已有目录")
		}
		info[i] = stat
	}
	same := os.SameFile(info[0], info[1])
	text := "不同目录"
	if same {
		text = "同一目录"
	}
	app.Say(map[string]any{"ok": true, "same": same}, text)
	return nil
}

func report(app *kit.App, dir string) error {
	keys := []string{"core.filemode", "core.ignorecase", "core.precomposeunicode", "core.symlinks"}
	values := map[string]any{}
	for _, key := range keys {
		values[key] = nil
	}
	data, _, err := kit.GitOutput(dir, "读取 Git 文件设置", nil, "config", "--null", "--type=bool", "--get-regexp", `^core\.(filemode|ignorecase|precomposeunicode|symlinks)$`)
	if err != nil {
		return err
	}
	for record := range strings.SplitSeq(string(data), "\x00") {
		key, value, ok := strings.Cut(record, "\n")
		if ok {
			values[key] = value == "true"
		}
	}
	system, arch := runtime.GOOS, runtime.GOARCH
	if system == "darwin" {
		system = "macos"
	}
	if arch == "arm64" {
		arch = "aarch64"
	}
	if arch == "amd64" {
		arch = "x86_64"
	}
	if arch == "386" {
		arch = "x86"
	}
	text := system + " " + arch
	for _, key := range keys {
		setting := "未设置"
		if values[key] == true {
			setting = "开启"
		}
		if values[key] == false {
			setting = "关闭"
		}
		text += "\n" + key + "  " + setting
	}
	app.Say(map[string]any{"ok": true, "os": system, "arch": arch, "wsl": isWSL(), "git": values}, text)
	return nil
}

func isWSL() bool {
	version, err := os.ReadFile("/proc/version")
	return err == nil && strings.Contains(strings.ToLower(string(version)), "microsoft")
}
