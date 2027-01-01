// aigit-overlap 是长开插件的样板：一个会话要改的文件，别的会话十分钟内刚改过，就当场告诉它，
// 也给先改的那个留一句话，等它再碰这个文件时看到。
//
// 只用标准库，和底座经标准输入输出说话，一行一个 JSON，格式见 docs/plan-agent/interface.md。
package main

import (
	"bufio"
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"time"
)

const (
	name   = "overlap"
	recent = 10 * time.Minute
)

// 要听的两种事件：写完了，和正要写。
var listens = []string{
	`{"v":1,"match":{"type":"tool.end","kind":"write","ok":true}}`,
	`{"v":1,"match":{"type":"tool.ask","kind":"write"},"answer":true}`,
}

// down 是底座写来的一行，只列用得到的。
type down struct {
	N      uint64 `json:"n"`
	Event  *event `json:"event"`
	Answer bool   `json:"answer"` // 底座在等回答

	// 自己要的一个操作的结果。
	ID      string `json:"id"`
	OK      bool   `json:"ok"`
	Message string `json:"message"`
}

type event struct {
	Session string `json:"session"`
	Dir     string `json:"dir"`
	Data    struct {
		Writes []string `json:"writes"`
	} `json:"data"`
}

// up 是写回底座的一行：处理完一条事件，或要它做一个操作。
type up struct {
	N     uint64         `json:"n,omitzero"`
	Reply map[string]any `json:"reply,omitzero"`
	Op    string         `json:"op,omitzero"`
	ID    string         `json:"id,omitzero"`
	Cwd   string         `json:"cwd,omitzero"`
	Args  map[string]any `json:"args,omitzero"`
}

func main() {
	do := ""
	if len(os.Args) == 2 {
		do = os.Args[1]
	}
	var err error
	switch do {
	case "install":
		err = install()
	case "uninstall":
		err = uninstall()
	case "agent-serve":
		err = serve()
	default:
		err = fmt.Errorf("用法：aigit-%s install|uninstall|agent-serve", name)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

// install 在当前仓库登记：程序在哪、听什么、一直开着。
func install() error {
	if err := uninstall(); err != nil {
		return err
	}
	self, err := os.Executable()
	if err != nil {
		return err
	}
	sets := [][]string{{"aigit." + name + ".program", self}, {"aigit-agent.run." + name, "serve"}}
	for _, listen := range listens {
		sets = append(sets, []string{"--add", "aigit-agent.on." + name, listen})
	}
	for _, set := range sets {
		if out, err := exec.Command("git", append([]string{"config"}, set...)...).CombinedOutput(); err != nil {
			return fmt.Errorf("登记不上：%w %s", err, out)
		}
	}
	return nil
}

func uninstall() error {
	for _, key := range []string{"aigit-agent.on." + name, "aigit-agent.run." + name, "aigit." + name + ".program"} {
		// 5 是本来就没有。
		if err := exec.Command("git", "config", "--unset-all", key).Run(); err != nil {
			if code, ok := err.(*exec.ExitError); !ok || code.ExitCode() != 5 {
				return fmt.Errorf("撤不掉 %s：%w", key, err)
			}
		}
	}
	return nil
}

// write 是一次写入。
type write struct {
	session string
	at      time.Time
}

// serve 一行一行收，直到底座关掉标准输入。
func serve() error {
	last := map[string][]write{} // 目录和路径 → 各会话最近一次写它
	asked := 0
	in := bufio.NewScanner(os.Stdin)
	in.Buffer(nil, 16<<20)
	for in.Scan() {
		var d down
		if err := json.Unmarshal(in.Bytes(), &d); err != nil {
			return err
		}
		switch {
		case d.ID != "":
			if !d.OK {
				fmt.Fprintln(os.Stderr, "话没留成：", d.Message)
			}
		case d.Event != nil:
			reply := up{N: d.N}
			for _, path := range d.Event.Data.Writes {
				key, now := d.Event.Dir+"\n"+path, time.Now()
				last[key] = slices.DeleteFunc(last[key], func(w write) bool { return now.Sub(w.at) > recent || !d.Answer && w.session == d.Event.Session })
				if !d.Answer {
					last[key] = append(last[key], write{d.Event.Session, now})
					continue
				}
				var others []string
				for _, w := range last[key] {
					if w.session == d.Event.Session {
						continue
					}
					others = append(others, w.session)
					asked++
					if err := send(up{Op: "say", ID: strconv.Itoa(asked), Cwd: d.Event.Dir, Args: map[string]any{
						"to": w.session, "text": fmt.Sprintf("%s 也在改 %s，接着改之前先重新读一遍。", d.Event.Session, path),
						"when": map[string]any{"path": path}, "need": "read", "key": path,
					}}); err != nil {
						return err
					}
				}
				if len(others) > 0 {
					reply.Reply = map[string]any{"text": fmt.Sprintf("%s 刚被 %s 改过，先重新读一遍再改。", path, strings.Join(others, "、"))}
				}
			}
			// 每条事件都要回一行，没意见就只回编号。
			if err := send(reply); err != nil {
				return err
			}
		}
	}
	return in.Err()
}

func send(u up) error {
	line, err := json.Marshal(u)
	if err != nil {
		return err
	}
	_, err = os.Stdout.Write(append(line, '\n'))
	return err
}
