package main

import (
	"errors"
	"io"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type request struct {
	Protocol  uint32 `json:"protocol"`
	Op        string `json:"op"`
	Commit    string `json:"commit"`
	Branch    string `json:"branch"`
	Remote    string `json:"remote"`
	Published bool   `json:"published"`
}

func facts(git *kit.Git, input io.Reader) (object, error) {
	data, err := io.ReadAll(input)
	if err != nil {
		return nil, kit.Errorf("json", "%v", err)
	}
	var req request
	if err = kit.Decode(data, &req); err != nil {
		if missing, ok := errors.AsType[*kit.MissingField](err); ok {
			// 原协议把缺项的位置记在对象右括号上，列号按字节计算。
			body := strings.TrimRight(string(data), " \t\r\n")
			return nil, kit.Errorf("json", "missing field `%s` at line %d column %d", missing.Field, strings.Count(body, "\n")+1, len(body)-strings.LastIndexByte(body, '\n')-1)
		}
		return nil, err
	}
	if req.Protocol != 1 || req.Op != "check" {
		return nil, kit.Errorf("protocol", "需要 multi-facts v1 check")
	}
	cfg, err := load(git)
	if err != nil {
		return nil, err
	}
	if cfg.Remote != req.Remote || cfg.Branch != req.Branch || len(cfg.Checks) == 0 {
		return nil, kit.Errorf("config", "当前远端、主分支或检查列表与 GitHub 登记不符，请重新执行 aigit github setup")
	}
	if err = cfg.verifyRemote(git); err != nil {
		return nil, err
	}
	result := object{"commit": req.Commit, "decision": "publish", "detail": "等待 GitHub 创建检查"}
	if req.Published {
		result, err = inspect(cfg, req.Commit)
		if err != nil {
			return nil, err
		}
	}
	return object{"ok": true, "protocol": 1, "op": "check", "result": result}, nil
}

func currentTarget(git *kit.Git, cfg binding) (string, error) {
	if len(cfg.Checks) > 0 {
		var state struct {
			Check *struct {
				Provider string  `json:"provider"`
				Remote   string  `json:"remote"`
				Decision string  `json:"decision"`
				Commit   *string `json:"commit"`
			} `json:"check"`
		}
		if err := kit.Aigit(git.CommonDir, &state, "multi", "status", "--json"); err != nil {
			return "", err
		}
		c := state.Check
		if c != nil && c.Provider == "github" && c.Remote == cfg.Remote && (c.Decision == "pending" || c.Decision == "failed") && c.Commit != nil {
			return *c.Commit, nil
		}
	}
	main, err := git.Commit("refs/aigit/main")
	if err == nil && main == "" {
		return "", kit.Errorf("no_main", "本机中心还没有主干")
	}
	return main, err
}

func status(git *kit.Git, target *string) (object, string, error) {
	cfg, err := load(git)
	if err != nil {
		return nil, "", err
	}
	if err = cfg.verifyRemote(git); err != nil {
		return nil, "", err
	}
	var commit string
	if target != nil {
		commit = *target
	} else {
		commit, err = currentTarget(git, cfg)
		if err != nil {
			return nil, "", err
		}
	}
	var result any
	detail := "未登记必需检查"
	if len(cfg.Checks) > 0 {
		checked, err := inspect(cfg, commit)
		if err != nil {
			return nil, "", err
		}
		result = checked
		detail = checked["detail"].(string)
	}
	return object{"ok": true, "repository": cfg.Repo, "branch": cfg.Branch, "commit": commit, "result": result}, "GitHub " + cfg.Repo + "  " + commit + "  " + detail, nil
}

type checkRun struct {
	ID   *uint64 `json:"id"`
	Name *string `json:"name"`
	Head *string `json:"head_sha"`
	App  *struct {
		ID *uint64 `json:"id"`
	} `json:"app"`
	URL        *string `json:"html_url"`
	Status     *string `json:"status"`
	Conclusion *string `json:"conclusion"`
}

func (run checkRun) appID() *uint64 {
	if run.App == nil {
		return nil
	}
	return run.App.ID
}

func inspect(cfg binding, commit string) (object, error) {
	if !kit.ValidOID(commit) {
		return nil, kit.Errorf("usage", "需要完整提交号")
	}
	path := "repos/" + cfg.Repo + "/commits/" + commit + "/check-runs?per_page=100&filter=all"
	var all []struct {
		Runs []checkRun `json:"check_runs"`
	}
	if err := pages(path, &all); err != nil {
		return nil, err
	}
	latest := map[string]checkRun{}
	for _, page := range all {
		for _, run := range page.Runs {
			if run.Head == nil || *run.Head != commit || run.Name == nil || run.ID == nil {
				continue
			}
			if cfg.AppID != nil && (run.appID() == nil || *run.appID() != *cfg.AppID) {
				continue
			}
			old := latest[*run.Name]
			if old.ID == nil || *old.ID < *run.ID {
				latest[*run.Name] = run
			}
		}
	}
	var pending, failed []string
	results := make([]object, 0, len(cfg.Checks))
	for _, name := range cfg.Checks {
		run := latest[name]
		if run.Status == nil || *run.Status != "completed" {
			pending = append(pending, name)
		} else if run.Conclusion == nil || *run.Conclusion != "success" {
			failed = append(failed, name)
		}
		results = append(results, object{"name": name, "id": run.ID, "app_id": run.appID(), "url": run.URL, "status": run.Status, "conclusion": run.Conclusion})
	}
	decision, detail := "passed", "已通过 "+strings.Join(cfg.Checks, "、")
	if len(failed) > 0 {
		decision, detail = "failed", "未通过 "+strings.Join(failed, "、")
	} else if len(pending) > 0 {
		decision, detail = "pending", "等待 "+strings.Join(pending, "、")
	}
	return object{"commit": commit, "decision": decision, "detail": detail, "checks": results}, nil
}
