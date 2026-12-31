// aigit-server 管理自托管 Git 远端上的主干检查和推送身份。
package main

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

type options struct {
	machine, name, email, branch string
	identity, remove, dry        bool
	checks                       []string
}

func main() {
	app := kit.Start("aigit-server", "aigit server <命令>", "管理自托管 Git 远端上的主干检查和推送身份")
	defer app.Recover()
	var opt options
	first := kit.FirstCommand()
	if first == "help" {
		first = kit.HelpCommand()
	}
	flags := app.Flags
	app.StreamCommand = first == "pre-receive" || first == "serve"
	app.UsageTail = "[OPTIONS] <REPOSITORY>"
	switch first {
	case "setup":
		flags.StringVar(&opt.branch, "main", "main", "主干分支 `MAIN`")
		flags.BoolVar(&opt.identity, "identity", false, "启用传输层身份核对")
		flags.StringArrayVar(&opt.checks, "check", nil, "主干检查程序 `CHECK`，可重复")
		flags.BoolVarP(&opt.dry, "dry-run", "n", false, "预览")
		flags.BoolVar(&opt.remove, "remove", false, "撤掉托管的钩子，保留仓库和提交")
	case "serve":
		flags.StringVar(&opt.machine, "machine", "", "机器号 `MACHINE`")
		flags.StringVar(&opt.name, "name", "", "姓名 `NAME`")
		flags.StringVar(&opt.email, "email", "", "邮箱 `EMAIL`")
		app.UsageTail = "[OPTIONS] --machine <MACHINE> --name <NAME> --email <EMAIL> <REPOSITORY>"
	case "pre-receive":
		app.UsageTail = "[OPTIONS] <POLICY>"
	}
	cmd, args := app.RequireCommand(map[string]string{
		"setup":       "创建或接入裸仓库，安装 pre-receive。重跑时按本次参数更新",
		"serve":       "作为 SSH 强制命令运行，机器号、姓名和邮箱由服务器上的密钥登记指定",
		"pre-receive": "检查推送",
	}, []string{"setup", "serve", "pre-receive"}, "pre-receive")
	if opt.remove && (opt.identity || len(opt.checks) > 0) {
		key, other := "--identity", "--remove"
		if !opt.identity {
			key = "--check <CHECK>"
		}
		for _, arg := range os.Args[1:] {
			if arg == "--remove" {
				key, other = other, key
				break
			}
			if arg == "--identity" || arg == "--check" || strings.HasPrefix(arg, "--check=") {
				break
			}
		}
		app.UsageError("the argument '"+key+"' cannot be used with '"+other+"'", app.Name+" setup "+key+app.OptionsUsed(cmd)+" <REPOSITORY>")
	}
	var missing, usage []string
	if cmd == "serve" {
		for _, key := range []string{"machine", "name", "email"} {
			option := "--" + key + " <" + strings.ToUpper(key) + ">"
			usage = append(usage, option)
			if !flags.Changed(key) {
				missing = append(missing, option)
			}
		}
	}
	label := "<REPOSITORY>"
	if cmd == "pre-receive" {
		label = "<POLICY>"
	}
	if len(args) == 0 {
		missing = append(missing, label)
	}
	usage = append(usage, strings.TrimSpace(app.OptionsUsed(cmd)+" "+label))
	app.Required(cmd, missing, usage)
	if len(args) > 1 {
		app.Unexpected(cmd, args[1], label)
	}
	if err := opt.run(app, cmd, args[0]); err != nil {
		if cmd == "pre-receive" {
			e := kit.AsError(err)
			kit.Log(kit.LevelError, e.Code, e.Message)
			line, _ := json.Marshal(map[string]any{"protocol": 1, "error": e.Code, "message": e.Message}, json.Deterministic(true))
			_, _ = fmt.Fprintf(os.Stderr, "AIGIT-REJECT %s\n", line)
			os.Exit(1)
		}
		app.Fail(err)
	}
}

func from(start, path string) string {
	if filepath.IsAbs(path) {
		return path
	}
	// 与 Rust 的 Path::join 一致，保留 ./ 和 ..，同一路径重跑生成相同的钩子。
	if start == "" || os.IsPathSeparator(start[len(start)-1]) {
		return start + path
	}
	return start + string(filepath.Separator) + path
}

func (o options) run(app *kit.App, cmd, arg string) error {
	start, err := app.Dir()
	if err != nil {
		return err
	}
	if cmd == "pre-receive" {
		kit.LogBare(start)
		var p policy
		if err = kit.Decode([]byte(arg), &p); err != nil {
			return err
		}
		return check(p, os.Stdin)
	}
	repo := from(start, arg)
	if cmd == "serve" {
		kit.LogBare(repo)
		return o.serve(repo)
	}
	p := policy{Protocol: 1, Branch: o.branch, Identity: o.identity}
	for _, path := range o.checks {
		p.Checks = append(p.Checks, from(start, path))
	}
	answer, err := configure(repo, p, o.dry, o.remove)
	if err != nil {
		return err
	}
	act, step := "已", "登记主干检查"
	if o.dry {
		act = "将"
	}
	if o.remove {
		step = "撤掉接收钩子"
	}
	app.Say(answer, fmt.Sprintf("aigit-server：%s%s，仓库 %s，主干 %s", act, step, arg, o.branch))
	return nil
}

// 客户端只选择服务。仓库、机器和作者取自服务器的密钥登记。
func (o options) serve(repo string) error {
	original := os.Getenv("SSH_ORIGINAL_COMMAND")
	if strings.HasPrefix(original, "aigit-multi wait ") {
		return multi.Serve(repo, os.Stdin, os.Stdout)
	}
	fields := strings.FieldsFunc(original, func(r rune) bool { return r == ' ' || r == '\t' || r == '\n' || r == '\r' || r == '\f' })
	if len(fields) == 0 || fields[0] != "git-receive-pack" && fields[0] != "git-upload-pack" {
		return kit.Errorf("usage", "此密钥只用于指定仓库的 Git 传输和变化通知")
	}
	cmd := exec.Command("git", strings.TrimPrefix(fields[0], "git-"), repo)
	cmd.Env = append(os.Environ(), "AIGIT_PUSH_MACHINE="+o.machine, "AIGIT_PUSH_NAME="+o.name, "AIGIT_PUSH_EMAIL="+o.email)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	err := cmd.Run()
	if exit, ok := errors.AsType[*exec.ExitError](err); ok {
		return kit.Errorf("transport", "Git 传输结束，退出状态 %v", exit)
	}
	return kit.SystemError(err)
}
