package main

import (
	"fmt"
	"strings"
)

// status 只报全机待送的数量。会话按仓库查一次，目录和工作记录共用。
func (s source) agentStatus() result {
	status := s.query("", "agent", "status")
	if status.err != nil || status.value["installed"] == false {
		return status
	}
	counts, ok := status.value["messages"].([]any)
	if !ok {
		return result{err: fmt.Errorf("agent status 缺少 messages")}
	}
	sessions, err := s.agentRows("sessions")
	if err != nil {
		return result{err: err}
	}
	var messages []object
	if len(counts) != 0 {
		messages, err = s.agentRows("messages")
		if err != nil {
			return result{err: err}
		}
	}
	if err := groupAgent(status.value, s.git.CommonDir, sessions, messages); err != nil {
		return result{err: err}
	}
	return status
}

func (s source) agentRows(name string) ([]object, error) {
	res := s.query("", "agent", name)
	if res.err != nil {
		return nil, res.err
	}
	list, ok := res.value[name].([]any)
	items := rows(list)
	if !ok || len(items) != len(list) {
		return nil, fmt.Errorf("agent %s 缺少有效的 %s 列表", name, name)
	}
	return items, nil
}

func groupAgent(status object, repo string, sessions, messages []object) error {
	dirs := map[string]object{}
	directory := func(path string) object {
		if dirs[path] == nil {
			dirs[path] = object{"dir": path}
		}
		return dirs[path]
	}
	recipients := map[string]string{}
	var titles []object
	for _, session := range sessions {
		address, path := str(session["session"]), str(session["dir"])
		host, id, _ := strings.Cut(address, "/")
		last, ok := integer(session["last"])
		phase := str(session["phase"])
		if !ok || host == "" || id == "" || path == "" || (phase != "busy" && phase != "waiting" && phase != "idle") {
			return fmt.Errorf("agent sessions 的会话地址、目录、时间或状态无效")
		}
		recipients[address] = path
		titles = append(titles, object{"agent": host, "session": id, "dir": path, "title": obj(session["tags"])["title"]})
		// 最近的排在前面。同一目录只要还有人在做事，就不能显示空闲。
		dir := directory(path)
		if dir["session"] != nil && (dir["idle"] == nil || phase == "idle") {
			continue
		}
		dir["session"], dir["last_hook"] = address, last/1000
		if phase == "idle" {
			idle, ok := integer(session["idle_at"])
			if !ok {
				return fmt.Errorf("agent sessions 缺少 %s 的空闲时间", address)
			}
			dir["idle"] = idle / 1000
		} else {
			delete(dir, "idle")
		}
	}
	for _, alarm := range rows(status["alarms"]) {
		if path := str(alarm["dir"]); path != "" {
			dir := directory(path)
			dir["alarms"] = append(rows(dir["alarms"]), alarm)
		}
	}
	for _, m := range messages {
		origin := obj(m["origin"])
		source, ok := origin["repo"].(string)
		if !ok {
			return fmt.Errorf("agent messages 缺少消息来源")
		}
		if source != repo {
			continue
		}
		path := recipients[str(m["to"])]
		if path == "" {
			path = str(origin["dir"])
		}
		at, ok := integer(m["at"])
		if !ok || path == "" || str(m["to"]) == "" || str(m["text"]) == "" || (m["need"] != "act" && m["need"] != "read") {
			return fmt.Errorf("agent messages 的待送消息不完整")
		}
		item := selectFields(m, "key", "text", "reason", "to")
		item["dir"], item["todo"], item["since"] = path, m["need"] == "act", at/1000
		dir := directory(path)
		dir["held"] = append(rows(dir["held"]), item)
	}
	list := make([]object, 0, len(dirs))
	for _, path := range sortedKeys(dirs) {
		list = append(list, dirs[path])
	}
	status["dirs"], status["titles"] = list, titles
	return nil
}
