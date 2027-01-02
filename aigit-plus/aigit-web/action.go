package main

import (
	"cmp"
	"encoding/json/v2"
	"fmt"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"strings"
	"time"
	"unicode/utf8"
)

func failed(out object, code, message string) (int, object) {
	out["error"], out["message"] = code, message
	return 200, out
}

func usage(out object, message string) (int, object) {
	out["error"], out["message"] = "usage", message
	return 400, out
}

func (s source) action(body []byte) (int, object) {
	req, err := decodeObject(body)
	op := str(req["op"])
	out := object{"ok": false, "op": op, "command": nil, "answer": nil, "entry": nil, "pending": false, "error": nil, "message": nil}
	if err != nil {
		return usage(out, `请求体要是一个 JSON 对象，比如 {"op":"land","change":…}`)
	}
	if op == "tell" {
		return s.tell(req, out)
	}
	var args []string
	var input string
	if op == "land" {
		args = []string{"request"}
		input, err = s.enqueue(req)
	} else {
		args, err = actionArgs(op, req)
	}
	if err != nil {
		return usage(out, err.Error())
	}
	out["command"] = "aigit " + strings.Join(args, " ")
	if input != "" {
		out["command"] = "aigit request <<< '" + input + "'"
	}
	r, err := s.command(args, input)
	if err != nil {
		return failed(out, "aigit", err.Error())
	}
	answer := r.value
	if answer != nil {
		out["answer"] = answer
	}
	if !r.ok {
		msg := r.message()
		if msg == "" && answer["state"] != nil {
			msg = fmt.Sprintf("没做成：第 %v 号请求现在是 %v", answer["entry"], answer["state"])
			out["entry"] = answer
		}
		return failed(out, cmp.Or(str(answer["error"]), "failed"), cmp.Or(msg, "退出码不是 0，没说原因"))
	}
	if op == "land" || op == "retry" || op == "revert" {
		return s.waitEntry(out, entryOf(answer))
	}
	response := obj(answer["response"])
	if strings.HasPrefix(op, "card-") && response["ok"] == false {
		return failed(out, cmp.Or(str(response["error"]), "failed"), cmp.Or(str(response["message"]), "对方拒绝了操作"))
	}
	out["ok"], out["message"] = true, answer["note"]
	if answer["pending"] == true || obj(answer["delivery"])["pending"] == true {
		out["pending"] = true
		if op == "message" || op == "card-say" {
			out["message"] = "留言已保存在本机，等待同步"
		} else if strings.HasPrefix(op, "card-") {
			out["message"] = "请求已发出，等待对方回复"
		}
	}
	return 200, out
}

func entryOf(answer object) object {
	if nested := obj(answer["entry"]); nested != nil {
		return nested
	}
	return answer
}

func (s source) waitEntry(out, entry object) (int, object) {
	id, ok := integer(entry["entry"])
	if !ok {
		return settle(out, entry)
	}
	r, err := s.run(s.ctx, []string{"queue", "wait", decimal(id), "--timeout", "120"}, "")
	if err != nil {
		return failed(out, "aigit", err.Error())
	}
	if r.value == nil {
		return failed(out, "aigit", cmp.Or(r.stderr, "aigit queue wait 没有给出回答"))
	}
	// 等到拒绝或超时时命令也会非零退出，结论在返回的条目里。
	found := obj(r.value["entry"])
	if found == nil {
		found = obj(obj(r.value["data"])["entry"])
	}
	if found == nil {
		return failed(out, cmp.Or(str(r.value["error"]), "aigit"), cmp.Or(str(r.value["message"]), "aigit queue wait 没有给出队列条目"))
	}
	return settle(out, found)
}

func settle(out, entry object) (int, object) {
	detail := str(obj(entry["detail"])["message"])
	out["entry"] = entry
	var msg string
	switch entry["state"] {
	case "landed":
		msg = "落地了"
	case "noop":
		msg = "主干上已经是这个内容，不用再落"
	case "waiting":
		msg = "hook 说还要等：" + detail
	case "queued":
		msg = "等了 120 秒还在队里（queued），结果会随事件推到页面"
		out["pending"] = true
	case "canceled":
		return failed(out, "canceled", "被取消了")
	default:
		reason := str(entry["reason"])
		switch reason {
		case "conflict":
			reason = "和主干冲突"
		case "hook":
			reason = "hook 不放行。" + detail
		case "missing":
			reason = "主干上已经没有要撤回的那个提交了"
		case "error":
			reason = "处理时出错（" + detail + "）"
		}
		return failed(out, "rejected", "被拒："+reason)
	}
	out["ok"], out["message"] = true, msg
	return 200, out
}

