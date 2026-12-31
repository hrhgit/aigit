package dsh

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"path/filepath"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type result struct {
	Error   *bool          `json:"isError"`
	Value   jsontext.Value `json:"value"`
	Content jsontext.Value `json:"content"`
}

type value struct {
	Paths     *event.Paths     `json:"affectedPaths"`
	Kind      string           `json:"kind" kit:"optional"`
	Job       string           `json:"jobId" kit:"optional"`
	Exit      *int             `json:"exitCode"`
	Operation string           `json:"operation" kit:"optional"`
	Offset    *int             `json:"offset"`
	Lines     []jsontext.Value `json:"lines" kit:"optional"`
	Total     *int             `json:"totalLines"`
}

func (p *payload) tool(r *host.Report, e *event.Event) error {
	if p.Call == nil || *p.Call == "" || p.Name == "" {
		return kit.Errorf("payload", "dsh 缺调用号或工具名")
	}
	input, err := json.Marshal(p.Args, json.Deterministic(true))
	if err != nil {
		return err
	}
	r.Big.Input = event.Ptr(string(input))
	t := p.request()
	if p.Hook == "tools/pre-execute" {
		e.Type, e.Data, e.Can = event.ToolAsk, t, []string{event.CanText, event.CanDeny}
		return nil
	}
	if p.Result == nil {
		return kit.Errorf("payload", "dsh 没给工具结果")
	}
	var v value
	if p.Result.Value.Kind() == '{' && (p.Name == "bash" || p.Name == "read" || p.Name == "write" || p.Name == "apply_patch") {
		if err := kit.Decode(p.Result.Value, &v); err != nil {
			return err
		}
	}
	if p.Result.Content != nil {
		r.Big.Output = event.Ptr(string(p.Result.Content))
	}
	if p.Name == "write" && v.Operation == "create" {
		t.Kind = []string{event.KindWrite}
	}
	if p.Name == "apply_patch" && v.Paths != nil {
		t.Writes = v.Paths
	}
	if len(t.Reads) > 0 && v.Offset != nil && v.Total != nil && (*v.Offset > 1 || len(v.Lines) < *v.Total) {
		t.Reads[0].From = *v.Offset
		t.Reads[0].To = *v.Offset + len(v.Lines) - 1
	}
	if p.Name == "bash" && v.Kind == "background" && v.Job != "" {
		t.Background = event.Ptr(true)
		r.Events = append(r.Events, &event.Event{Type: event.TaskStart, Actor: r.Actor, Can: []string{},
			Data: event.Tasked{Task: v.Job, Call: p.Call, Kind: "shell"}})
	} else {
		// bash 的 isError 只表示调用本身有没有出错，命令是否成功看 exitCode。
		t.OK = p.Result.succeeded(p.Name, v)
		t.Outcome = event.Ptr(event.Unknown)
		if t.OK != nil {
			if *t.OK {
				t.Outcome = event.Ptr(event.Normal)
			} else {
				t.Outcome = event.Ptr(event.Failed)
			}
		}
		if v.Kind == "foreground" {
			t.Background = event.Ptr(false)
		}
	}
	e.Type, e.Data, e.Can = event.ToolEnd, t, []string{event.CanText}
	return nil
}

func (r *result) succeeded(name string, v value) *bool {
	if r.Error != nil && *r.Error {
		return event.Ptr(false)
	}
	if name == "bash" {
		if v.Exit == nil {
			return nil
		}
		return event.Ptr(*v.Exit == 0)
	}
	if r.Error == nil {
		return nil
	}
	return event.Ptr(true)
}

func (p *payload) request() event.Tool {
	t := event.Tool{Tool: p.Name, Call: p.Call, Kind: []string{event.KindRun}}
	path, _ := p.Args["file_path"].(string)
	if path != "" && !filepath.IsAbs(path) {
		path = filepath.Join(p.Cwd, path)
	}
	switch p.Name {
	case "bash":
		if command, ok := p.Args["command"].(string); ok {
			t.Command = &command
		}
		if bg, ok := p.Args["run_in_background"].(bool); ok {
			t.Background = &bg
		}
	case "read":
		t.Kind, t.Writes = []string{event.KindRead}, &event.Paths{}
		if path != "" {
			read := event.Read{Path: path}
			start, _ := p.Args["offset"].(float64)
			limit, _ := p.Args["limit"].(float64)
			if start > 0 || limit > 0 {
				read.From = max(1, int(start))
			}
			if limit > 0 {
				read.To = read.From + int(limit) - 1
			}
			t.Reads = []event.Read{read}
		}
	case "apply_patch":
		patch, _ := p.Args["input"].(string)
		return host.PatchTool(t, p.Cwd, patch)
	case "edit", "write":
		t.Kind = []string{event.KindWrite}
		if p.Name == "write" {
			t.Kind = append(t.Kind, event.KindOverwrite)
		}
		if path != "" {
			t.Writes = &event.Paths{path}
		}
	case "job_output", "wait_agent":
		t.Kind, t.Writes = []string{event.KindRead}, &event.Paths{}
	}
	return t
}
