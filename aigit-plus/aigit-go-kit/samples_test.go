package kit

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/buildinfo"
)

// 和 Rust 版共用库对同一批样例，见 ../aigit-plugin-kit/samples/README.md。
const samples = "../aigit-plugin-kit/samples"

func readSample(t *testing.T, name string, into any) {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(samples, name))
	if err == nil {
		err = json.Unmarshal(data, into, json.RejectUnknownMembers(true))
	}
	if err != nil {
		t.Fatal(err)
	}
}

func equal(t *testing.T, got, want any) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Errorf("得到 %#v，应当是 %#v", got, want)
	}
}

// plain 把值写成 JSON 再读回来，只比较内容。
func plain(t *testing.T, value any) (out any) {
	t.Helper()
	line, err := compact(value)
	if err == nil {
		err = json.Unmarshal([]byte(line), &out)
	}
	if err != nil {
		t.Fatal(err)
	}
	return out
}

type cases struct {
	Version []struct {
		buildinfo.Info
		Text string `json:"text"`
	} `json:"version"`
	AsksVersion []struct {
		Args []string `json:"args"`
		JSON *bool    `json:"json"`
	} `json:"asks_version"`
	Error struct {
		Code    string `json:"code"`
		Message string `json:"message"`
		JSON    any    `json:"json"`
	} `json:"error"`
	UTCTime    [][2]any `json:"utc_time"`
	OID        [][2]any `json:"oid"`
	Tidy       [][2]any `json:"tidy"`
	LoggedArgs []struct {
		Args []string `json:"args"`
		Cmd  *string  `json:"cmd"`
		Dir  *string  `json:"dir"`
	} `json:"logged_args"`
	Fold []struct {
		About   string `json:"about"`
		Repeats []struct {
			Text   string  `json:"text"`
			LastMS *uint64 `json:"last_ms"`
			Count  *uint64 `json:"count"`
		} `json:"repeats"`
		Count   int      `json:"count"`
		Written []string `json:"written"`
	} `json:"fold"`
	Machines struct {
		Rows []Machine `json:"rows"`
		Find []struct {
			Query   string `json:"query"`
			Machine string `json:"machine"`
			Error   string `json:"error"`
		} `json:"find"`
	} `json:"machines"`
	Settings any `json:"settings"`
}

func TestLocalConfigMatchesTheSamples(t *testing.T) {
	var c struct {
		Key       string   `json:"key"`
		Values    []string `json:"values"`
		Local     []string `json:"local"`
		Effective []string `json:"effective"`
		Removed   []bool   `json:"removed"`
	}
	readSample(t, "local-config.json", &c)
	dir := t.TempDir()
	if _, err := GitAt(dir, "建临时仓库", nil, nil, "init", "-q"); err != nil {
		t.Fatal(err)
	}
	git, err := Discover(dir)
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range c.Values {
		if _, err := git.Run(nil, "config", "--local", "--add", c.Key, value); err != nil {
			t.Fatal(err)
		}
	}
	for _, local := range []bool{true, false} {
		values, err := git.ConfigAll(c.Key, local)
		if err != nil {
			t.Fatal(err)
		}
		want := c.Effective
		if local {
			want = c.Local
		}
		equal(t, values, want)
	}
	for _, want := range c.Removed {
		removed, err := git.UnsetLocalConfig(c.Key)
		if err != nil {
			t.Fatal(err)
		}
		equal(t, removed, want)
	}
	values, err := git.ConfigAll(c.Key, true)
	if err != nil {
		t.Fatal(err)
	}
	equal(t, len(values), 0)
}

func TestFormatsMatchTheSamples(t *testing.T) {
	var all cases
	readSample(t, "cases.json", &all)
	for _, c := range all.Version {
		equal(t, c.String(), c.Text)
		var said map[string]any
		if err := json.Unmarshal([]byte(c.JSON()), &said); err != nil {
			t.Fatal(err)
		}
		equal(t, said, map[string]any{"ok": true, "name": c.Name, "version": c.Version, "commit": c.Commit, "dirty": c.Dirty})
	}
	for _, c := range all.AsksVersion {
		asked, asJSON := buildinfo.Asked(c.Args)
		equal(t, asked, c.JSON != nil)
		equal(t, asJSON, Says(c.JSON))
	}
	equal(t, plain(t, (&Error{Code: all.Error.Code, Message: all.Error.Message}).json()), all.Error.JSON)
	for _, c := range all.UTCTime {
		equal(t, UTCTime(int64(c[0].(float64))), c[1])
	}
	for _, c := range all.OID {
		equal(t, ValidOID(c[0].(string)), c[1])
	}
	equal(t, plain(t, map[string]any{"ok": true, "protocol": 1, "settings": []Setting{
		SharedFact("x", true, "开关"), SharedRefresh("x", "60", "间隔"),
	}}), all.Settings)
}

