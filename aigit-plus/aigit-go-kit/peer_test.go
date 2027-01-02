package kit

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"slices"
	"strings"
	"testing"
)

// 底座那头的话事先排好：插件第 n 次做的操作编号就是 n。
func servePeer(t *testing.T, lines []string, handle func(*Peer, Ask) (any, error)) ([]map[string]any, error) {
	t.Helper()
	var out bytes.Buffer
	err := ServePeer(strings.NewReader(strings.Join(lines, "\n")+"\n"), &out, handle)
	var wrote []map[string]any
	for line := range strings.Lines(out.String()) {
		var msg map[string]any
		if err := json.Unmarshal([]byte(line), &msg); err != nil {
			t.Fatal(err)
		}
		wrote = append(wrote, msg)
	}
	return wrote, err
}

const peerHello = `{"hello":{"v":1,"repo":"/w/.git"}}`

func TestServePeer(t *testing.T) {
	var seen []string
	wrote, err := servePeer(t, []string{
		peerHello,
		`{"n":7,"event":{"id":"a"},"answer":true}`,
		`{"n":8,"event":{"id":"b"}}`, // 第一条还在处理，正等操作的结果
		`{"id":"1","ok":false,"error":"no_session","message":"没有会话"}`,
		`{"id":"2","ok":true,"data":{"messages":[{"id":"m","to":"claude/x","state":"waiting","key":null,"from":"demo"}]}}`,
		`{"id":"9","ok":true,"data":{}}`,
		`{"n":9,"event":{"id":"c"},"answer":true}`,
	}, func(p *Peer, ask Ask) (any, error) {
		var event struct {
			ID string `json:"id"`
		}
		if err := Decode(ask.Event, &event); err != nil {
			return nil, err
		}
		seen = append(seen, event.ID)
		switch event.ID {
		case "a":
			if err := p.Say("/w", Say{To: "claude/x", Text: "话", Need: "read", When: []any{"next"}, ID: "s"}); !IsCode(err, "no_session") {
				t.Errorf("底座的错误码要照给：%v", err)
			}
			said, err := p.Waiting("/w", "claude/x")
			if err != nil || len(said) != 1 || said[0].Over() || said[0].Key != nil || p.Repo != "/w/.git" {
				t.Errorf("%v %v %s", said, err, p.Repo)
			}
			return map[string]any{"text": "好"}, nil
		case "b":
			return map[string]any{"text": "没人等"}, nil
		}
		return nil, errors.New("坏了")
	})
	if err != nil || !slices.Equal(seen, []string{"a", "b", "c"}) {
		t.Fatalf("%v %v", seen, err)
	}
	if len(wrote) != 5 {
		t.Fatalf("%v", wrote)
	}
	if wrote[0]["op"] != "say" || wrote[1]["op"] != "messages" {
		t.Errorf("%v", wrote[:2])
	}
	if a := wrote[2]; a["n"] != 7.0 || a["reply"] == nil {
		t.Errorf("等回答的要给回答：%v", a)
	}
	if b := wrote[3]; b["n"] != 8.0 || b["reply"] != nil || b["error"] != nil {
		t.Errorf("没人等的只回一声：%v", b)
	}
	if c := wrote[4]; c["n"] != 9.0 || c["error"] != "坏了" {
		t.Errorf("没处理成要说出来，底座才会重发：%v", c)
	}
}

// 正等着操作的结果时底座关了：操作做没做成不知道，不能当成做成了。
func TestPeerClosed(t *testing.T) {
	var got error
	_, err := servePeer(t, []string{peerHello, `{"n":1,"event":{}}`}, func(p *Peer, _ Ask) (any, error) {
		got = p.Recall("/w", "k")
		return nil, got
	})
	if err != nil || !IsCode(got, "closing") {
		t.Fatalf("%v %v", got, err)
	}
	if _, err := servePeer(t, []string{`{"n":1,"event":{}}`}, nil); !IsCode(err, "protocol") {
		t.Fatalf("没给仓库路径就来事件：%v", err)
	}
}
