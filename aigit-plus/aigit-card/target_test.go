package main

import (
	"testing"
)

func TestAutoRequiresModelAndPrefersLessBusy(t *testing.T) {
	hosts := []host{{"demo", true, []model{{"a", ptr([]string{"high"})}, {"b", ptr([]string{"low"})}}}}
	all := []candidate{
		{ID: "off", Dispatch: ptr(false), Busy: ptr(uint64(0)), Hosts: hosts},
		{ID: "old", Dispatch: ptr(true), Stale: ptr(true), Busy: ptr(uint64(0)), Hosts: hosts},
		{ID: "here", Dispatch: ptr(true), Self: ptr(true), Busy: ptr(uint64(3)), Hosts: hosts},
		{ID: "away", Dispatch: ptr(true), Busy: ptr(uint64(1)), Hosts: hosts},
	}
	if got, err := choose(all, "demo", "a", "high"); err != nil || got != "away" {
		t.Fatal(got, err)
	}
	if _, err := choose(all, "demo", "a", "low"); err == nil {
		t.Fatal("选中了不支持该强度的机器")
	}
}
