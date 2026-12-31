package kit

import (
	"errors"
	"fmt"
	"os"
	"runtime/debug"
	"slices"
	"strings"

	"github.com/spf13/pflag"
)

// 打包和安装时由链接器填入，见 release/README.md。平时 go build 出来的是 unknown。
var (
	Version = "unknown"
	Commit  = "unknown"
	Dirty   = "0"
)

// App 是一个插件程序：名字、命令行，以及每个插件命令都有的 -C 和 --json。
type App struct {
	// StreamCommand 的标准输出只留给传输协议，参数错误写到标准错误。
	StreamCommand   bool
	RequiredCommand bool
	StrictOptions   bool
	UsageTail       string
	Name            string
	Flags           *pflag.FlagSet
	JSON            bool
	dir             string
}

// Start 写在 main 的第一行：命令行在问版本就答完退出，否则接上日志。
// usage 是用法那一行，about 说这个命令做什么。
func Start(name, usage, about string) *App {
	args := os.Args[1:]
	if asked, asJSON := asksVersion(args); asked {
		info := versionInfo{Name: name, Version: Version, Commit: Commit, Dirty: Dirty == "1"}
		if asJSON {
			Line(info.json())
		} else {
			Line(info.text())
		}
		exitPlugin(0)
	}
	beginLog(name, args)
	app := &App{Name: name, Flags: pflag.NewFlagSet(name, pflag.ContinueOnError)}
	app.Flags.SortFlags = false
	app.Flags.StringVarP(&app.dir, "C", "C", "", "在这个`目录`里运行")
	app.Flags.BoolVar(&app.JSON, "json", false, "输出 JSON")
	app.Flags.Usage = func() { Line(about + "\n\n用法：" + usage + "\n\n选项：\n" + app.OptionsText()) }
	return app
}

// OptionsText 一行说明一个选项。pflag 自带的排版没有算中文占两格。
func (a *App) OptionsText() string {
	type option struct{ left, about string }
	var all []option
	widest := 0
	add := func(left, about string) {
		all = append(all, option{left, about})
		widest = max(widest, width(left))
	}
	a.Flags.VisitAll(func(f *pflag.Flag) {
		if f.Hidden {
			return
		}
		left := "    --" + f.Name
		if f.Shorthand == f.Name {
			left = "-" + f.Name
		} else if f.Shorthand != "" {
			left = "-" + f.Shorthand + ", --" + f.Name
		}
		value, about := pflag.UnquoteUsage(f)
		if f.NoOptDefVal == "" {
			left += " <" + value + ">"
		}
		if f.DefValue != "" && f.DefValue != "false" && f.DefValue != "[]" {
			about += "，默认 " + f.DefValue
		}
		add(left, about)
	})
	add("-h, --help", "显示这份说明")
	lines := make([]string, len(all))
	for i, o := range all {
		lines[i] = "  " + o.left + strings.Repeat(" ", widest-width(o.left)+2) + o.about
	}
	return strings.Join(lines, "\n")
}

// width 是在终端里占几格，中文占两格。
func width(text string) (cells int) {
	for _, r := range text {
		if cells++; r >= 0x2E80 {
			cells++
		}
	}
	return cells
}

// Parse 读命令行，给出位置参数。写错了就说明原因，以 2 退出。
func (a *App) Parse() []string {
	args := os.Args[1:]
	if err := a.Flags.Parse(args); err != nil {
		if errors.Is(err, pflag.ErrHelp) {
			exitPlugin(0)
		}
		a.JSON = wantsJSON(args)
		a.Misused("%v", err)
	}
	return a.Flags.Args()
}

// Misused 说命令行写错了，以 2 退出。
func (a *App) Misused(format string, args ...any) {
	if a.JSON && !a.StreamCommand {
		a.exit(&Error{Code: "usage", Message: fmt.Sprintf(format, args...)}, 2)
	}
	complain(format+"\n\n用 --help 看说明", args...)
	exitPlugin(2)
}

// Dir 是在哪个目录里运行：-C 给的，不然是当前目录。
func (a *App) Dir() (string, error) {
	if a.dir != "" {
		return a.dir, nil
	}
	return os.Getwd()
}

// Say 按 --json 打印两样里的一样。
func (a *App) Say(value any, text string) {
	if !a.JSON {
		Line(text)
		return
	}
	line, err := compact(value)
	if err != nil {
		a.Fail(err)
	}
	Line(line)
}

// Fail 说明出了什么错，以 1 退出。quiet 里的错误码是正常会遇到的情形，不记进日志。
func (a *App) Fail(err error, quiet ...string) { a.FailWith(1, err, quiet...) }

// FailWith 和 Fail 一样，另定退出码。退出码要原样转交别的命令时，用它把自己出的错分开。
func (a *App) FailWith(code int, err error, quiet ...string) {
	e := AsError(err)
	if !slices.Contains(quiet, e.Code) {
		logFailed(e)
	}
	a.exit(e, code)
}

func (a *App) exit(e *Error, code int) {
	if line, err := compact(e.json()); a.JSON && err == nil {
		Line(line)
	} else {
		complain("%s：%s", a.Name, e.Message)
	}
	exitPlugin(code)
}

// Recover 用 defer 写在 main 里：程序崩溃时先记一条日志，再照样崩溃退出。
func (a *App) Recover() {
	closeRequests()
	if cause := recover(); cause != nil {
		Log(LevelError, "panic", fmt.Sprint(cause))
		complain("%s 崩溃了：%v\n%s", a.Name, cause, debug.Stack())
		os.Exit(2)
	}
}

type versionInfo struct {
	Name    string `json:"name"`
	Version string `json:"version"`
	Commit  string `json:"commit"`
	Dirty   bool   `json:"dirty"`
}

func (v versionInfo) text() string {
	dirty := ""
	if v.Dirty {
		dirty = ", dirty"
	}
	return fmt.Sprintf("%s %s (%s%s)", v.Name, v.Version, v.Commit, dirty)
}

func (v versionInfo) json() string {
	line, _ := compact(map[string]any{
		"ok": true, "name": v.Name, "version": v.Version, "commit": v.Commit, "dirty": v.Dirty,
	})
	return line
}

// asksVersion 看命令行是不是只有 --version 或 -V，可带 --json 和 -C。
func asksVersion(args []string) (asked, asJSON bool) {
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

// wantsJSON 在命令行读不通时看有没有要 JSON。跳过 -C 的目录，遇到 -- 停下。
func wantsJSON(args []string) bool {
	for i := 0; i < len(args) && args[i] != "--"; i++ {
		switch args[i] {
		case "-C":
			i++
		case "--json":
			return true
		}
	}
	return false
}
