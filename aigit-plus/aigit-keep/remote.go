package main

import (
	"net/url"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 私有库独立配置。只接受明确指定的 SSH 地址或本地裸库，
// 不从项目读取默认远端、推送规则或地址重写。
func checkRemote(g *kit.Git, remote string) error {
	invalid := kit.Errorf("remote", "请指定独立的私有 SSH 裸库或本地裸库，不能使用项目远端或 GitHub")
	if strings.Contains(strings.ToLower(remote), "github.com") || strings.ContainsAny(remote, "\n\r\t") {
		return invalid
	}
	if filepath.IsAbs(remote) {
		bare, _, err := kit.GitOutput(g.WorkTree, "核对私有裸库", nil, "--git-dir="+remote, "rev-parse", "--is-bare-repository")
		if err != nil || strings.TrimSpace(string(bare)) != "true" {
			return invalid
		}
	} else {
		address := remote
		if !strings.HasPrefix(address, "ssh://") {
			host, path, ok := strings.Cut(address, ":")
			if !ok || !strings.Contains(host, "@") || path == "" {
				return invalid
			}
			address = "ssh://" + host + "/" + path
		}
		u, err := url.Parse(address)
		if err != nil || u.Hostname() == "" || u.Path == "" || u.Scheme != "ssh" {
			return invalid
		}
	}
	project, err := g.Run(nil, "remote", "-v")
	if err != nil {
		return err
	}
	for line := range strings.SplitSeq(string(project), "\n") {
		_, value, _ := strings.Cut(line, "\t")
		target, _, _ := strings.Cut(value, " (")
		if strings.TrimSuffix(target, "/") == strings.TrimSuffix(remote, "/") {
			return invalid
		}
	}
	return nil
}

func (r history) configureRemote(remote string) error {
	old, err := r.run("remote")
	if err != nil {
		return err
	}
	if old != "" {
		url, err := r.run("remote", "get-url", "origin")
		if err != nil {
			return err
		}
		if url != remote {
			return kit.Errorf("remote", "该目录已绑定另一座裸库")
		}
		return nil
	}
	_, err = r.run("remote", "add", "origin", remote)
	return err
}
