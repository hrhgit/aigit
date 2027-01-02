// aigit-notice 只回答等得到结果的事件。写之前取证，写完才附话。
package main

import (
	"errors"
	"slices"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var plugin = kit.PeerPlugin[event]{
	Name:   "notice",
	About:  "把核对过的事实附在这次操作的结果里",
	Listen: `{"v":1,"match":{"type":["session.start","turn.start","tool.start","tool.end","turn.step","turn.end","actor.end"]},"answer":true,"want":["output"]}`,
	Handle: receive,
}

func main() { plugin.Main() }

type fields = map[string]any

type event struct {
	kit.PeerEvent
	At   int64    `json:"at"`
	Cwd  string   `json:"cwd"`
	Can  []string `json:"can"`
	With *struct {
		Output *string `json:"output"`
	} `json:"with"`
}
type tool struct {
	Call       *string   `json:"call" kit:"nullable"`
	Command    *string   `json:"command" kit:"nullable"`
	Kind       []string  `json:"kind"`
	Reads      []read    `json:"reads"`
	Writes     *[]string `json:"writes" kit:"nullable"`
	OK         *bool     `json:"ok"`
	Background *bool     `json:"background"`
}
type read struct {
	Path   string `json:"path"`
	From   int    `json:"from" kit:"default"`
	To     int    `json:"to" kit:"default"`
	Search bool   `json:"search" kit:"default"`
}

func (e *event) has(can string) bool { return slices.Contains(e.Can, can) }

func receive(p *kit.Peer, e *event) (any, error) {
	if e.ID == "" {
		return nil, kit.Errorf("protocol", "事件的版本、编号或仓库不对")
	}
	if e.Late || e.Inferred {
		return nil, nil
	}
	// 改错地方的提示经 say 送，这一次接不住就由底座留着，和当场附话的互不影响。
	strayed := strayed(p, e)
	reply, err := handle(e)
	if err = errors.Join(strayed, err); err != nil || reply == nil {
		return nil, err
	}
	return reply, nil
}
