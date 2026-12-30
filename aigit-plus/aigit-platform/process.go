package main

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strings"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type process struct {
	PID   uint32   `json:"pid"`
	PPID  uint32   `json:"ppid"`
	Start int64    `json:"start_time"`
	Exe   *string  `json:"exe"`
	Cwd   *string  `json:"cwd"`
	Files []string `json:"open_files"`
}

type processTable struct {
	Procs   []process `json:"procs"`
	Skipped int       `json:"skipped"`
}

func (t processTable) contains(pid uint32) bool {
	return slices.ContainsFunc(t.Procs, func(p process) bool { return p.PID == pid })
}

var (
	unsupported = kit.Errorf("unsupported", "当前平台尚未实现进程占用检查")
	denied      = kit.Errorf("permission_denied", "系统拒绝读取进程信息，请检查当前运行环境的权限")
	partial     = kit.Errorf("partial", "当前账号的进程信息读取不完整")
	unavailable = kit.Errorf("unavailable", "当前无法读取进程信息")
)

func processError(err error) error {
	if err == nil || err == unsupported {
		return err
	}
	if errors.Is(err, os.ErrPermission) {
		return denied
	}
	return unavailable
}

func currentTable() (processTable, error) {
	table, err := snapshot(uint32(os.Geteuid()))
	if err != nil {
		return table, processError(err)
	}
	if !table.contains(uint32(os.Getpid())) {
		return table, unavailable
	}
	return table, nil
}

func processReport(full bool) (map[string]any, string) {
	result := map[string]any{"checked": full, "state": "ready", "visible": nil, "skipped": nil}
	var err error
	if full {
		var table processTable
		table, err = currentTable()
		if err == nil {
			result["visible"], result["skipped"] = len(table.Procs), table.Skipped
			result["state"] = "available"
			if table.Skipped != 0 {
				result["state"] = "partial"
			}
			return result, fmt.Sprintf("读取到 %d 个进程，%d 个进程的信息不完整", len(table.Procs), table.Skipped)
		}
	} else {
		err = processError(probe())
	}
	if err != nil {
		result["state"] = kit.AsError(err).Code
		return result, err.Error()
	}
	return result, "进程检查可用，运行 aigit platform check 可查看实际统计"
}

func fullTable(dir string, uid uint32, caller *uint32, prompt, elevated bool) (processTable, error) {
	if elevated {
		if caller == nil {
			return processTable{}, kit.Errorf("usage", "提权进程快照必须指定发起清理的进程")
		}
		if runtime.GOOS != "windows" && os.Geteuid() != 0 {
			return processTable{}, kit.Errorf("permission_denied", "进程快照辅助程序必须以管理员权限运行")
		}
		if runtime.GOOS != "darwin" {
			return processTable{}, unsupported
		}
		table, err := snapshot(uid)
		if err != nil {
			return table, processError(err)
		}
		if !table.contains(*caller) {
			return table, kit.Errorf("unavailable", "系统未返回发起清理进程的信息，未执行即时清理")
		}
		if table.Skipped > 0 {
			return table, kit.Errorf("permission_denied", "管理员权限仍无法读取完整的当前账号进程信息")
		}
		return table, nil
	}
	table, err := currentTable()
	if err == nil && table.Skipped > 0 {
		err = partial
	}
	if prompt && runtime.GOOS == "darwin" && (err == partial || err == denied) {
		if caller == nil {
			return table, kit.Errorf("usage", "即时清理请求必须指定发起进程")
		}
		return adminTable(dir, uid, *caller)
	}
	return table, err
}

func adminTable(dir string, uid, caller uint32) (processTable, error) {
	var table processTable
	if _, disabled := os.LookupEnv("AIGIT_PLATFORM_NO_ADMIN_PROMPT"); disabled {
		return table, kit.Errorf("permission_denied", "测试环境已关闭管理员授权窗口")
	}
	exe, err := os.Executable()
	if err != nil {
		return table, err
	}
	if !utf8.ValidString(dir) {
		return table, kit.Errorf("permission_denied", "仓库路径不是 UTF-8，无法请求系统授权")
	}
	if !utf8.ValidString(exe) {
		return table, kit.Errorf("io", "executable path is not UTF-8")
	}
	args := []string{exe, "-C", dir, "process-table", "--uid", fmt.Sprint(uid), "--caller-pid", fmt.Sprint(caller), "--elevated", "--json"}
	for i, arg := range args {
		args[i] = "'" + strings.ReplaceAll(arg, "'", "'\\''") + "'"
	}
	script := strings.NewReplacer(`\`, `\\`, `"`, `\"`).Replace(strings.Join(args, " "))
	cmd := exec.Command("/usr/bin/osascript", "-e", `do shell script "`+script+`" with administrator privileges`)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		if _, ok := errors.AsType[*exec.ExitError](err); !ok {
			return table, err
		}
		message := "管理员辅助读取未完成或系统仍拒绝读取，未执行即时清理"
		if reason := strings.TrimSpace(stderr.String()); reason != "" {
			message += "：" + reason
		}
		return table, kit.Errorf("permission_denied", "%s", message)
	}
	var answer struct {
		Table processTable `json:"process_table"`
	}
	if err := kit.Decode(out, &answer); err != nil {
		return table, kit.Errorf("process_table", "%v", err)
	}
	return answer.Table, nil
}
