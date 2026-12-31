package multi

import (
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"maps"
	"slices"
	"strings"
	"testing"
	"unicode"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 消息属于独立提供方。把消息样例作为分块负载往返，核对目录只在测试中做。
type messageState struct {
	Format   uint32 `json:"format"`
	Clock    uint64 `json:"clock"`
	Messages map[string]struct {
		ID    string `json:"id"`
		Clock uint64 `json:"clock"`
		From  string `json:"from_machine"`
		To    string `json:"to_machine"`
		Body  string `json:"body"`
	} `json:"messages"`
}

func (state messageState) valid() bool {
	if state.Format != 1 {
		return false
	}
	for id, m := range state.Messages {
		if m.ID != id || id != fmt.Sprintf("%s:%d", m.From, m.Clock) || m.From == "" || m.To == "" || m.Clock == 0 || m.Clock > state.Clock {
			return false
		}
	}
	return true
}

type sessionReport struct {
	Seen     int64 `json:"seen_at"`
	Sessions []struct {
		Agent   string  `json:"agent"`
		Session string  `json:"session"`
		Dir     string  `json:"dir"`
		Idle    *int64  `json:"idle_since"`
		Title   *string `json:"title,omitzero"`
	} `json:"sessions"`
}

type turnReport struct {
	Seen  int64 `json:"seen_at"`
	Turns []struct {
		Agent    string  `json:"agent"`
		Session  string  `json:"session"`
		Start    uint64  `json:"start"`
		End      *uint64 `json:"end"`
		State    string  `json:"state"`
		Text     *string `json:"text,omitzero"`
		Reply    *string `json:"reply,omitzero"`
		TextCut  *bool   `json:"text_cut,omitzero"`
		ReplyCut *bool   `json:"reply_cut,omitzero"`
		Dir      *string `json:"dir,omitzero"`
		Last     *uint64 `json:"last_seen,omitzero"`
	} `json:"turns"`
}

func report(extension string, data jsontext.Value) (any, bool) {
	switch extension {
	case "sessions":
		var snapshot sessionReport
		if kit.Decode(data, &snapshot) != nil || snapshot.Seen <= 0 {
			return nil, false
		}
		for _, s := range snapshot.Sessions {
			if s.Agent == "" || s.Session == "" || s.Dir == "" {
				return nil, false
			}
		}
		return snapshot, true
	case "turns":
		var snapshot turnReport
		if kit.Decode(data, &snapshot) != nil || snapshot.Seen <= 0 {
			return nil, false
		}
		for _, turn := range snapshot.Turns {
			if turn.Agent == "" || turn.Session == "" || !slices.Contains([]string{"running", "waiting", "done", "failed", "lost"}, turn.State) {
				return nil, false
			}
		}
		return snapshot, true
	case "default_agents":
		var snapshot struct {
			Seen  int64   `json:"seen_at"`
			Agent *string `json:"agent"`
		}
		if kit.Decode(data, &snapshot) != nil || snapshot.Seen <= 0 {
			return nil, false
		}
		a := snapshot.Agent
		return nil, a == nil || *a != "" && !strings.Contains(*a, "/") && strings.IndexFunc(*a, unicode.IsSpace) < 0
	case "capabilities":
		var snapshot struct {
			Seen   int64 `json:"seen_at"`
			Agents map[string]struct {
				Models  []string `json:"models" kit:"optional"`
				Efforts []string `json:"reasoning_efforts" kit:"optional"`
			} `json:"agents"`
		}
		if kit.Decode(data, &snapshot) != nil || snapshot.Seen <= 0 {
			return nil, false
		}
		for name, caps := range snapshot.Agents {
			if name == "" || slices.Contains(caps.Models, "") || slices.Contains(caps.Efforts, "") {
				return nil, false
			}
		}
		return nil, true
	}
	return nil, false
}

func messageDirectory(t *testing.T, data []byte) map[string]any {
	var fields map[string]jsontext.Value
	if err := kit.Decode(data, &fields); err != nil {
		t.Fatal(err)
	}
	var issues []map[string]any
	result := map[string]any{}
	for _, name := range []string{"sessions", "default_agents", "capabilities", "turns"} {
		good := map[string]any{}
		if name == "sessions" || name == "turns" {
			result[name] = good
		}
		raw, ok := fields[name]
		if !ok {
			continue
		}
		var reports map[string]jsontext.Value
		if kit.Decode(raw, &reports) != nil {
			issues = append(issues, map[string]any{"extension": name, "machine": nil})
			continue
		}
		for _, id := range slices.Sorted(maps.Keys(reports)) {
			if value, ok := report(name, reports[id]); id != "" && ok {
				good[id] = value
			} else {
				issues = append(issues, map[string]any{"extension": name, "machine": id})
			}
		}
	}
	result["errors"] = issues
	return result
}

func TestMessagePartsAgainstMaxSamples(t *testing.T) {
	var samples struct {
		Valid []struct {
			State    jsontext.Value `json:"state"`
			Expected jsontext.Value `json:"expected"`
		} `json:"valid"`
		InvalidParse []struct {
			Raw string `json:"raw"`
		} `json:"invalid_parse"`
		InvalidValidate []struct {
			State jsontext.Value `json:"state"`
		} `json:"invalid_validate"`
	}
	read(t, "../aigit-max/aigit-max-kit/samples/cases.json", &samples)
	for _, c := range samples.Valid {
		escape := strings.NewReplacer("%", "%25", "\n", "%0A", "\r", "%0D", "\x00", "%00")
		var parts [][]byte
		for chunk := range slices.Chunk(c.State, 73) {
			parts = append(parts, []byte("aigit-part "+escape.Replace(string(chunk))+"\n\npart\n"))
		}
		got, err := ReadParts(parts)
		if err != nil || !bytes.Equal(got, c.State) {
			t.Fatal("message bytes changed", err)
		}
		var state messageState
		if err := kit.Decode(got, &state); err != nil || !state.valid() {
			t.Fatal("bad message", err)
		}
		equalJSON(t, messageDirectory(t, got), c.Expected)
	}
	for _, c := range samples.InvalidParse {
		if kit.Decode([]byte(c.Raw), &messageState{}) == nil {
			t.Fatal(c.Raw)
		}
	}
	for _, c := range samples.InvalidValidate {
		var state messageState
		if err := kit.Decode(c.State, &state); err != nil || state.valid() {
			t.Fatal(c.State, err)
		}
	}
}
