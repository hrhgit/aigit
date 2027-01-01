package main

import (
	"errors"
	"fmt"
	"strings"
	"unicode/utf8"
)

const maxText = 4000

func validID(s string) bool {
	return len(s) >= 4 && len(s) <= 64 && strings.Trim(s, "0123456789abcdefABCDEF") == ""
}

func idError(key string) error {
	return fmt.Errorf("%s 要是十六进制的号（4 到 64 个字）", key)
}

func pathsOf(v any) ([]string, bool) {
	if v == nil {
		return nil, true
	}
	values, ok := v.([]any)
	if !ok {
		return nil, false
	}
	var paths []string
	for _, item := range values {
		path := strings.TrimSpace(str(item))
		if path == "" {
			return nil, false
		}
		paths = append(paths, path)
	}
	return paths, true
}

func required(req object, key string) (string, error) {
	v := strings.TrimSpace(str(req[key]))
	if v == "" || strings.HasPrefix(v, "-") || strings.ContainsRune(v, 0) {
		return "", fmt.Errorf("请填写有效的 %s", key)
	}
	return v, nil
}

func cardArgs(req object) ([]string, error) {
	args := []string{"card", "new", "--by=web"}
	for _, key := range []string{"title", "goal", "to", "model", "effort", "done_when", "on"} {
		value := strings.TrimSpace(str(req[key]))
		if utf8.RuneCountInString(value) > maxText {
			return nil, fmt.Errorf("%s 最多 %d 个字", key, maxText)
		}
		if value != "" {
			args = append(args, "--"+strings.ReplaceAll(key, "_", "-")+"="+value)
		} else if key != "title" && key != "done_when" && key != "on" {
			return nil, fmt.Errorf("要写明 %s", key)
		}
	}
	bounds, _ := req["bounds"].([]any)
	for _, item := range bounds {
		b, ok := item.(string)
		if !ok {
			return nil, errors.New("bounds 要是文字的列表")
		}
		b = strings.TrimSpace(b)
		if utf8.RuneCountInString(b) > maxText {
			return nil, fmt.Errorf("每条边界最多 %d 个字", maxText)
		}
		if b != "" {
			args = append(args, "--bound="+b)
		}
	}
	paths, ok := pathsOf(req["files"])
	if !ok {
		return nil, errors.New("files 要是文件路径的列表")
	}
	for _, p := range paths {
		args = append(args, "--file="+p)
	}
	return args, nil
}

func messageArgs(req object) ([]string, error) {
	to, err := required(req, "to")
	if err != nil {
		return nil, err
	}
	host, session, _ := strings.Cut(to, "/")
	if host == "" || session == "" || strings.Contains(session, "/") {
		return nil, errors.New("接收者要写成宿主/会话号")
	}
	on, err := required(req, "on")
	if err != nil {
		return nil, err
	}
	text, err := required(req, "text")
	if err != nil {
		return nil, err
	}
	args := []string{"message", "send", on, text, "--to-agent", to}
	if req["path"] != nil {
		path, err := required(req, "path")
		if err != nil {
			return nil, err
		}
		args = append(args, "--path", path)
	}
	if req["todo"] == true {
		args = append(args, "--todo")
	} else if req["todo"] != false && req["todo"] != nil {
		return nil, errors.New("todo 要是 true 或 false")
	}
	return args, nil
}

func actionArgs(op string, req object) ([]string, error) {
	switch op {
	case "retry", "cancel":
		id, ok := integer(req["entry"])
		if !ok || id <= 0 {
			return nil, errors.New("entry 要是排队请求的号（正整数）")
		}
		return []string{"queue", op, decimal(id)}, nil
	case "revert":
		id := str(req["landing"])
		if !validID(id) {
			return nil, idError("landing")
		}
		return []string{"revert", id, "--no-wait"}, nil
	case "card":
		return cardArgs(req)
	case "message":
		return messageArgs(req)
	case "card-stop", "card-continue", "card-say", "card-move":
		id := str(req["card"])
		if !validID(id) {
			return nil, idError("card")
		}
		args := []string{"card", strings.TrimPrefix(op, "card-"), id}
		if op == "card-say" || op == "card-move" {
			key := "text"
			if op == "card-move" {
				key = "on"
			}
			v, err := required(req, key)
			if err != nil {
				return nil, err
			}
			args = append(args, "--"+key, v)
		}
		say := strings.TrimSpace(str(req["say"]))
		if utf8.RuneCountInString(say) > maxText {
			return nil, fmt.Errorf("say 最多 %d 个字", maxText)
		}
		if op == "card-continue" && say != "" {
			args = append(args, "--say="+say)
		}
		return args, nil
	}
	return nil, errors.New("op 要是 land、retry、cancel、revert、tell、card、card-stop、card-continue、card-say、card-move、message 中的一个")
}

func (s source) enqueue(req object) (string, error) {
	change, version := str(req["change"]), str(req["version"])
	if !validID(change) {
		return "", idError("change")
	}
	if req["version"] == nil {
		shown, err := s.command([]string{"show", change}, "")
		if err != nil {
			return "", err
		}
		if !shown.ok {
			return "", fmt.Errorf("没找到改动 %s：%s", change, shown.message())
		}
		version = str(obj(shown.value["version"])["commit"])
		if version == "" {
			return "", fmt.Errorf("改动 %s 还没有版本", change)
		}
	} else if !validID(version) {
		return "", idError("version")
	}
	return encode(object{"protocol": 2, "op": "enqueue", "change": change, "version": version, "message": ""}), nil
}
