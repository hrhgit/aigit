package crash

import (
	"encoding/json/v2"
	"os"
	"strconv"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Run 是正在跑的服务留下的标记，正常退出时擦掉。
type Run struct {
	PID     int      `json:"pid"`
	Version string   `json:"version"`
	Started int64    `json:"started"`
	LogAt   int64    `json:"log_at"` // 从 serve.log 的哪里开始是这一次的
	Dirs    []string `json:"dirs"`   // 用过的仓库
}

// Running 读标记。没有在跑时是 nil。
func Running(h wire.Home) *Run {
	data, err := os.ReadFile(h.Path("run.json"))
	if err != nil {
		return nil
	}
	var run Run
	if json.Unmarshal(data, &run) != nil {
		return nil
	}
	return &run
}

// SaveRun 写标记。
func SaveRun(h wire.Home, run Run) error {
	data, err := json.Marshal(run)
	if err != nil {
		return err
	}
	return kit.WriteAtomic(h.Path("run.json"), data)
}

// SaveHung 记下这个底座是因为卡住才被结束的。
func SaveHung(h wire.Home, pid int) error {
	return kit.WriteAtomic(h.Path("hung"), []byte(strconv.Itoa(pid)))
}

// hung 是最近一个因为卡住被结束的底座。
func hung(h wire.Home) int {
	data, err := os.ReadFile(h.Path("hung"))
	if err != nil {
		return 0
	}
	pid, _ := strconv.Atoi(string(data))
	return pid
}
