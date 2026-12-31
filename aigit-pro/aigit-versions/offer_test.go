package main

import (
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

func TestReopenedWithoutDirectoryIsNotOffered(t *testing.T) {
	var open map[string]multi.Change
	err := kit.Decode([]byte(`{
 "c1":{"id":"c1","state":"open","landing_count":0,"latest":{"commit":"v1"},"dir":{"machine":"m","attached":true}},
 "c2":{"id":"c2","state":"open","landing_count":1,"latest":{"commit":"v2"},"dir":{"machine":"m","attached":false}}
 }`), &open)
	if err != nil {
		t.Fatal(err)
	}
	got := openEntries(open, "m")
	if len(got) != 1 || got["c1"].Latest == nil || *got["c1"].Latest != "v1" {
		t.Fatal(got)
	}
}
