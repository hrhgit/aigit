package wire

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"time"
)

// Ask 交上一次 hook，等到回答。没办成时 why 是 WhyLost 或 WhySilent。
// 插件可以慢慢回答：没回音时另开一条连接问，还在办就接着等。
func (h Home) Ask(c *Conn, req Request, hook Hook, raw []byte) (reply *Reply, why string) {
	defer func() { _ = c.Close() }()
	args, err := json.Marshal(hook)
	if err != nil {
		return nil, WhyLost
	}
	req.Args = args
	got := make(chan *Reply, 1)
	go func() {
		defer close(got)
		var reply Reply
		if c.Send(req, raw) == nil && c.Receive(&reply) == nil {
			got <- &reply
		}
	}()
	for {
		select {
		case reply := <-got:
			if reply == nil {
				return nil, WhyLost
			}
			return reply, ""
		case <-time.After(Silence):
			if !h.Alive(req.ID) {
				return nil, WhySilent
			}
		}
	}
}

// Pong 说一次 hook 走到哪了。
type Pong struct {
	Asking bool  `json:"asking"` // 在等插件回答
	MS     int64 `json:"ms"`     // 在这一步多久了
}

// Alive 问服务还在不在办这件事。等插件回答不算卡住，自己一步走了太久就算。
func (h Home) Alive(id string) bool {
	c, err := h.Dial(Silence)
	if err != nil {
		return false
	}
	defer func() { _ = c.Close() }()
	_ = c.SetDeadline(time.Now().Add(Silence))
	var reply Reply
	var pong Pong
	return c.Send(Request{V: Version, Op: "ping", ID: id, Args: jsontext.Value("{}")}, nil) == nil &&
		c.Receive(&reply) == nil && json.Unmarshal(reply.Data, &pong) == nil &&
		(pong.Asking || pong.MS < Silence.Milliseconds())
}
