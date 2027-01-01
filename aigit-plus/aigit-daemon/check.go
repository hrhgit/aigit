package main

import (
	"fmt"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var pluginName = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_.-]*$`)

// 每次都先带起 CLI 的队列、跟进和事件投递。插件分别核对，一家失败不挡住下一家。
func tick(git *kit.Git) (bool, error) {
	return checkRepo(git, nil)
}

func checkRepo(git *kit.Git, w *worker) (bool, error) {
	lock, err := kit.TryLock(filepath.Join(git.DataDir(), "daemon.lock"))
	if err != nil || lock == nil {
		return false, err
	}
	defer lock.Unlock()
	var failures []string
	check := func(name string, cmd *exec.Cmd) {
		kit.RemoveEnv(cmd, "AIGIT_NO_RUNNER")
		state, stderr, expired, err := kit.RunWithTimeout(cmd, 30*time.Second)
		switch {
		case err != nil:
			failures = append(failures, fmt.Sprintf("%s：%v", name, err))
		case expired:
			failures = append(failures, name+"：核对超时")
		case !state.Success():
			failures = append(failures, fmt.Sprintf("%s：%s %s", name, kit.ExitStatus(state), stderr))
		}
	}
	if w == nil {
		cmd := kit.Command(git.CommonDir, "", "request")
		cmd.Stdin = strings.NewReader(`{"protocol":2,"op":"main"}`)
		check("aigit", cmd)
	} else if err := w.main(git); err != nil {
		failures = append(failures, fmt.Sprintf("aigit：%v", err))
	}
	locator := git.Plugins()
	entries, err := git.ConfigRegexp(`^aigit\.daemon\.`, true)
	if err != nil {
		return false, err
	}
	for _, entry := range entries {
		name := strings.TrimPrefix(entry.Key, kit.DaemonPrefix)
		if entry.Value != kit.DaemonProtocol || !pluginName.MatchString(name) {
			failures = append(failures, "不支持的登记 "+entry.Key+"="+entry.Value)
			continue
		}
		program := locator.Find(name)
		if program == "" {
			failures = append(failures, "找不到 aigit-"+name)
			continue
		}
		check(name, kit.Command(git.CommonDir, program, "_tick"))
	}
	if len(failures) > 0 {
		return false, kit.Errorf("daemon", "%s", strings.Join(failures, "\n"))
	}
	return true, nil
}
