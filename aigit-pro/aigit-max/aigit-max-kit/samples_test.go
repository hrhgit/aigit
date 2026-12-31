package maxkit

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"reflect"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func TestMessageSamples(t *testing.T) {
	data, err := os.ReadFile("samples/cases.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases struct {
		Valid []struct {
			About    string         `json:"about"`
			State    jsontext.Value `json:"state"`
			Expected jsontext.Value `json:"expected"`
		} `json:"valid"`
		InvalidParse []struct {
			About string `json:"about"`
			Raw   string `json:"raw"`
		} `json:"invalid_parse"`
		InvalidValidate []struct {
			About string         `json:"about"`
			State jsontext.Value `json:"state"`
		} `json:"invalid_validate"`
	}
	if err := kit.Decode(data, &cases); err != nil {
		t.Fatal(err)
	}

	for _, c := range cases.Valid {
		t.Run("valid/"+c.About, func(t *testing.T) {
			state, err := ParseMessageState(c.State)
			if err != nil {
				t.Fatalf("parse failed: %v", err)
			}
			if err := state.Validate(); err != nil {
				t.Fatalf("validate failed: %v", err)
			}
			dir := state.Directory()
			gotBytes, err := json.Marshal(map[string]any{
				"sessions": dir.Sessions,
				"turns":    dir.Turns,
				"errors":   dir.Errors,
			})
			if err != nil {
				t.Fatal(err)
			}
			var got, want any
			if err := kit.Decode(gotBytes, &got); err != nil {
				t.Fatal(err)
			}
			if err := kit.Decode(c.Expected, &want); err != nil {
				t.Fatal(err)
			}
			if !reflect.DeepEqual(got, want) {
				t.Fatalf("got  %s\nwant %s", gotBytes, c.Expected)
			}
		})
	}

	for _, c := range cases.InvalidParse {
		t.Run("invalid_parse/"+c.About, func(t *testing.T) {
			if _, err := ParseMessageState([]byte(c.Raw)); err == nil {
				t.Fatalf("expected parse error for %s", c.Raw)
			}
		})
	}

	for _, c := range cases.InvalidValidate {
		t.Run("invalid_validate/"+c.About, func(t *testing.T) {
			state, err := ParseMessageState(c.State)
			if err != nil {
				t.Fatalf("expected parse success before validate failure: %v", err)
			}
			if err := state.Validate(); err == nil {
				t.Fatalf("expected validate error for %s", c.State)
			}
		})
	}
}
