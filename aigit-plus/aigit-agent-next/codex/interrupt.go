package codex

import (
	"bufio"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

// Interrupt 见接口。要连上实际在跑这个会话的 app-server，停下手上的一轮和它开的终端，再开新的一轮。
func (Host) Interrupt(ctx context.Context, to host.Target, text string) host.Receipt {
	home := to.Address["home"]
	if home == "" {
		return host.Refuse("这个 Codex 会话没有存会话记录，从外面找不到它")
	}
	c, err := (&net.Dialer{}).DialContext(ctx, "unix", control(home))
	if err != nil {
		return host.Refuse(fmt.Sprintf("连不上在跑这个会话的 Codex app-server：%v", err))
	}
	defer func() { _ = c.Close() }()
	if until, ok := ctx.Deadline(); ok {
		_ = c.SetDeadline(until)
	}
	s := &server{c: c, in: bufio.NewReader(c)}
	if err := s.stopTurn(to.Session, to.Address["transcript"]); err != nil {
		return host.Refuse(err.Error())
	}
	var started struct {
		Turn turn `json:"turn"`
	}
	err = s.call("turn/start", map[string]any{
		"threadId": to.Session, "input": []any{map[string]string{"type": "text", "text": text}},
	}, &started)
	if _, refused := errors.AsType[refusal](err); refused {
		return host.Refuse(fmt.Sprintf("旧的一轮已停下，新的没开成：%v", err))
	}
	if err != nil || started.Turn.ID == "" {
		return host.Receipt{Why: fmt.Sprintf("旧的一轮已停下，不知道新的开了没有：%v", err)}
	}
	return host.Receipt{Got: host.Took}
}

type turn struct {
	ID     string `json:"id"`
	Status string `json:"status"`
}

// server 是和 app-server 的一条连接，一问一答。
type server struct {
	c  net.Conn
	in *bufio.Reader
	id int
}

// refusal 是对方明确不答应，和连接断了不同。
type refusal string

func (r refusal) Error() string { return string(r) }

func (s *server) call(method string, params, into any) error {
	s.id++
	if err := s.send(map[string]any{"id": s.id, "method": method, "params": params}); err != nil {
		return fmt.Errorf("%s 没送出去：%w", method, err)
	}
	for {
		data, err := readMessage(s.c, s.in)
		if err != nil {
			return fmt.Errorf("%s 没有回音：%w", method, err)
		}
		var got struct {
			ID     *int           `json:"id"`
			Method string         `json:"method"`
			Result jsontext.Value `json:"result"`
			Error  *struct {
				Message string `json:"message"`
			} `json:"error"`
		}
		// 中间夹着别的通知，和对方问我们的。
		if json.Unmarshal(data, &got) != nil || got.ID == nil || *got.ID != s.id || got.Method != "" {
			continue
		}
		if got.Error != nil {
			return refusal(method + "：" + got.Error.Message)
		}
		if into == nil {
			return nil
		}
		return json.Unmarshal(got.Result, into)
	}
}

func (s *server) send(value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	return writeMessage(s.c, data)
}

func (s *server) latest(session string) (turn, error) {
	var list struct {
		Data []turn `json:"data"`
	}
	err := s.call("thread/turns/list", map[string]any{
		"threadId": session, "limit": 1, "sortDirection": "desc", "itemsView": "notLoaded",
	}, &list)
	if err != nil || len(list.Data) == 0 {
		return turn{}, err
	}
	return list.Data[0], nil
}

// stopTurn 停下手上的一轮，核实它真的停了。本来就没在跑也算停了。
func (s *server) stopTurn(session, transcript string) error {
	if err := handshake(s.c, s.in); err != nil {
		return err
	}
	if err := s.call("initialize", map[string]any{
		"clientInfo":   map[string]string{"name": "aigit-agent", "version": "1"},
		"capabilities": map[string]bool{"experimentalApi": true},
	}, nil); err != nil {
		return err
	}
	if err := s.send(map[string]string{"method": "initialized"}); err != nil {
		return err
	}
	now, err := s.latest(session)
	if err != nil || now.Status != "inProgress" {
		return err
	}
	if err := s.call("turn/interrupt", map[string]string{"threadId": session, "turnId": now.ID}, nil); err != nil {
		return err
	}
	after, err := s.latest(session)
	for range 20 {
		if err != nil || after.ID != now.ID || after.Status != "inProgress" {
			break
		}
		time.Sleep(50 * time.Millisecond)
		after, err = s.latest(session)
	}
	if err != nil {
		return err
	}
	if after.ID == now.ID && after.Status == "inProgress" {
		return errors.New("Codex 没有停下手上的一轮")
	}
	return s.stopTerminals(session, transcript, now.ID)
}

// stopTerminals 停下这一轮开的命令，回合停了它们可能还在跑。更早开的不动。
func (s *server) stopTerminals(session, transcript, turnID string) error {
	type terminal struct {
		Call    string `json:"itemId"`
		Process string `json:"processId"`
	}
	var open []terminal
	params := map[string]any{"threadId": session}
	for {
		var page struct {
			Data []terminal `json:"data"`
			Next *string    `json:"nextCursor"`
		}
		if err := s.call("thread/backgroundTerminals/list", params, &page); err != nil {
			return err
		}
		open = append(open, page.Data...)
		if page.Next == nil {
			break
		}
		params["cursor"] = *page.Next
	}
	if len(open) == 0 {
		return nil
	}
	calls, err := callsOf(transcript, turnID)
	if err != nil {
		return err
	}
	for _, t := range open {
		if !calls[t.Call] {
			continue
		}
		var got struct {
			Done bool `json:"terminated"`
		}
		err := s.call("thread/backgroundTerminals/terminate", map[string]string{"threadId": session, "processId": t.Process}, &got)
		if err != nil {
			return err
		}
		if !got.Done {
			return errors.New("Codex 没有停下这一轮开的命令")
		}
	}
	return nil
}

// callsOf 从会话记录末尾往回找这一轮里的工具调用。
func callsOf(transcript, turnID string) (map[string]bool, error) {
	calls := map[string]bool{}
	found := false
	err := host.Backwards(transcript, func(raw []byte) bool {
		var row struct {
			Type    string `json:"type"`
			Payload struct {
				Type string `json:"type"`
				Turn string `json:"turn_id"`
				Call string `json:"call_id"`
			} `json:"payload"`
		}
		if json.Unmarshal(raw, &row) != nil {
			return true
		}
		switch {
		case row.Type == "event_msg" && row.Payload.Type == "task_started":
			found = row.Payload.Turn == turnID
			return false
		case row.Type == "response_item" && row.Payload.Call != "":
			calls[row.Payload.Call] = true
		}
		return true
	})
	if err == nil && !found {
		err = errors.New("会话记录里找不到这一轮从哪开始，没法确认哪些命令是它开的")
	}
	return calls, err
}
