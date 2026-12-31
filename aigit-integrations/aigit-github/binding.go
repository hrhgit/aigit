package main

import (
	"encoding/json/v2"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 字段顺序也是本地配置的格式，重跑 setup 按原文判断有无变化。
type binding struct {
	Repo   string   `json:"repo"`
	Remote string   `json:"remote"`
	Branch string   `json:"branch"`
	Checks []string `json:"checks"`
	AppID  *uint64  `json:"app_id"`
}

func local(git *kit.Git, key string) (string, error) {
	values, err := git.ConfigAll(key, true)
	if len(values) == 0 {
		return "", err
	}
	return values[len(values)-1], nil
}

func load(git *kit.Git) (binding, error) {
	var cfg binding
	raw, err := local(git, bindingKey)
	if err != nil {
		return cfg, err
	}
	if raw == "" {
		return cfg, kit.Errorf("config", "请先运行 aigit github setup")
	}
	err = kit.Decode([]byte(raw), &cfg)
	return cfg, err
}

func (cfg binding) verifyRemote(git *kit.Git) error {
	urls, err := git.ConfigAll("remote."+cfg.Remote+".url", false)
	if err != nil {
		return err
	}
	if len(urls) == 0 {
		return kit.Errorf("remote", "尚未配置 GitHub 远端")
	}
	push, err := git.ConfigAll("remote."+cfg.Remote+".pushurl", false)
	if err != nil {
		return err
	}
	for _, url := range append(urls, push...) {
		address := strings.TrimRight(url, "/")
		for strings.HasSuffix(address, ".git") {
			address = strings.TrimSuffix(address, ".git")
		}
		if !sameRepo(address, cfg.Repo) {
			return kit.Errorf("remote", "请核对远端 %s 的取送地址，应指向 github.com/%s", cfg.Remote, cfg.Repo)
		}
	}
	return nil
}

func sameRepo(address, repo string) bool {
	for _, prefix := range []string{"https://github.com/", "git@github.com:", "ssh://git@github.com/"} {
		if path, ok := strings.CutPrefix(address, prefix); ok && strings.EqualFold(path, repo) {
			return true
		}
	}
	return false
}

func (cfg binding) save(git *kit.Git, addRemote bool) (bool, error) {
	if addRemote {
		if _, err := git.Run(nil, "remote", "add", cfg.Remote, "https://github.com/"+cfg.Repo+".git"); err != nil {
			return false, err
		}
	}
	raw, err := json.Marshal(cfg)
	if err != nil {
		return false, kit.Errorf("json", "%v", err)
	}
	check := ""
	if len(cfg.Checks) > 0 {
		check = provider
	}
	changed := addRemote
	for _, item := range []struct{ key, value string }{{bindingKey, string(raw)}, {checkKey, check}} {
		old, err := local(git, item.key)
		if err != nil {
			return false, err
		}
		if old == item.value {
			continue
		}
		if item.value == "" {
			_, err = git.UnsetLocalConfig(item.key)
		} else {
			err = git.SetConfig(item.key, item.value)
		}
		if err != nil {
			return false, err
		}
		changed = true
	}
	return changed, nil
}
