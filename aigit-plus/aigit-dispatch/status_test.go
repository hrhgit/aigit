package main

import "testing"

func TestStatusLinePrefersTheTitle(t *testing.T) {
	str := func(s string) *string { return &s }
	s := cardStatus{ID: str("c81f03aa"), State: str("waiting"), To: str("claude"), Goal: str("很长的目标\n第二行")}
	if got := s.line(); got != "c81f03aa 等待 claude 很长的目标" {
		t.Error(got)
	}
	s.Title = str("短标题")
	if got := s.line(); got != "c81f03aa 等待 claude 短标题" {
		t.Error(got)
	}
}