func (s source) tell(req, out object) (int, object) {
	text := strings.TrimSpace(str(req["text"]))
	if text == "" || utf8.RuneCountInString(text) > maxText {
		return usage(out, "text 要是一句话，不能是空的，最多 4000 个字")
	}
	paths, ok := pathsOf(req["paths"])
	if !ok {
		return usage(out, "paths 要是文件路径的列表")
	}
	todo := req["todo"] != false
	if !todo && len(paths) == 0 {
		return usage(out, "知道就行的附注要挂在文件上（paths）；不挂文件的只能是要它办的事")
	}
	to := strings.TrimSpace(str(req["to"]))
	if _, given := req["to"]; given && to == "" {
		return usage(out, "请填写接收者编号")
	}
	if to == "" && len(paths) == 0 {
		return usage(out, "没有填写文件时，请指定接收者编号")
	}
	dir := str(req["dir"])
	if req["change"] != nil {
		id := str(req["change"])
		if !validID(id) {
			return usage(out, idError("change").Error())
		}
		r, err := s.command([]string{"show", id}, "")
		if err != nil {
			return failed(out, "aigit", err.Error())
		}
		d := obj(r.value["dir"])
		dir = str(d["path"])
		if r.value != nil {
			out["answer"] = r.value
		}
		switch {
		case !r.ok || r.value["ok"] != true:
			return failed(out, cmp.Or(str(r.value["error"]), "dir_unknown"), cmp.Or(str(r.value["message"]), "没找到这个改动的工作目录"))
		case d["gone"] == true:
			return failed(out, "dir_gone", "改动对应的工作目录已经没了")
		case dir == "":
			return failed(out, "dir_unknown", "没找到这个改动的工作目录")
		case d["gone"] != false:
			return failed(out, "dir_remote", "改动对应的工作目录在别的机器上，本机无法送达")
		}
	} else {
		r, err := s.command([]string{"dirs"}, "")
		if err != nil {
			return usage(out, err.Error())
		}
		if !r.ok {
			return usage(out, "没能列出工作目录："+r.message())
		}
		found := false
		for _, d := range rows(r.value["dirs"]) {
			if dir != "" && d["dir"] == dir {
				found = true
				break
			}
		}
		if !found {
			return usage(out, dir+" 不是这台机器上用着 aigit 的工作目录（aigit dirs 里没有）")
		}
	}
	if to == "" {
		writers, err := kit.Writers(dir, paths, false)
		if err != nil {
			return failed(out, kit.AsError(err).Code, err.Error())
		}
		raw, _ := json.Marshal(writers)
		to = string(raw)
	} else if !strings.Contains(to, "/") {
		sessions, err := kit.AgentSessions(dir)
		if err != nil {
			return failed(out, "sessions", err.Error())
		}
		var address string
		for _, item := range sessions {
			if item.Dir == dir && strings.HasSuffix(item.Session, "/"+to) {
				if address != "" {
					return usage(out, "请指定宿主和会话号")
				}
				address = item.Session
			}
		}
		if address == "" {
			return failed(out, "no_session", "找不到收件会话")
		}
		to = address
	}
	args := append([]string{"-C", dir}, kit.SayArgs("web", "web-"+decimal(time.Now().UnixMilli()), to, "aigit-web："+text, paths, todo)...)
	input := ""
	out["command"], out["answer"] = "aigit "+strings.Join(args, " ")+" --json", nil
	r, err := s.command(args, input)
	if err != nil {
		return failed(out, "aigit", err.Error())
	}
	if r.value != nil {
		out["answer"] = r.value
	}
	if r.ok && r.value["ok"] == true {
		out["ok"] = true
		return 200, out
	}
	code := str(r.value["error"])
	msg := strings.TrimSpace(str(r.value["message"]))
	if code == "plugin_not_found" && cmp.Or(str(obj(r.value["data"])["name"]), "agent") == "agent" {
		msg = cmp.Or(msg, "没有找到程序 aigit-agent（可把插件所在目录加进 aigit.pluginPath：git config --add aigit.pluginPath <目录>，立即生效、不用重启服务）")
	}
	if code == "no_paths" {
		msg = cmp.Or(msg, "知道就行的附注要挂在文件上（paths）；不挂文件的只能是要它办的事")
	}
	return failed(out, cmp.Or(code, "tell_failed"), cmp.Or(msg, r.stderr, "aigit agent say 没有成功"))
}
