// Package pipe 是底座和一直开着的程序之间怎样说话：标准输入输出，一行一个 JSON。
// 长开的插件和脚本进程说的是同一种，脚本进程只多出装载规则这几项。
package pipe

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
)

// Version 是这种说法的版本，写在第一行里。
const Version = 1

// Hello 是启动后的第一行。
type Hello struct {
	V    int    `json:"v"`
	Repo string `json:"repo,omitzero"` // 为哪个仓库起的
	Dir  string `json:"dir,omitzero"`
}

// Down 是底座写出去的一行。
type Down struct {
	Flow  *Replay `json:"flow,omitzero"`
	Hello *Hello  `json:"hello,omitzero"`

	// 一条事件，或装载一个规则文件。都要用同一个 N 回一行。
	N      uint64         `json:"n,omitzero"`
	Event  jsontext.Value `json:"event,omitzero"`
	Answer bool           `json:"answer,omitzero"` // agent 在等它的回答
	Rule   *Rule          `json:"rule,omitzero"`
	Load   *Load          `json:"load,omitzero"`
	Drop   string         `json:"drop,omitzero"` // 不再要这个规则文件

	// 一个操作的结果，样子和命令行的 --json 一样。
	ID      string         `json:"id,omitzero"`
	OK      *bool          `json:"ok,omitzero"`
	Error   string         `json:"error,omitzero"`
	Message string         `json:"message,omitzero"`
	Data    jsontext.Value `json:"data,omitzero"`
}

// Up 是写回底座的一行。
type Up struct {
	// 处理完一条事件。Error 是没处理成的原因。
	N     uint64         `json:"n,omitzero"`
	Reply jsontext.Value `json:"reply,omitzero"`
	Error string         `json:"error,omitzero"`

	// 要底座做一个操作，用 ID 认结果。Cwd 决定是哪个仓库。
	Op   string         `json:"op,omitzero"`
	ID   string         `json:"id,omitzero"`
	Cwd  string         `json:"cwd,omitzero"`
	Args jsontext.Value `json:"args,omitzero"`

	// 下面几项只有脚本进程用。
	Steps    []Action `json:"steps,omitzero"`
	Finished bool     `json:"finished,omitzero"`
	File     string   `json:"file,omitzero"` // 哪个规则文件
	Loaded   *Loaded  `json:"loaded,omitzero"`
	State    []Set    `json:"state,omitzero"` // 随回答一起存下
	Log      string   `json:"log,omitzero"`
	Fatal    string   `json:"fatal,omitzero"` // 马上要退出了，是 N 这次运行害的
}

// Rule 指一个规则文件里的第几条，从 0 数。
type Rule struct {
	File string `json:"file"`
	At   int    `json:"at"`
}

// Load 是一个规则文件和它旁边能引用的文件。
type Load struct {
	File  string            `json:"file"`  // 全机唯一的编号
	Name  string            `json:"name"`  // 送话时写的名字
	Main  string            `json:"main"`  // 从哪个文件开始
	Files map[string]string `json:"files"` // 路径相对规则目录
	Repo  string            `json:"repo"`
	Dir   string            `json:"dir"`
	// Config 是它的设置在 git 配置里的开头。
	Config string   `json:"config"`
	Ops    []string `json:"ops"` // 能用哪些操作
	// Dry 是只看会做什么：运行命令也交给底座，由它记下来。
	Dry bool `json:"dry,omitzero" kit:"default"`
}

// Loaded 是装载的结果。
type Loaded struct {
	Rules []Listen `json:"rules"`
	Used  []string `json:"used"` // 用到了哪些文件
	Error string   `json:"error,omitzero"`
}

// Listen 是一条规则在听什么。
type Listen struct {
	Flow    string         `json:"flow,omitzero"`
	Name    string         `json:"name,omitzero"`
	Line    int            `json:"line"`
	Match   jsontext.Value `json:"match"`
	Answer  bool           `json:"answer,omitzero"`
	Timeout float64        `json:"timeout,omitzero"`
	Want    []string       `json:"want,omitzero"`
	Nested  bool           `json:"nested,omitzero"`
}

// Set 是改一个记着的值。Of 是会话，空的是整个仓库。Value 是 null 时删掉。
type Set struct {
	Of    string         `json:"of,omitzero"`
	Key   string         `json:"key"`
	Value jsontext.Value `json:"value"`
}

// MaxLine 是一行最长多少，再长当作坏了。
const MaxLine = 16 << 20

// Lines 一行一行读，直到读完或出错。
func Lines(from io.Reader, each func(line []byte)) error {
	in := bufio.NewScanner(from)
	in.Buffer(make([]byte, 64<<10), MaxLine)
	for in.Scan() {
		if line := in.Bytes(); len(line) > 0 {
			each(line)
		}
	}
	return in.Err()
}

// Line 写成一行。
func Line(value any) ([]byte, error) {
	data, err := json.Marshal(value, json.Deterministic(true))
	return append(data, '\n'), err
}
