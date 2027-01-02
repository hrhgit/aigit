// Package buildinfo 只处理版本查询，供无需命令行解析和日志的程序单独使用。
package buildinfo

import (
	"encoding/json/v2"
	"fmt"
	"strings"
)

// 打包和安装时由链接器填入，见 docs/release.md。平时 go build 出来的是 unknown。
var (
	Version = "unknown"
	Commit  = "unknown"
	Dirty   = "0"
)

type Info struct {
	Name    string `json:"name"`
	Version string `json:"version"`
	Commit  string `json:"commit"`
	Dirty   bool   `json:"dirty"`
}

func (v Info) String() string {
	dirty := ""
	if v.Dirty {
		dirty = ", dirty"
	}
	return fmt.Sprintf("%s %s (%s%s)", v.Name, v.Version, v.Commit, dirty)
}

func (v Info) JSON() string {
	line, _ := json.Marshal(map[string]any{
		"ok": true, "name": v.Name, "version": v.Version, "commit": v.Commit, "dirty": v.Dirty,
	}, json.Deterministic(true))
	return string(line)
}

// Asked 看命令行是不是只有 --version 或 -V，可带 --json 和 -C。
func Asked(args []string) (asked, asJSON bool) {
	for i := 0; i < len(args); i++ {
		switch arg := args[i]; {
		case arg == "--version" || arg == "-V":
			asked = true
		case arg == "--json":
			asJSON = true
		case arg == "-C":
			if i++; i == len(args) {
				return false, false
			}
		case strings.HasPrefix(arg, "-C"):
		default:
			return false, false
		}
	}
	return asked, asJSON
}

// Reply 只在查询版本时返回一行回答。
func Reply(name string, args []string) (string, bool) {
	asked, asJSON := Asked(args)
	if !asked {
		return "", false
	}
	info := Info{Name: name, Version: Version, Commit: Commit, Dirty: Dirty == "1"}
	if asJSON {
		return info.JSON(), true
	}
	return info.String(), true
}
