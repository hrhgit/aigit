package codex

import (
	"encoding/json/v2"
	"testing"
	"time"
)

func TestSubscriptionRoutes(t *testing.T) {
	var r route
	raw := `{"providers":[{"id":"codex"}],"logins":[{"id":"a","agent":"codex","on":true,"user":"alice"},{"id":"b","agent":"codex","on":true,"user":"bob"}]}`
	opts := json.MatchCaseInsensitiveNames(true)
	if err := json.Unmarshal([]byte(raw), &r, opts); err != nil {
		t.Fatal(err)
	}
	r.names = []string{"auto/m", "codex/m"}
	var rows []reading
	data := `[{"kind":"subscription","provider":"codex","pin":"codex/a","readAt":100,"windows":[{"name":"5h","remaining":0,"resetsAt":4102444800},{"name":"7d","used":100,"resetsAt":4102444900}]},{"kind":"subscription","provider":"codex","pin":"codex/b","readAt":200,"windows":[{"name":"5h","remaining":0,"resetsAt":4102444850}]}]`
	if err := json.Unmarshal([]byte(data), &rows, opts); err != nil {
		t.Fatal(err)
	}
	q := r.quota("auto/m", rows)
	if !q.Complete || q.State != "exhausted" || q.ResetAt == nil || *q.ResetAt != 4102444850 {
		t.Fatal(q)
	}
	r.pin = "codex/a"
	q = r.quota("codex/m", rows)
	if q.ResetAt == nil || *q.ResetAt != 4102444900 {
		t.Fatal(q)
	}
	r.pin = ""
	rows[1].ReadError = "offline"
	if q := r.quota("auto/m", rows); q.State != "unknown" || q.Complete {
		t.Fatal(q)
	}
	rows[1].ReadError = ""
	*rows[1].Windows[0].Remaining = 50
	if q := r.quota("auto/m", rows); q.State != "available" || !q.Complete {
		t.Fatal(q)
	}
	rows[1].Windows[0].ResetsAt = float64(time.Now().Unix() - 1)
	if q := r.quota("auto/m", rows); q.State != "unknown" {
		t.Fatal(q)
	}
}
