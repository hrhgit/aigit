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

func interval() time.Duration {
	text, err := global("--get", "aigit-daemon.interval")
	seconds, parseErr := strconv.ParseUint(strings.TrimSpace(text), 10, 64)
	if err != nil || parseErr != nil || seconds == 0 {
		return time.Minute
	}
	return time.Duration(seconds) * time.Second
}
