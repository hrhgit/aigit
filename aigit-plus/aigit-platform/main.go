package main

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func main() {
	app := kit.Start("aigit-platform", "aigit platform [status|check|same-dir <FIRST> <SECOND>]", "查看本机能力与 Git 文件设置，不修改仓库或权限")
	defer app.Recover()
	flags := app.Flags
	uid := flags.String("uid", "", "用户编号 `UID`")
	caller := flags.String("caller-pid", "", "发起进程 `CALLER_PID`")
	prompt := flags.Bool("request-permission", false, "请求管理员授权")
	elevated := flags.Bool("elevated", false, "管理员辅助程序")
	for _, name := range []string{"uid", "caller-pid", "request-permission", "elevated"} {
		flags.Lookup(name).Hidden = true
	}
	cmd, args := app.Command(map[string]string{
		"status":        "轻量检查，不遍历进程（默认）",
		"check":         "实际读取一次进程占用信息，只显示统计",
		"same-dir":      "比较两个已有目录的实际位置，不授予写入权限",
		"process-table": "内部接口：在需要时请求一次只读进程快照。",
	}, "process-table")
	if cmd != "process-table" {
		for _, name := range []string{"uid", "caller-pid", "request-permission", "elevated"} {
			if flags.Changed(name) {
				app.Unexpected(cmd, "--"+name, "")
			}
		}
	}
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
	case "process-table":
		if len(args) > 0 {
			app.Unexpected(cmd, args[0], "")
		}
		if *prompt && *elevated {
			usage := app.Name + " process-table"
			first, second := "--request-permission", "--elevated"
			for _, arg := range os.Args[1:] {
				if arg == second {
					first, second = second, first
					break
				}
				if arg == first {
					break
				}
			}
			var options []string
			for _, arg := range os.Args[1:] {
				if arg == second {
					continue
				}
				if arg == first || arg == "--json" {
					options = append(options, arg)
				}
				if arg == "--uid" {
					options = append(options, "--uid <UID>")
				}
				if arg == "--caller-pid" {
					options = append(options, "--caller-pid <CALLER_PID>")
				}
			}
			if len(options) == 0 {
				options = append(options, "[OPTIONS]")
			}
			app.UsageError("the argument '"+first+"' cannot be used with '"+second+"'", usage+" "+strings.Join(options, " "))
		}
		account := uint32(os.Geteuid())
		if flags.Changed("uid") {
			account = number(app, "uid", "UID", *uid)
		}
		var pid *uint32
		if flags.Changed("caller-pid") {
			v := number(app, "caller-pid", "CALLER_PID", *caller)
			pid = &v
		}
		var table processTable
		table, err = fullTable(dir, account, pid, *prompt, *elevated)
		if err == nil {
			app.Say(map[string]any{"ok": true, "process_table": table}, fmt.Sprintf("已读取 %d 个进程", len(table.Procs)))
		}
	default:
		if len(args) > 0 {
			app.Unexpected(cmd, args[0], "")
		}
		err = report(app, dir, cmd == "check")
	}
	if err != nil {
		app.Fail(err)
	}
}

func number(app *kit.App, flag, name, value string) uint32 {
	n, err := strconv.ParseUint(strings.TrimPrefix(value, "+"), 10, 32)
	if err != nil {
		reason := "invalid digit found in string"
		if value == "" {
			reason = "cannot parse integer from empty string"
		}
		if n > 0 {
			reason = "number too large to fit in target type"
		}
		app.UsageError(fmt.Sprintf("invalid value '%s' for '--%s <%s>': %s", value, flag, name, reason), "")
	}
	return uint32(n)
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

func report(app *kit.App, dir string, full bool) error {
	processes, detail := processReport(full)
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
	text := system + " " + arch + "\n" + detail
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
	app.Say(map[string]any{"ok": true, "os": system, "arch": arch, "wsl": isWSL(), "processes": processes, "git": values}, text)
	return nil
}
