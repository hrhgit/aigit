package multi

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"os"
	"reflect"
	"slices"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func read(t *testing.T, path string, v any) {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if err = kit.Decode(data, v); err != nil {
		t.Fatal(err)
	}
}

func equalJSON(t *testing.T, got any, want jsontext.Value) {
	t.Helper()
	data, err := json.Marshal(got)
	if err != nil {
		t.Fatal(err)
	}
	var actual, expected any
	if kit.Decode(data, &actual) != nil || kit.Decode(want, &expected) != nil || !reflect.DeepEqual(actual, expected) {
		t.Fatalf("got %s, want %s", data, want)
	}
}

type sheetCase struct {
	About    string         `json:"about"`
	JSON     jsontext.Value `json:"json"`
	Offer    jsontext.Value `json:"versions_offer"`
	Expected jsontext.Value `json:"expected"`
}

func TestCommonSamples(t *testing.T) {
	var cases struct {
		Refs struct {
			Main    [][2]string  `json:"remote_main"`
			Machine [][2]*string `json:"parse_machine"`
		} `json:"refs"`
		Parts struct {
			Valid []struct {
				Commits  []string `json:"commits"`
				Expected string   `json:"expected"`
			} `json:"valid"`
			Invalid []struct {
				Commit string `json:"commit"`
			} `json:"invalid"`
		} `json:"parts"`
		Sheets struct {
			Active      []sheetCase `json:"active"`
			Forgotten   []sheetCase `json:"forgotten"`
			Unsupported []sheetCase `json:"unsupported"`
			Invalid     []struct {
				Raw   string `json:"raw"`
				Offer string `json:"versions_offer_raw" kit:"optional"`
			} `json:"invalid"`
		} `json:"manifests"`
	}
	read(t, "samples/cases.json", &cases)
	for _, pair := range cases.Refs.Main {
		if Branch(pair[0]) != pair[1] {
			t.Fatal(pair)
		}
	}
	for _, pair := range cases.Refs.Machine {
		if !reflect.DeepEqual(Machine(*pair[0]), pair[1]) {
			t.Fatal(*pair[0])
		}
	}
	for _, c := range cases.Parts.Valid {
		var commits [][]byte
		for _, raw := range c.Commits {
			commits = append(commits, []byte(raw))
		}
		if got, err := ReadParts(commits); err != nil || string(got) != c.Expected {
			t.Fatalf("%q %v", got, err)
		}
	}
	for _, c := range cases.Parts.Invalid {
		if _, err := ReadParts([][]byte{[]byte(c.Commit)}); err == nil {
			t.Fatal(c)
		}
	}
	for _, c := range cases.Sheets.Active {
		parsed, err := ParseSheet(c.JSON, func([]string) ([]byte, error) { return c.Offer, nil })
		if err != nil || parsed.Active == nil {
			t.Fatal(c.About, err)
		}
		m := parsed.Active
		latest := map[string]*string{}
		for id, change := range m.Offer.Changes {
			latest[id] = change.Latest
		}
		equalJSON(t, map[string]any{
			"machine": m.Machine, "name": m.Name, "site": m.Site, "written": m.Written,
			"seq": m.Seq, "branch": m.Branch, "main": m.Main, "drafts_paused": m.Paused,
			"facts": slices.Sorted(maps.Keys(m.Facts)), "change_latest": latest,
		}, c.Expected)
		if len(m.Versions) > 0 {
			equalJSON(t, m.Offer, c.Offer)
		}
	}
	for _, c := range cases.Sheets.Forgotten {
		sheet, err := ParseSheet(c.JSON, nil)
		if err != nil {
			t.Fatal(err)
		}
		equalJSON(t, sheet.Forgotten, c.Expected)
	}
	for _, c := range cases.Sheets.Unsupported {
		sheet, err := ParseSheet(c.JSON, nil)
		if err != nil {
			t.Fatal(err)
		}
		equalJSON(t, sheet.Unsupported, c.Expected)
	}
	for _, c := range cases.Sheets.Invalid {
		if _, err := ParseSheet([]byte(c.Raw), func([]string) ([]byte, error) { return []byte(c.Offer), nil }); err == nil {
			t.Fatal(c.Raw)
		}
	}
}

func TestExchangeSamples(t *testing.T) {
	var cases map[string]jsontext.Value
	read(t, "samples/exchange.json", &cases)
	var req Subscribe
	var batch Batch
	for key, value := range map[string]any{"offer": &Offer{}, "subscribe": &req, "batch": &batch} {
		if err := kit.Decode(cases[key], value); err != nil {
			t.Fatal(err)
		}
		equalJSON(t, value, cases[key])
	}
	if req.Protocol != NotifyProtocol || batch.Protocol != NotifyProtocol || !req.Want.includes("refs/aigit/machines/m1") {
		t.Fatal(req, batch)
	}
	if kit.Decode(cases["invalid_offer"], &Offer{}) == nil {
		t.Fatal("pins 可以省略，但不接受 null")
	}
	equalJSON(t, changes(req.Have, nil), mustJSON(t, batch.Changes))
	equalJSON(t, Received{
		Updates:   [][2]any{{"m1", AppliedPeer{"s1", "tip", false}}, {"m2", nil}},
		Published: [][2]string{{"c1", "v1"}}, Closed: []string{"c2"},
		Waiting: 1, Errors: []PeerError{{"m2", "missing", 123}},
	}, cases["received"])
	equalJSON(t, Staging("origin")+PinGroup("m1")+"/v2", cases["staging"])
}

func mustJSON(t *testing.T, v any) jsontext.Value {
	t.Helper()
	data, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return data
}
