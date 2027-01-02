// Package host 是各家宿主适配器要给什么。它只依赖 event，不知道底座怎样用这些内容。
package host

import "github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"

// Host 是一家宿主：把它的原始内容翻成事件，把回答翻成它的格式。只做翻译，不做决定。
type Host interface {
	Name() string
	// Private 判断变量是否只属于本次会话。服务保留配置目录，去掉会话身份。
	Private(name string) bool
	// Read 把一次 hook 翻成事件。这次没什么可报的给 nil。
	Read(raw []byte, env map[string]string) (*Report, error)
	// Write 把合并好的回答翻回去，空的表示什么都不说。
	Write(r *Report, a Answer) ([]byte, error)
	// Scrub 去掉用户原话、模型的话和文件内容，留下能当测试样例的部分。
	Scrub(raw []byte) ([]byte, error)
	// Hooks 是要在这家登记哪些 hook。
	Hooks() []string
}

// Report 是一次 hook 说了什么。事件里只填宿主知道的，编号、时间、仓库这些由底座填。
type Report struct {
	Hook    string // 宿主自己的 hook 名
	Session string // 宿主自己的会话号，不带宿主名
	PID     int    // 宿主进程，不知道是 0
	Switch  bool   // 宿主明确在同一进程里换了主会话
	Cwd     string
	Model   *string
	Turn    *string
	Actor   *string
	Events  []*event.Event
	Big     event.Big
	// ActorWorker 是宿主确认的子线程命令行身份，和父会话的送话身份分开。
	ActorWorker string
	// Settled 是这一批里已经有结果的工具调用。没报过结束的由底座补上。
	Settled []string
	// Running 是还在后台跑的任务，nil 表示宿主没说。
	Running []string
	// Address 是从外面找到这个会话要用的，没有新的就不写。只在主 agent 的 hook 里给。
	Address Address
	// Halted 是这一轮被人或额度停下的，不该马上从外面叫醒它。
	Halted bool
	// Heard 是从底座自己的路送进去、这次又被宿主报回来的话。宿主把它混在用户原话里时不写。
	Heard string
	// Retool 换掉几项参数，给出重算的工具内容和整份新参数。只在 tool.ask 时有。
	Retool func(changes map[string]any) (event.Tool, map[string]any)
}

// Answer 是合并后要告诉宿主的。
type Answer struct {
	Text     string
	Deny     string
	Continue string
	Rewrite  map[string]any // 整份新参数
}
