package main

import (
	"bytes"
	"encoding/json/v2"
	"os/exec"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func gh(method, path string, args ...string) *exec.Cmd {
	cmd := exec.Command("gh", append([]string{"api", "--hostname", "github.com", "--method", method, path}, args...)...)
	cmd.Env = append(cmd.Environ(), "GH_PROMPT_DISABLED=1")
	return cmd
}

func failure(path, code string, stderr []byte) error {
	return kit.Errorf("github", "GitHub API %s（%s）：%s", path, code, strings.TrimSpace(string(stderr)))
}

// 单次请求以响应头里的状态为准。只有 GET 的 404 表示对象不存在。
func one(method, path string, body any, into any) (bool, error) {
	cmd := gh(method, path, "--include")
	if body != nil {
		data, err := json.Marshal(body, json.Deterministic(true))
		if err != nil {
			return false, kit.Errorf("json", "%v", err)
		}
		cmd.Args = append(cmd.Args, "--input", "-")
		cmd.Stdin = bytes.NewReader(data)
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	stdout, err := cmd.Output()
	if cmd.ProcessState == nil {
		return false, kit.Errorf("github", "无法运行 gh，请先安装 GitHub CLI 并登录")
	}
	response := strings.ToValidUTF8(string(stdout), "�")
	first, _, _ := strings.Cut(response, "\n")
	words := strings.Fields(first)
	code := "unknown"
	if len(words) > 1 {
		code = words[1]
	}
	if method == "GET" && code == "404" {
		return false, nil
	}
	if err != nil || !strings.HasPrefix(code, "2") {
		return false, failure(path, code, stderr.Bytes())
	}
	_, data, ok := strings.Cut(response, "\r\n\r\n")
	if !ok {
		_, data, ok = strings.Cut(response, "\n\n")
	}
	if !ok {
		return false, kit.Errorf("github", "GitHub API %s 缺少响应头", path)
	}
	return true, kit.Decode([]byte(data), into)
}

func get(path string, into any) error {
	found, err := one("GET", path, nil, into)
	if err == nil && !found {
		return kit.Errorf("github", "GitHub API %s 返回 404，请核对仓库名和访问权限", path)
	}
	return err
}

func post(path string, body any) error {
	var response any
	_, err := one("POST", path, body, &response)
	return err
}

func pages(path string, into any) error {
	cmd := gh("GET", path, "--paginate", "--slurp")
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	stdout, err := cmd.Output()
	if cmd.ProcessState == nil {
		return kit.SystemError(err)
	}
	if err != nil {
		return failure(path, "GET", stderr.Bytes())
	}
	return kit.Decode(stdout, into)
}
