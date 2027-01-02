// Package event 是底座的统一事件：有哪些、各带什么。类型只写在这里，格式说明由它生成。
// 它不认识任何宿主。
package event

import (
	"encoding/json/v2"
	"reflect"
	"slices"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Version 是事件和插件回答的格式版本。
const Version = 1

// Type 是事件名。
type Type string

// 底座自己产生的事件。
const (
	SessionStart Type = "session.start"
	SessionIdle  Type = "session.idle"
	SessionLimit Type = "session.limit"
	SessionEnd   Type = "session.end"
	TurnStart    Type = "turn.start"
	TurnAdd      Type = "turn.add"
	TurnStep     Type = "turn.step"
	TurnEnd      Type = "turn.end"
	ToolAsk      Type = "tool.ask"
	ToolStart    Type = "tool.start"
	ToolEnd      Type = "tool.end"
	TaskStart    Type = "task.start"
	TaskEnd      Type = "task.end"
	ActorStart   Type = "actor.start"
	ActorEnd     Type = "actor.end"
	UserWait     Type = "user.wait"

	TimerFired       Type = "timer.fired"
	MessageSent      Type = "message.sent"
	MessageWaiting   Type = "message.waiting"
	MessageDelivered Type = "message.delivered"
	MessageUnsure    Type = "message.unsure"
	MessageDropped   Type = "message.dropped"
	MessageCheck     Type = "message.check"
	HookReplied      Type = "hook.replied"
)

// 当场能给的回答，也是 Event.Can 里的值。
const (
	CanText     = "text"
	CanDeny     = "deny"
	CanRewrite  = "rewrite"
	CanContinue = "continue"
	// 下面两个只用在 message.check。
	CanKeep = "keep"
	CanDrop = "drop"
)

// Outcome 是一件事怎样结束的。
type Outcome string

// 结束的几种样子。底座补上的结束一律是 Unknown。
const (
	Normal  Outcome = "normal"
	Failed  Outcome = "failed"
	Unknown Outcome = "unknown"
)

// Event 是一条事件。
type Event struct {
	Tags    map[string]string `json:"tags,omitzero" doc:"当时的会话标签"`
	V       int               `json:"v" doc:"格式版本"`
	Seq     uint64            `json:"seq" doc:"本仓库递增的编号"`
	ID      string            `json:"id" doc:"同一件事重试时不变"`
	Type    Type              `json:"type" doc:"事件名"`
	At      int64             `json:"at" doc:"Unix 毫秒"`
	Session string            `json:"session" doc:"宿主/会话号"`
	Actor   *string           `json:"actor" doc:"子 agent 的编号，主 agent 为 null"`
	Worker  string            `json:"worker,omitzero" doc:"在独立工作目录干活且能核对身份的子会话，格式为宿主/会话号"`
	Turn    *string           `json:"turn" doc:"这一轮的编号"`
	Repo    string            `json:"repo" doc:"仓库的公共 git 目录"`
	Dir     string            `json:"dir" doc:"工作目录的根，路径都相对它"`
	Cwd     string            `json:"cwd" doc:"宿主当时所在的目录"`
	Cause   *string           `json:"cause" doc:"由谁引起：规则文件、插件的名字或 cli，不是谁引起的为 null"`
	// Late 是迟到的，只作记录。Inferred 是底座补上的，宿主没有报。
	Late     bool     `json:"late,omitzero" doc:"迟到的，只作记录"`
	Inferred bool     `json:"inferred,omitzero" doc:"底座推断补上的，宿主没有报"`
	Can      []string `json:"can" doc:"宿主此刻接得住的回答"`
	Data     any      `json:"data" doc:"各类事件自己的字段"`
	// Big 只在内存里，登记时用 want 要了的插件才收到。
	Big      Big  `json:"-"`
	Confirms bool `json:"-"` // 启动后第一次收到宿主报来的请求
}

// Big 是大块或私密的内容，不进事件记录。
type Big struct {
	Input  *string
	Output *string
	Prompt *string
	Reply  *string
}

// Session 的几种事件。
type (
	Started struct {
		Source string  `json:"source" doc:"new、resume、compact、clear 或 attach（中途才看到）"`
		Model  *string `json:"model"`
	}
	Idled struct {
		Background *bool `json:"background" doc:"后台还有没有任务在跑"`
	}
	Limited struct {
		Kind    string `json:"kind" doc:"quota、rate、billing 或 auth"`
		ResetAt *int64 `json:"reset_at" doc:"Unix 毫秒"`
	}
	Ended struct {
		Outcome Outcome `json:"outcome"`
		Reason  *string `json:"reason" doc:"宿主给的原因，或 process_gone、moved"`
	}
)

// 回合。
type (
	Asked struct {
		By string `json:"by" doc:"user 用户发话，say 底座送来的话，task 后台任务结束引起，unknown 看不出"`
	}
	Step   struct{}
	Turned struct {
		Outcome    Outcome `json:"outcome"`
		Reason     *string `json:"reason"`
		Background *bool   `json:"background" doc:"后台还有没有任务在跑"`
		Again      bool    `json:"again" doc:"刚才已经被要求接着做过一次"`
	}
)

// Tool 是 tool.ask、tool.start 和 tool.end 共用的内容。
type Tool struct {
	Nested   bool     `json:"nested,omitzero" doc:"工具已经在外层任务内执行"`
	Tool     string   `json:"tool" doc:"宿主里的工具名"`
	Call     *string  `json:"call" doc:"这次调用的编号"`
	Kind     []string `json:"kind" doc:"read、write、overwrite、run"`
	Command  *string  `json:"command"`
	Asked    *string  `json:"asked,omitzero" doc:"命令被改写过时，agent 原来写的"`
	Commands Commands `json:"commands" doc:"拆开并去掉包装的各条命令，拆不开为 null"`
	Reads    []Read   `json:"reads"`
	Writes   *Paths   `json:"writes" doc:"null 不知道，[] 确定不写"`
	// Background 在开始前是宿主说要转到后台，结束时是真的转了。
	Background *bool    `json:"background"`
	OK         *bool    `json:"ok,omitzero" doc:"只在 tool.end，不知道时省略"`
	Outcome    *Outcome `json:"outcome,omitzero" doc:"只在 tool.end"`
	TookMS     *int64   `json:"took_ms,omitzero" doc:"只在 tool.end"`
}

// Paths 相对工作目录的根，在它外面的是绝对路径。
type Paths []string

// Commands 是一行命令拆开后的几条，nil 表示拆不开。
type Commands [][]string

// MarshalJSON 让拆不开和没有命令写成 null，不是空的。
func (c Commands) MarshalJSON() ([]byte, error) {
	if c == nil {
		return []byte("null"), nil
	}
	return json.Marshal([][]string(c))
}

// Read 是读到的一处。From 为 0 时是整个文件。
type Read struct {
	Path   string `json:"path"`
	From   int    `json:"from,omitzero" doc:"第几行起，省略是整个文件"`
	To     int    `json:"to,omitzero"`
	Search bool   `json:"search,omitzero" doc:"只是在这里搜索或列目录"`
}

// 工具的几类。
const (
	KindRead      = "read"
	KindWrite     = "write"
	KindOverwrite = "overwrite"
	KindRun       = "run"
)

// 后台任务、子 agent 和等人。
type (
	Tasked struct {
		Task string  `json:"task"`
		Call *string `json:"call" doc:"由哪次工具调用转来"`
		Kind string  `json:"kind" doc:"shell、agent 或 other"`
		// Outcome 只在结束时有。
		Outcome *Outcome `json:"outcome,omitzero" doc:"只在 task.end"`
	}
	Acted struct {
		Kind    *string  `json:"kind" doc:"子 agent 的类型"`
		Parent  *string  `json:"parent" doc:"上级子 agent，直接属于主 agent 时是 main，不知道为 null"`
		Outcome *Outcome `json:"outcome,omitzero" doc:"只在 actor.end"`
		Again   bool     `json:"again,omitzero"`
	}
	Waiting struct {
		For  string  `json:"for" doc:"permission 等批准，answer 等回答"`
		Tool *string `json:"tool"`
	}
)

// By 的几种。
const (
	ByUser    = "user"
	BySay     = "say"
	ByTask    = "task"
	ByUnknown = "unknown"
)

// Said 是一句话走到了哪一步。内容不在里面，用 messages 查。
type Said struct {
	Message   string  `json:"message" doc:"这句话的编号"`
	From      string  `json:"from" doc:"谁送的"`
	Key       *string `json:"key"`
	Need      string  `json:"need" doc:"read 或 act"`
	State     string  `json:"state" doc:"waiting、sending、delivered、unsure 或 dropped"`
	Via       *string `json:"via" doc:"从哪条路送的：text 附话，continue 接着做，wake 叫醒，interrupt 停下再说"`
	Reason    *string `json:"reason" doc:"为什么丢弃或没送成，固定代码"`
	Attempt   string  `json:"attempt,omitzero" doc:"宿主收下的是哪次发送"`
	Offered   int64   `json:"offered_at,omitzero" doc:"当次开始发送的 Unix 毫秒"`
	Recipient string  `json:"recipient_repo,omitzero" doc:"收话一侧的公共 git 目录"`
}

// Replied 是插件直接附在 hook 答复里的话，正文仍从触发事件的 why 里查。
type Replied struct {
	Hook     string   `json:"hook" doc:"宿主的回调名"`
	Via      string   `json:"via" doc:"text 附话或 continue 接着做"`
	Offered  int64    `json:"offered_at" doc:"开始交给宿主的 Unix 毫秒"`
	Triggers []uint64 `json:"triggers" doc:"贡献附话的事件编号"`
}

// Checked 是送之前问发送者的。
type Checked struct {
	Message string  `json:"message"`
	Key     *string `json:"key"`
	Text    string  `json:"text" doc:"原来要送的内容"`
}

// Fired 对应一次到点。Due 是原定的时刻，事件的 At 是实际发出时刻。
type Fired struct {
	ID  string `json:"id"`
	Due int64  `json:"due"`
}

// Info 说明一类事件。
type Info struct {
	Type  Type
	About string
	Data  any
}

// All 是全部事件，解码、格式说明和文档都从这里来。
var All = []Info{
	{SessionStart, "会话新开、续开，或压缩后重新开始", Started{}},
	{SessionIdle, "会话停下来了", Idled{}},
	{SessionLimit, "因额度、限流或欠费停下", Limited{}},
	{SessionEnd, "会话结束", Ended{}},
	{TurnStart, "用户发来一次请求，或会话被叫醒", Asked{}},
	{TurnAdd, "这一轮中途又来了一句话", Asked{}},
	{TurnStep, "模型即将再被调用一次", Step{}},
	{TurnEnd, "这一轮要停下", Turned{}},
	{ToolAsk, "工具要执行，还没决定放不放行", Tool{}},
	{ToolStart, "已放行，马上执行", Tool{}},
	{ToolEnd, "工具执行完", Tool{}},
	{TaskStart, "一个工具转到后台", Tasked{}},
	{TaskEnd, "后台任务结束", Tasked{}},
	{ActorStart, "子 agent 开始", Acted{}},
	{ActorEnd, "子 agent 要停下", Acted{}},
	{UserWait, "会话停在那里等人", Waiting{}},
	{TimerFired, "定的时间到了", Fired{}},
	{MessageSent, "收下了一句话", Said{}},
	{MessageWaiting, "没送成，接着等", Said{}},
	{MessageDelivered, "宿主收下了", Said{}},
	{MessageUnsure, "送出去没有回音", Said{}},
	{MessageDropped, "不送了", Said{}},
	{MessageCheck, "马上要送，还要不要。只问说话的那一家", Checked{}},
	{HookReplied, "写给宿主的 hook 答复里有插件当场附的话", Replied{}},
}

// Known 看是不是底座自己的事件名。
func Known(t Type) bool {
	return slices.ContainsFunc(All, func(i Info) bool { return i.Type == t })
}

// Encode 写成一行。
func (e *Event) Encode() ([]byte, error) { return json.Marshal(e) }

// With 写成一行，带上要的大块内容。要了却没有的写 null。
func (e *Event) With(want []string) ([]byte, error) {
	if len(want) == 0 {
		return e.Encode()
	}
	with := map[string]*string{}
	for _, name := range want {
		with[name] = map[string]*string{
			"input": e.Big.Input, "output": e.Big.Output, "prompt": e.Big.Prompt, "reply": e.Big.Reply,
		}[name]
	}
	return json.Marshal(struct {
		*Event
		With map[string]*string `json:"with"`
	}{e, with}, json.Deterministic(true))
}

// Decode 读回一条事件，Data 是对应的类型。不认识的事件留着原样。
func Decode(line []byte) (*Event, error) {
	var raw struct {
		Type Type `json:"type"`
	}
	if err := json.Unmarshal(line, &raw); err != nil {
		return nil, kit.Errorf("event", "事件读不出来：%v", err)
	}
	e := &Event{}
	var into reflect.Value
	for _, i := range All {
		if i.Type == raw.Type {
			into = reflect.New(reflect.TypeOf(i.Data))
			e.Data = into.Interface()
		}
	}
	if err := json.Unmarshal(line, e); err != nil {
		return nil, kit.Errorf("event", "事件读不出来：%v", err)
	}
	if into.IsValid() {
		e.Data = into.Elem().Interface()
	}
	return e, nil
}

// Tool 取出工具内容，不是工具事件时是 nil。
func (e *Event) Tool() *Tool {
	if t, ok := e.Data.(Tool); ok {
		return &t
	}
	return nil
}

// Ptr 给一个值的指针。
func Ptr[T any](v T) *T { return &v }
