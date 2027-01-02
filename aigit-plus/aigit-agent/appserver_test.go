package main

import (
	"bufio"
	"encoding/binary"
	"encoding/json/v2"
	"io"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

// appServer 在假的 Codex 旁边开一个 app-server：一轮在跑，开着两个命令，其中一个是更早的一轮开的。
// 给出收到过的请求。
func (r *rig) appServer() func() []string {
	dir := filepath.Join(r.base, "codex", "app-server-control")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		r.t.Fatal(err)
	}
	r.remember(payload{"type": "event_msg", "payload": payload{"type": "task_started", "turn_id": "t1"}})
	r.remember(payload{"type": "response_item", "payload": payload{"type": "function_call", "call_id": "mine"}})
	var asked []string
	status := "inProgress"
	r.listen("unix", filepath.Join(dir, "app-server-control.sock"), func(c net.Conn) {
		in := bufio.NewReader(c)
		for {
			line, err := in.ReadString('\n')
			if err != nil {
				return
			}
			if line == "\r\n" {
				break
			}
		}
		_, _ = io.WriteString(c, "HTTP/1.1 101 Switching Protocols\r\n\r\n")
		for {
			data, err := readMasked(in)
			if err != nil {
				return
			}
			var q struct {
				ID     *int
				Method string
				Params struct {
					TurnID, ProcessID string
					Input             []struct{ Text string }
				}
			}
			if json.Unmarshal(data, &q, json.MatchCaseInsensitiveNames(true)) != nil || q.ID == nil {
				continue
			}
			r.mu.Lock()
			asked = append(asked, strings.TrimSpace(q.Method+" "+q.Params.TurnID+q.Params.ProcessID))
			r.mu.Unlock()
			var result any = payload{}
			switch q.Method {
			case "thread/turns/list":
				result = payload{"data": []payload{{"id": "t1", "status": status}}}
			case "turn/interrupt":
				status = "interrupted"
			case "thread/backgroundTerminals/list":
				result = payload{"data": []payload{{"itemId": "mine", "processId": "11"}, {"itemId": "older", "processId": "22"}}, "nextCursor": nil}
			case "thread/backgroundTerminals/terminate":
				result = payload{"terminated": true}
			case "turn/start":
				r.take(q.Params.Input[0].Text)
				result = payload{"turn": payload{"id": "t2", "status": "inProgress"}}
			}
			_ = writePlain(c, payload{"method": "something/else"})
			_ = writePlain(c, payload{"id": q.ID, "result": result})
		}
	})
	return func() []string {
		r.mu.Lock()
		defer r.mu.Unlock()
		return slices.Clone(asked)
	}
}

func readMasked(in io.Reader) ([]byte, error) {
	var head [2]byte
	if _, err := io.ReadFull(in, head[:]); err != nil {
		return nil, err
	}
	size := int(head[1] & 0x7f)
	if size == 126 {
		var long [2]byte
		if _, err := io.ReadFull(in, long[:]); err != nil {
			return nil, err
		}
		size = int(binary.BigEndian.Uint16(long[:]))
	}
	var mask [4]byte
	if _, err := io.ReadFull(in, mask[:]); err != nil {
		return nil, err
	}
	data := make([]byte, size)
	_, err := io.ReadFull(in, data)
	for i := range data {
		data[i] ^= mask[i%4]
	}
	return data, err
}

func writePlain(c io.Writer, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	head := []byte{0x81, byte(len(data))}
	if len(data) > 125 {
		head = binary.BigEndian.AppendUint16([]byte{0x81, 126}, uint16(len(data)))
	}
	_, err = c.Write(append(head, data...))
	return err
}

// 停下一轮时，连它开的命令一起停，更早开的不动。
func TestCodexInterruptStopsItsCommands(t *testing.T) {
	t.Parallel()
	r := newRig(t, "codex")
	r.begin()
	asked := r.appServer()
	m := r.say("停", "--when", "interrupt")
	r.becomes(m.ID, "delivered", "")
	got := strings.Join(asked(), "，")
	want := "initialize，thread/turns/list，turn/interrupt t1，thread/turns/list，thread/backgroundTerminals/list，thread/backgroundTerminals/terminate 11，turn/start"
	if got != want {
		t.Errorf("问的是 %s", got)
	}
}
