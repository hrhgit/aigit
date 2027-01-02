package kit

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"path/filepath"
	"strconv"
)

// Peer 是长开插件和 agent 底座说话的一头。一条一条处理事件，
// 处理途中可以要底座做操作，这期间来的事件先留着。
type Peer struct {
	Repo string // 公共 git 目录

	in   *bufio.Reader
	out  io.Writer
	held [][]byte
	next uint64
}

// Ask 是底座给的一条事件。Answer 说它在等回答。
type Ask struct {
	Event  jsontext.Value
	Answer bool
}

// Say 是一句要送的话，写法同底座的 say 操作。底座收下就不会丢。
type Say struct {
	To    string  `json:"to"`
	Text  string  `json:"text"`
	Need  string  `json:"need"` // read 看看就行，act 要它动手
	When  []any   `json:"when"`
	Wake  bool    `json:"wake"`
	Actor *string `json:"actor,omitzero"`
	Key   string  `json:"key,omitzero"`
	// ID 相同的只收一次，崩溃后照原样重发不会多说。
	ID string `json:"id"`
}

// Said 是底座收下的一句话走到了哪一步。
type Said struct {
	ID    string  `json:"id"`
	To    string  `json:"to"`
	State string  `json:"state"`
	Key   *string `json:"key" kit:"nullable"`
	From  string  `json:"from"`
}

// Over 是不会再送的：已经收到，或者丢弃了。
func (s Said) Over() bool { return s.State == "delivered" || s.State == "dropped" }

type peerLine struct {
	Hello *struct {
		V    int    `json:"v"`
		Repo string `json:"repo"`
	} `json:"hello"`
	N       uint64         `json:"n" kit:"default"`
	Event   jsontext.Value `json:"event"`
	Answer  bool           `json:"answer" kit:"default"`
	ID      string         `json:"id" kit:"default"`
	OK      *bool          `json:"ok"`
	Error   string         `json:"error" kit:"default"`
	Message string         `json:"message" kit:"default"`
	Data    jsontext.Value `json:"data"`
}

// ServePeer 一直处理到标准输入到头。handle 给出回答，没意见是 nil，出错就告诉底座没处理成。
func ServePeer(in io.Reader, out io.Writer, handle func(*Peer, Ask) (reply any, err error)) error {
	p := &Peer{in: bufio.NewReader(in), out: out}
	for {
		line, err := p.line()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		var msg peerLine
		if err := Decode(line, &msg); err != nil {
			return err
		}
		switch {
		case msg.Hello != nil:
			if msg.Hello.V != 1 || !filepath.IsAbs(msg.Hello.Repo) {
				return Errorf("protocol", "长开插件需要 v1 和仓库路径")
			}
			p.Repo = msg.Hello.Repo
			continue
		case msg.ID != "":
			continue // 没人再等的结果
		case p.Repo == "" || msg.N == 0 || len(msg.Event) == 0:
			return Errorf("protocol", "事件没有编号，或者来在仓库路径之前")
		}
		answer := map[string]any{"n": msg.N}
		reply, err := handle(p, Ask{Event: msg.Event, Answer: msg.Answer})
		if err != nil {
			answer["error"] = err.Error()
		} else if reply != nil && msg.Answer {
			answer["reply"] = reply
		}
		if err := p.write(answer); err != nil {
			return err
		}
	}
}

func (p *Peer) line() ([]byte, error) {
	if len(p.held) > 0 {
		line := p.held[0]
		p.held = p.held[1:]
		return line, nil
	}
	return p.in.ReadBytes('\n')
}

func (p *Peer) write(value any) error {
	data, err := json.Marshal(value)
	if err == nil {
		_, err = p.out.Write(append(data, '\n'))
	}
	return err
}

// Call 要底座在 cwd 所在的仓库做一个操作，等它做完。底座拒绝时错误码照给。
func (p *Peer) Call(op, cwd string, args, into any) error {
	p.next++
	id := strconv.FormatUint(p.next, 10)
	if err := p.write(map[string]any{"op": op, "id": id, "cwd": cwd, "args": args}); err != nil {
		return err
	}
	for {
		line, err := p.in.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return Errorf("closing", "底座关掉了连接")
		}
		if err != nil {
			return err
		}
		var msg peerLine
		if err := Decode(line, &msg); err != nil {
			return err
		}
		if msg.ID != id {
			p.held = append(p.held, line)
			continue
		}
		if !Says(msg.OK) {
			return &Error{Code: msg.Error, Message: msg.Message}
		}
		if into == nil {
			return nil
		}
		return Decode(msg.Data, into)
	}
}

// Say 送一句话。收件会话底座没见过时错误码是 no_session。
func (p *Peer) Say(cwd string, say Say) error { return p.Call("say", cwd, say, nil) }

// Recall 按键撤回自己还没送出的话。
func (p *Peer) Recall(cwd, key string) error {
	return p.Call("recall", cwd, map[string]any{"key": key}, nil)
}

// Waiting 列出送给一个会话、还没送到的话。
func (p *Peer) Waiting(cwd, to string) ([]Said, error) {
	var got struct {
		Messages []Said `json:"messages"`
	}
	err := p.Call("messages", cwd, map[string]any{"to": to}, &got)
	return got.Messages, err
}

// Left 说一个会话是不是已经离开：结束了，或者底座没见过它。
func (p *Peer) Left(cwd, session string) (bool, error) {
	var got struct {
		Sessions []struct {
			Phase string `json:"phase"`
		} `json:"sessions"`
	}
	err := p.Call("sessions", cwd, map[string]any{"match": map[string]string{"session": session}}, &got)
	return len(got.Sessions) == 0, err
}
