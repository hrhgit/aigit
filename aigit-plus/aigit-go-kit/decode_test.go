package kit

import (
	"encoding/json/jsontext"
	"errors"
	"testing"
)

func TestDecodeRequiredFields(t *testing.T) {
	type header struct {
		ID   string  `json:"id"`
		Note *string `json:"note" kit:"nullable"`
	}
	type row struct {
		header
		Optional bool           `json:"optional" kit:"optional"`
		Count    int            `json:"count" kit:"default"`
		Children []row          `json:"children" kit:"optional"`
		Data     jsontext.Value `json:"data"`
	}
	for input, want := range map[string]string{
		`{"id":"x","note":null,"optional":null,"data":null}`: "",
		`{"id":"x"}`:                                     "note",
		`{"id":"x","note":null,"count":null}`:            "count",
		`{"note":"ok","children":[{}]}`:                  "id",
		`{"id":"x","note":null,"children":[{"id":"x"}]}`: "children[0].note",
		`{"id":"x","note":null,"children":[null]}`:       "children[0]",
	} {
		var got row
		err := Decode([]byte(input), &got)
		if want == "" && err == nil {
			continue
		}
		var missing *MissingField
		if !errors.As(err, &missing) || missing.Field != want {
			t.Errorf("%s: %v, want %s", input, err, want)
		}
	}
}
