package main

import (
	"errors"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const repoKey = "aigit-daemon.repo"

func global(args ...string) (string, error) {
	data, err := exec.Command("git", append([]string{"config", "--global"}, args...)...).Output()
	if exit, ok := errors.AsType[*exec.ExitError](err); ok {
		if exit.ExitCode() == 1 || exit.ExitCode() == 5 {
			return "", nil
		}
		return "", kit.Errorf("git", "读写全局 git 配置失败：%s", strings.TrimSpace(string(exit.Stderr)))
	}
	return string(data), err
}

func repos() ([]string, error) {
	text, err := global("-z", "--get-all", repoKey)
	if err != nil || text == "" {
		return nil, err
	}
	return strings.Split(strings.TrimSuffix(text, "\x00"), "\x00"), nil
}

func setRepo(dir string, on bool) (changed, alone bool, err error) {
	known, err := repos()
	if err != nil {
		return false, false, err
	}
	if slices.Contains(known, dir) == on {
		return false, len(known) == 0, nil
	}
	if on {
		_, err = global("--add", repoKey, dir)
		return true, false, err
	}
	if _, err = global("--fixed-value", "--unset-all", repoKey, dir); err != nil {
		return false, false, err
	}
	known, err = repos()
	return true, len(known) == 0, err
}

// 一次读取同一份全局配置，保留仓库顺序和最后一个间隔值。
func schedule() ([]string, time.Duration, error) {
	data, err := global("-z", "--get-regexp", `^aigit-daemon\.(repo|interval)$`)
	var dirs []string
	var text string
	for record := range strings.SplitSeq(data, "\x00") {
		key, value, _ := strings.Cut(record, "\n")
		switch key {
		case repoKey:
			dirs = append(dirs, value)
		case "aigit-daemon.interval":
			text = value
		}
	}
	seconds, parseErr := strconv.ParseUint(strings.TrimSpace(text), 10, 64)
	if err != nil || parseErr != nil || seconds == 0 {
		return dirs, time.Minute, err
	}
	return dirs, time.Duration(seconds) * time.Second, nil
}
