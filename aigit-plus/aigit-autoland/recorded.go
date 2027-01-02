package main

import kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"

// 工具上报的路径和实际记下的版本放在同一条事件里。命令没报路径时，
// 读者可用前后版本求差，不能把同版的其他文件算给这个工具。
func (w *work) recorded(s snapshot, paths []string) error {
	if w.peer == nil || w.Type != "tool.end" || w.Inferred || s.version() == "" {
		return nil
	}
	var t struct {
		Name   string    `json:"tool"`
		Call   *string   `json:"call" kit:"nullable"`
		Writes *[]string `json:"writes" kit:"nullable"`
		OK     *bool     `json:"ok"`
	}
	if err := kit.Decode(w.Data, &t); err != nil {
		return err
	}
	before := w.Version
	if before == "" || w.Change != s.Status.Change.ID {
		before = s.Status.Version.Base
	}
	if t.Writes == nil && before == s.version() {
		return nil
	}
	data := map[string]any{"session": w.Session, "actor": w.Actor, "tool": t.Name, "call": t.Call, "paths": paths, "reported": t.Writes != nil, "failed": t.OK != nil && !*t.OK, "before": before, "after": s.version()}
	if w.Worker != "" {
		data["worker"] = w.Worker
	}
	return w.peer.Call("emit", w.Dir, map[string]any{"type": "autoland.recorded", "id": w.ID + "/" + s.DirID, "data": data}, nil)
}
