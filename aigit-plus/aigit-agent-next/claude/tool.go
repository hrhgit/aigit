package claude

import (
	"maps"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

// looking 是确定不改文件的工具。不在这里、也不认识的一律当作不知道会写什么。
const looking = ` Read NotebookRead Glob Grep LS WebFetch WebSearch LSP AskUserQuestion TodoRead TodoWrite
 TaskCreate TaskGet TaskList TaskUpdate TaskStop TaskOutput EnterPlanMode ExitPlanMode ToolSearch
 ListMcpResourcesTool ReadMcpResourceTool ListAgents SendMessage CronCreate CronDelete CronList ScheduleWakeup
 PushNotification ReportFindings SendFeedback EndConversation Artifact SendUserFile `

func listed(list, name string) bool {
	return strings.Contains(strings.ReplaceAll(list, "\n", " "), " "+name+" ")
}

func (p *payload) ask(r *host.Report) {
	r.Big.Input = asJSON(p.ToolInput)
	tool := p.tool(p.ToolInput)
	background, _ := p.ToolInput["run_in_background"].(bool)
	tool.Background = event.Ptr(background || p.ToolName == "Monitor")
	add(r, event.ToolAsk, tool, event.CanText, event.CanDeny, event.CanRewrite)
	r.Retool = func(changes map[string]any) (event.Tool, map[string]any) {
		input := maps.Clone(p.ToolInput)
		maps.Copy(input, changes)
		changed := p.tool(input)
		changed.Background = tool.Background
		return changed, input
	}
}

// tool 只看工具名和参数。
func (p *payload) tool(input map[string]any) event.Tool {
	text := func(key string) string { s, _ := input[key].(string); return s }
	path := func(key string) string { return abs(p.Cwd, text(key)) }
	t := event.Tool{Tool: p.ToolName, Call: p.ToolUseID, Reads: []event.Read{}}
	writes := func(kinds []string, file string) {
		t.Kind = kinds
		if file != "" {
			t.Writes = &event.Paths{file}
		}
	}
	switch p.ToolName {
	case "Edit", "MultiEdit":
		writes([]string{event.KindWrite}, path("file_path"))
	case "Write":
		writes([]string{event.KindWrite, event.KindOverwrite}, path("file_path"))
	case "NotebookEdit":
		writes([]string{event.KindWrite}, path("notebook_path"))
	case "Bash", "PowerShell", "Monitor":
		t.Kind = []string{event.KindRun}
		if command := text("command"); command != "" {
			t.Command = &command
		}
	default:
		if !listed(looking, p.ToolName) {
			t.Kind = []string{event.KindRun}
			return t
		}
		t.Kind, t.Writes = []string{event.KindRead}, &event.Paths{}
		switch p.ToolName {
		case "Read":
			if file := path("file_path"); file != "" {
				t.Reads = append(t.Reads, asked(file, input))
			}
		case "Grep", "Glob", "LS":
			if dir := path("path"); dir != "" {
				t.Reads = append(t.Reads, event.Read{Path: dir, Search: true})
			}
		}
	}
	return t
}

// asked 是打算读哪几行。
func asked(file string, input map[string]any) event.Read {
	read := event.Read{Path: file}
	from, _ := input["offset"].(float64)
	limit, _ := input["limit"].(float64)
	if from > 0 || limit > 0 {
		read.From = max(1, int(from))
		if limit > 0 {
			read.To = read.From + int(limit) - 1
		}
	}
	return read
}

func (p *payload) end(r *host.Report) {
	r.Big.Input = asJSON(p.ToolInput)
	tool := p.tool(p.ToolInput)
	tool.TookMS = p.DurationMS
	response, _ := p.Response.(map[string]any)
	task, taskKind := backgrounded(p.ToolName, response)
	tool.Background = event.Ptr(task != "")
	if p.Hook == "PostToolUseFailure" {
		r.Big.Output = &p.Error
		tool.OK, tool.Outcome = event.Ptr(false), event.Ptr(event.Failed)
	} else {
		r.Big.Output = output(p.Response)
		if task == "" {
			tool.OK = succeeded(p.ToolName, p.Response, response)
			tool.Outcome = outcome(tool.OK)
		}
		p.refine(&tool, response)
	}
	add(r, event.ToolEnd, tool, event.CanText)
	if task != "" {
		add(r, event.TaskStart, event.Tasked{Task: task, Call: p.ToolUseID, Kind: taskKind})
	}
}

// refine 用真正的结果改掉开始前的估计。
func (p *payload) refine(tool *event.Tool, response map[string]any) {
	switch p.ToolName {
	case "Write":
		if response["type"] == "create" {
			tool.Kind = []string{event.KindWrite}
		}
	case "Read":
		file, _ := response["file"].(map[string]any)
		start, a := file["startLine"].(float64)
		lines, b := file["numLines"].(float64)
		total, c := file["totalLines"].(float64)
		if len(tool.Reads) == 0 || !a || !b || !c {
			return
		}
		read := &tool.Reads[0]
		read.From, read.To = int(start), int(start+lines)-1
		if start <= 1 && lines >= total {
			read.From, read.To = 0, 0
		}
	}
}

func outcome(ok *bool) *event.Outcome {
	switch {
	case ok == nil:
		return event.Ptr(event.Unknown)
	case *ok:
		return event.Ptr(event.Normal)
	default:
		return event.Ptr(event.Failed)
	}
}

// backgrounded 给出转到后台后的任务编号，没转就是空的。
func backgrounded(tool string, response map[string]any) (task, kind string) {
	if id, _ := response["backgroundTaskId"].(string); id != "" {
		return id, "shell"
	}
	if id, _ := response["taskId"].(string); id != "" && tool == "Monitor" {
		return id, "other"
	}
	if status, _ := response["status"].(string); status == "async_launched" {
		id, _ := response["agentId"].(string)
		return id, "agent"
	}
	return "", ""
}

// succeeded 看结果里写明的失败。PostToolUse 只在工具没报错时才来，
// 但用户中断的命令也走这里。
func succeeded(tool string, raw any, response map[string]any) *bool {
	if raw == nil {
		return nil
	}
	for _, key := range []string{"interrupted", "is_error", "isError"} {
		if bad, _ := response[key].(bool); bad {
			return event.Ptr(false)
		}
	}
	// 自带的命令和写文件工具成功时给的是对象，给一句话的是失败。
	if _, text := raw.(string); text && (tool == "Bash" || tool == "Edit" || tool == "Write") {
		return event.Ptr(false)
	}
	return event.Ptr(true)
}

// output 是命令的输出，别的工具给整份结果。
func output(raw any) *string {
	if text, ok := raw.(string); ok {
		return &text
	}
	if response, ok := raw.(map[string]any); ok {
		stdout, a := response["stdout"].(string)
		stderr, b := response["stderr"].(string)
		if a || b {
			if stdout != "" && stderr != "" && !strings.HasSuffix(stdout, "\n") {
				stdout += "\n"
			}
			return event.Ptr(stdout + stderr)
		}
	}
	return asJSON(raw)
}
