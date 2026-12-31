package main

import (
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/spf13/pflag"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	bindingKey = "aigit-github.binding"
	checkKey   = "aigit-multi.check"
	provider   = "v1:github"
)

type object = map[string]any

type options struct {
	repo, remote                    string
	commit                          *string
	create, protect, drafts, dryRun bool
	checks                          []string
	appID                           *uint64
}

func main() {
	app := kit.Start("aigit-github", "aigit github [选项] <命令>", "接入 GitHub 私有仓库、管理共享主干的规则和读取检查结论")
	defer app.Recover()
	cmd, opts := parse(app)
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	git, err := kit.DiscoverWorktree(dir)
	if err != nil {
		app.Fail(err)
	}
	var value object
	var text string
	switch cmd {
	case "setup":
		value, text, err = configure(git, opts)
	case "status":
		value, text, err = status(git, opts.commit)
	case "uninstall":
		value, text, err = uninstall(git, opts.dryRun)
	case "multi-facts":
		value, err = facts(git, os.Stdin)
	}
	if err != nil {
		app.Fail(err)
	}
	if cmd == "multi-facts" {
		app.JSON = true
	}
	app.Say(value, text)
}

func parse(app *kit.App) (string, options) {
	commands := map[string]string{
		"setup":       "用当前 gh 身份接入仓库，按需建库、设规则和启用检查",
		"status":      "查询指定提交的检查，默认正在送检的候选或本机主干",
		"uninstall":   "移除本机的 GitHub 检查登记，保留远端仓库与规则",
		"multi-facts": "",
	}
	cmd := kit.FirstCommand()
	if cmd == "help" {
		cmd = kit.HelpCommand()
	}
	var opts options
	var appID string
	flags := app.Flags
	app.StrictOptions = true
	app.RequiredCommand = true
	switch cmd {
	case "setup":
		app.UsageTail = "[OPTIONS] <REPO>"
		flags.StringVar(&opts.remote, "remote", "origin", "Git 远端名称`REMOTE`")
		flags.BoolVar(&opts.create, "create", false, "仓库缺失时创建私有仓库")
		flags.BoolVar(&opts.protect, "protect", false, "创建主干规则集，禁止强推和删除，要求指定检查通过")
		flags.StringArrayVar(&opts.checks, "check", nil, "必需检查的英文名或任务名，可重复。显式允许每机一个候选分支`CHECK`")
		flags.StringVar(&appID, "app-id", "", "指定检查必须来自的 GitHub App ID`APP_ID`")
		flags.BoolVar(&opts.drafts, "drafts", false, "允许共享未落地的版本和现状单")
	case "status":
		app.UsageTail = "[OPTIONS] [COMMIT]"
	}
	if cmd == "setup" || cmd == "uninstall" {
		flags.BoolVarP(&opts.dryRun, "dry-run", "n", false, "只预演")
	}
	cmd, args := app.Command(commands, "multi-facts")
	if cmd == "" {
		app.UsageError("'aigit-github' requires a subcommand but one was not provided\n  [subcommands: setup, status, uninstall, multi-facts, help]", app.Name+" [OPTIONS] <COMMAND>")
	}
	if len(args) > 0 && cmd != "setup" && cmd != "status" {
		if cmd == "multi-facts" {
			app.JSON = false
		}
		app.Unexpected(cmd, args[0], "")
	}
	if len(args) > 1 {
		app.Unexpected(cmd, args[1], strings.TrimPrefix(app.UsageTail, "[OPTIONS] "))
	}
	if cmd == "status" && len(args) > 0 {
		opts.commit = &args[0]
	}
	if cmd == "setup" && len(args) > 0 {
		opts.repo = args[0]
	}
	if cmd == "setup" {
		if flags.Changed("app-id") {
			id, err := strconv.ParseUint(strings.TrimPrefix(appID, "+"), 10, 64)
			if err != nil {
				reason := "invalid digit found in string"
				if appID == "" {
					reason = "cannot parse integer from empty string"
				}
				if err.(*strconv.NumError).Err == strconv.ErrRange {
					reason = "number too large to fit in target type"
				}
				app.UsageError(fmt.Sprintf("invalid value '%s' for '--app-id <APP_ID>': %s", appID, reason), "")
			}
			opts.appID = &id
		}
		checkRequired(app, len(args) == 0, opts.appID != nil && len(opts.checks) == 0)
	}
	return cmd, opts
}

func checkRequired(app *kit.App, missingRepo, missingCheck bool) {
	if !missingRepo && !missingCheck {
		return
	}
	var missing, usage []string
	if missingCheck {
		missing = append(missing, "--check <CHECK>")
		usage = append(usage, missing...)
	}
	if missingRepo {
		missing = append(missing, "<REPO>")
	}
	after := app.OptionsUsed("setup")
	app.Flags.Visit(func(flag *pflag.Flag) {
		name := "--" + flag.Name
		if flag.Name == "C" {
			name = "-C"
		}
		if (flag.Name == "json" || flag.Name == "C") && !strings.Contains(after, " "+name) {
			return
		}
		if flag.NoOptDefVal == "" {
			value, _ := pflag.UnquoteUsage(flag)
			name += " <" + value + ">"
		}
		usage = append(usage, name)
	})
	app.Required("setup", missing, append(usage, "<REPO>"))
}

func uninstall(git *kit.Git, dryRun bool) (object, string, error) {
	check, err := local(git, checkKey)
	if err != nil {
		return nil, "", err
	}
	binding, err := local(git, bindingKey)
	if err != nil {
		return nil, "", err
	}
	when := "将"
	changed := false
	if !dryRun {
		when = "已"
		if check == provider {
			if _, err = git.UnsetLocalConfig(checkKey); err != nil {
				return nil, "", err
			}
			changed = true
		}
		if binding != "" {
			if _, err = git.UnsetLocalConfig(bindingKey); err != nil {
				return nil, "", err
			}
			changed = true
		}
	}
	return object{"ok": true, "changed": changed, "dry_run": dryRun}, when + "撤掉本机 GitHub 检查登记，远端规则由仓库管理员管理", nil
}
