package main

import (
	"encoding/json/jsontext"
	"regexp"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var repoName = regexp.MustCompile(`^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$`)

func plan(git *kit.Git, opts options) (binding, error) {
	owner, name, _ := strings.Cut(opts.repo, "/")
	if !repoName.MatchString(opts.repo) || owner == "." || owner == ".." || name == "." || name == ".." {
		return binding{}, kit.Errorf("usage", "需要 OWNER/REPO 形式的 GitHub 仓库名")
	}
	_, code, err := kit.GitOutput(git.CommonDir, "核对远端名称", nil, "check-ref-format", "refs/remotes/"+opts.remote+"/main")
	if code > 0 || strings.HasPrefix(opts.remote, "-") {
		return binding{}, kit.Errorf("remote", "请提供有效的 Git 远端名称")
	}
	if err != nil {
		return binding{}, err
	}
	branch, err := git.Config("aigit.main")
	if err != nil {
		return binding{}, err
	}
	if branch == nil {
		data, err := git.Run(nil, "symbolic-ref", "--short", "HEAD")
		if err != nil {
			return binding{}, err
		}
		name := strings.TrimSpace(string(data))
		branch = &name
	}
	for _, check := range opts.checks {
		if strings.TrimSpace(check) == "" {
			return binding{}, kit.Errorf("usage", "检查名不能为空")
		}
	}
	slices.Sort(opts.checks)
	check, err := git.Config(checkKey)
	if err != nil {
		return binding{}, err
	}
	if check != nil && *check != "off" && *check != provider {
		return binding{}, kit.Errorf("config", "请先核对已登记的推前检查 %s", *check)
	}
	return binding{Repo: opts.repo, Remote: opts.remote, Branch: *branch, Checks: slices.Compact(opts.checks), AppID: opts.appID}, nil
}

type repository struct {
	Private     *bool `json:"private"`
	Permissions *struct {
		Push  *bool `json:"push"`
		Admin *bool `json:"admin"`
	} `json:"permissions"`
}

func ensureRepository(opts options, login string) (bool, error) {
	var repo repository
	exists, err := one("GET", "repos/"+opts.repo, nil, &repo)
	if err != nil {
		return false, err
	}
	if !exists {
		if !opts.create {
			return false, kit.Errorf("github", "GitHub 返回 404，请核对权限。需要创建新私有仓库时指定 --create")
		}
		if opts.dryRun {
			return true, nil
		}
		owner, name, _ := strings.Cut(opts.repo, "/")
		path := "orgs/" + owner + "/repos"
		if strings.EqualFold(owner, login) {
			path = "user/repos"
		}
		_, err = one("POST", path, object{"name": name, "private": true}, &repo)
		if err != nil {
			return false, err
		}
	}
	if !kit.Says(repo.Private) || repo.Permissions == nil || !kit.Says(repo.Permissions.Push) {
		return false, kit.Errorf("permission", "账号 %s 需要能推送的私有仓库 %s", login, opts.repo)
	}
	if opts.protect && !kit.Says(repo.Permissions.Admin) {
		return false, kit.Errorf("permission", "--protect 需要仓库管理权限，请让管理员登记规则集")
	}
	return !exists, nil
}

func configure(git *kit.Git, opts options) (object, string, error) {
	cfg, err := plan(git, opts)
	if err != nil {
		return nil, "", err
	}
	remote, err := git.Config("remote." + cfg.Remote + ".url")
	if err != nil {
		return nil, "", err
	}
	if remote != nil {
		if err = cfg.verifyRemote(git); err != nil {
			return nil, "", err
		}
	}
	var user struct {
		Login *string `json:"login"`
	}
	if err = get("user", &user); err != nil {
		return nil, "", err
	}
	if user.Login == nil {
		return nil, "", kit.Errorf("github", "无法读取当前 gh 身份")
	}
	login := *user.Login
	create, err := ensureRepository(opts, login)
	if err != nil {
		return nil, "", err
	}
	protect := opts.protect && create && opts.dryRun
	if opts.protect && !protect {
		protect, err = ensureRules(cfg, opts.dryRun)
		if err != nil {
			return nil, "", err
		}
	}
	mainOnly := !opts.drafts && len(cfg.Checks) == 0
	flag, mode := "--no-drafts", "共享现状单与已登记的结论，草稿已停用"
	if mainOnly {
		flag, mode = "--main-only", "仅共用主干"
	} else if opts.drafts {
		flag, mode = "--drafts", "共享现状单和未落地版本"
	}
	args := []string{"multi", "install", cfg.Remote, "--json", flag}
	when := "将"
	changed := false
	var sync jsontext.Value
	if !opts.dryRun {
		when = "已"
		configChanged, err := cfg.save(git, remote == nil)
		if err != nil {
			return nil, "", err
		}
		var syncChanged bool
		sync, syncChanged, err = startMulti(git, args)
		if err != nil {
			return nil, "", err
		}
		changed = protect || create || configChanged || syncChanged
	}
	text := when + "以 " + login + " 接入私有仓库 " + cfg.Repo + " 的 " + cfg.Branch + "，" + mode
	if create {
		text += "，新建私有仓库"
	}
	if protect {
		text += "，新建主干规则集"
	}
	if len(cfg.Checks) > 0 {
		text += "，通过 aigit-check/<机器号> 等待 " + strings.Join(cfg.Checks, "、")
	}
	return object{"ok": true, "dry_run": opts.dryRun, "changed": changed, "login": login,
		"repository": cfg.Repo, "create": create, "create_ruleset": protect, "add_remote": remote == nil,
		"branch": cfg.Branch, "main_only": mainOnly, "checks": cfg.Checks, "actions": [][]string{args}, "sync": sync}, text, nil
}

// 多机回答的其他字段原样交给调用方，避免把其中的整数转成浮点数。
func multiReply(dir string, args ...string) (jsontext.Value, bool, bool, error) {
	data, code, err := kit.AigitOutput(dir, args...)
	if err != nil {
		return nil, false, false, err
	}
	var reply struct {
		OK      *bool `json:"ok"`
		Changed *bool `json:"changed"`
	}
	if err = kit.Decode(data, &reply); err != nil {
		return nil, false, false, err
	}
	raw := jsontext.Value(data)
	if err = raw.Compact(); err != nil {
		return nil, false, false, kit.Errorf("json", "%v", err)
	}
	return raw, code == 0 && kit.Says(reply.OK), kit.Says(reply.Changed), nil
}

func startMulti(git *kit.Git, args []string) (jsontext.Value, bool, error) {
	main, err := git.Commit("refs/aigit/main")
	if err != nil {
		return nil, false, err
	}
	if main == "" {
		reply, ok, _, err := multiReply(git.CommonDir, "init", "--json")
		if err != nil {
			return nil, false, kit.Errorf("init", "初始化本机中心失败，请核对 aigit init")
		}
		if !ok {
			return nil, false, kit.Errorf("init", "%s", reply)
		}
	}
	reply, ok, changed, err := multiReply(git.CommonDir, args...)
	if err != nil {
		return nil, false, kit.Errorf("multi", "无法运行 aigit multi install")
	}
	if !ok {
		return nil, false, kit.Errorf("multi", "接入多机时停止，核对后可重跑。%s", reply)
	}
	return reply, changed, nil
}