func TestMachinesAreFoundTheSameWay(t *testing.T) {
	var all cases
	readSample(t, "cases.json", &all)
	for _, c := range all.Machines.Find {
		found, err := FindMachine(all.Machines.Rows, c.Query)
		if c.Error != "" {
			equal(t, IsCode(err, c.Error), true)
		} else if err != nil {
			t.Errorf("%q：%v", c.Query, err)
		} else {
			equal(t, *found.ID, c.Machine)
		}
	}
}

func TestLogsMatchTheSamples(t *testing.T) {
	var all cases
	readSample(t, "cases.json", &all)
	for _, c := range all.Tidy {
		equal(t, tidy(c[0].(string)), c[1])
	}
	for _, c := range all.LoggedArgs {
		cmd, dir := loggedArgs(c.Args)
		equal(t, cmd, c.Cmd)
		want := ""
		if c.Dir != nil {
			want = *c.Dir
		}
		equal(t, dir, want)
	}
	row := func(text string) Row {
		return Row{TimeMS: 1_000_000, Level: LevelWarn, Program: "aigit-x", Text: text}
	}
	for _, c := range all.Fold {
		var repeats []Row
		for _, old := range c.Repeats {
			r := row(old.Text)
			r.LastMS, r.Count = old.LastMS, old.Count
			repeats = append(repeats, r)
		}
		live, out := fold(repeats, row("新"))
		written := []string{}
		for _, r := range out {
			written = append(written, r.Text)
		}
		t.Log(c.About)
		equal(t, written, c.Written)
		equal(t, len(live), c.Count)
	}
	var want any
	readSample(t, "log.expected.json", &want)
	equal(t, plain(t, readLogs(filepath.Join(samples, "log/log"), filepath.Join(samples, "log"))), want)
}

func TestPointsAndEvents(t *testing.T) {
	var all struct {
		Points       []map[string]string `json:"points"`
		Registration []struct {
			Keys   []string `json:"keys"`
			Result any      `json:"result"`
			Text   string   `json:"text"`
		} `json:"registration"`
		Settings any   `json:"settings"`
		Events   []any `json:"events"`
	}
	readSample(t, "points.json", &all)
	points := []Point{PreLand, OnEvent, Status}
	for i, p := range points {
		equal(t, map[string]string{"key": string(p), "flag": p.flag()}, all.Points[i])
	}
	for _, c := range all.Registration {
		r := checkPoints(points, "aigit x install", c.Keys)
		equal(t, plain(t, r), c.Result)
		equal(t, r.Text(), c.Text)
	}
	equal(t, plain(t, map[string]any{"ok": true, "protocol": 1, "settings": []Setting{Enabled("x", true, "报警")}}), all.Settings)
	var input bytes.Buffer
	for _, event := range all.Events {
		data, err := json.Marshal(event)
		if err != nil {
			t.Fatal(err)
		}
		input.Write(data)
		input.WriteByte('\n')
	}
	var got []any
	if err := ReceiveEvents(&input, func(event Event) error { got = append(got, plain(t, event)); return nil }); err != nil {
		t.Fatal(err)
	}
	equal(t, got, all.Events)
}

func TestMissingEventAndPointFieldsAreUnknown(t *testing.T) {
	for _, data := range []string{`{"time":1,"kind":"opened","change":null,"data":{}}`, `{"seq":1,"time":1,"kind":"opened","change":null}`, `{"seq":1,"time":1,"kind":"opened","data":{}}`} {
		if err := ReceiveEvents(bytes.NewBufferString(data), func(Event) error { return nil }); !IsCode(err, "json") {
			t.Fatal(err)
		}
	}
	var result PointChange
	if err := Decode([]byte(`{"ok":true,"installed":true}`), &result); !IsCode(err, "json") {
		t.Fatal(err)
	}
}

func TestPathsHashesAndTrailersMatchTheSamples(t *testing.T) {
	var all struct {
		Paths    [][2]string         `json:"paths"`
		Hashes   [][2]string         `json:"hashes"`
		Trailers [][2]jsontext.Value `json:"trailers"`
	}
	readSample(t, "operations.json", &all)
	for _, row := range all.Paths {
		equal(t, NormalizeRelPath(row[0]), row[1])
	}
	for _, row := range all.Hashes {
		equal(t, fmt.Sprintf("%016x", FNV1a64(row[0])), row[1])
	}
	for _, row := range all.Trailers {
		var message string
		var expected []string
		if err := Decode(row[0], &message); err != nil {
			t.Fatal(err)
		}
		if err := Decode(row[1], &expected); err != nil {
			t.Fatal(err)
		}
		equal(t, plain(t, Trailers(message, "Aigit-Change")), plain(t, expected))
	}
}
