package main

import (
	"bufio"
	"bytes"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"os/exec"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

type update struct{ old, new, name string }

func absent(oid string) bool { return strings.Trim(oid, "0") == "" }

// 钩子收到的 GIT_OBJECT_DIRECTORY 和备用目录指向尚未接收的对象，必须原样传给 Git。
func git(input []byte, args ...string) ([]byte, error) {
	cmd := exec.Command("git", args...)
	cmd.Env = append(os.Environ(), "GIT_NO_REPLACE_OBJECTS=1")
	cmd.Stdin = bytes.NewReader(input)
	return cmd.Output()
}

func checked(what string, input []byte, args ...string) ([]byte, error) {
	data, err := git(input, args...)
	if exit, ok := errors.AsType[*exec.ExitError](err); ok {
		return nil, kit.Errorf("git", "%s 失败：%s", what, strings.TrimSpace(string(exit.Stderr)))
	}
	return data, kit.SystemError(err)
}

func check(p policy, in io.Reader) error {
	if p.Protocol != 1 {
		return kit.Errorf("protocol", "接收钩子需要 v1 协议，请重跑 aigit server setup")
	}
	var actor *identity
	if p.Identity {
		var err error
		actor, err = loadIdentity()
		if err != nil {
			return err
		}
	}
	mainRef := multi.Branch(p.Branch)
	var main *update
	reader := bufio.NewReader(in)
	for {
		line, err := reader.ReadString('\n')
		if err == io.EOF && line == "" {
			break
		}
		if err != nil && err != io.EOF {
			return err
		}
		parts := strings.Fields(line)
		if len(parts) != 3 {
			return kit.Errorf("format", "需要 Git 的 old new ref 三列")
		}
		u := update{parts[0], parts[1], parts[2]}
		if u.name == mainRef {
			if absent(u.new) {
				return kit.Errorf("protected", "共有主干不能删除")
			}
			if !absent(u.old) {
				if _, err = git(nil, "merge-base", "--is-ancestor", u.old, u.new); err != nil {
					if _, ok := errors.AsType[*exec.ExitError](err); !ok {
						return kit.SystemError(err)
					}
					return kit.Errorf("protected", "共有主干只允许快进")
				}
			}
			main = &u
		} else if actor != nil {
			if err = actor.reference(u); err != nil {
				return err
			}
		}
	}
	if actor != nil {
		if err := actor.verify(main); err != nil {
			return err
		}
	}
	if main == nil {
		return nil
	}
	input, err := json.Marshal(map[string]any{"protocol": 1, "op": "check", "reference": mainRef, "before": main.old, "commit": main.new}, json.Deterministic(true))
	if err != nil {
		return err
	}
	for _, path := range p.Checks {
		if err := runCheck(path, input, main.new); err != nil {
			return err
		}
	}
	return nil
}

func runCheck(path string, input []byte, commit string) error {
	cmd := exec.Command(path)
	cmd.Stdin = bytes.NewReader(input)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	data, err := cmd.Output()
	if err != nil && cmd.ProcessState == nil {
		return kit.SystemError(err)
	}
	var result struct {
		Protocol int    `json:"protocol"`
		Commit   string `json:"commit"`
		Allow    bool   `json:"allow"`
		Message  any    `json:"message" kit:"optional"`
	}
	if err != nil || kit.Decode(data, &result) != nil || result.Protocol != 1 || result.Commit != commit {
		return kit.Errorf("check_error", "检查程序 %s 缺少对应提交的 v1 结论，退出码 %d，%s", path, cmd.ProcessState.ExitCode(), strings.TrimSpace(stderr.String()))
	}
	if !result.Allow {
		reason, ok := result.Message.(string)
		if !ok {
			reason = "未通过远端检查"
		}
		return kit.Errorf("gate", "%s：%s", path, reason)
	}
	return nil
}
