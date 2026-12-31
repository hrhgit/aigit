package kit

import (
	"errors"
	"testing"
)

func TestSuccessfulAnswersMayCarryAMessageObject(t *testing.T) {
	var said struct {
		Message struct {
			ID string `json:"id"`
		} `json:"message"`
	}
	if err := Checked([]byte(`{"ok":true,"message":{"id":"m1"}}`), &said, "send"); err != nil || said.Message.ID != "m1" {
		t.Fatalf("%v %+v", err, said)
	}
	for data, want := range map[string]Error{
		`{"ok":false,"error":"busy","message":"稍后再试"}`: {Code: "busy", Message: "稍后再试"},
		`{"ok":false,"message":{"id":"m1"}}`:           {Code: "aigit", Message: "send 没有给出回答"},
		`{"message":"没说成没成"}`:                          {Code: "aigit", Message: "没说成没成"},
		``:                                             {Code: "aigit", Message: "send 没有给出回答"},
	} {
		var got *Error
		if err := Checked([]byte(data), &said, "send"); !errors.As(err, &got) || got.Code != want.Code || got.Message != want.Message {
			t.Errorf("%s: %v", data, err)
		}
	}
}
