// aigit-autoland 根据新底座的事件决定何时记版本、占目录和申请落地。
package main

import "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"

var plugin = kit.PeerPlugin[event]{
	Name:  "autoland",
	About: "按工具、后台任务和回合进度记版本、占目录和落地",
	Listen: `{"v":1,"match":{"type":["tool.start","tool.end","task.*","actor.*","turn.start","turn.end","session.end",` +
		`"timer.fired","aigit.landed","aigit.noop","aigit.rejected","aigit.canceled","aigit.reverted"]},"answer":true}`,
	Handle: receive,

	BeforeRun: beforeRun,
}

func main() { plugin.Status = showAlarms; plugin.Main() }

type event struct {
	kit.PeerEvent
	Cause *string `json:"cause"`
}

// 有回答能力的事件在宿主返回前处理。底座按顺序补发只听的事件，
// 当前连接丢失时重问，事件 id 不变。要说的话都经 say 送，所以从不直接回答。
func receive(p *kit.Peer, e *event) (any, error) {
	if e.Late {
		return nil, nil
	}
	return nil, handle(p, *e)
}
