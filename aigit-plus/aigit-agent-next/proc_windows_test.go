package main

import "testing"

func pids(t testing.TB, _ string) []int {
	t.Helper()
	t.Skip("Windows 上还没有列进程的办法")
	return nil
}

func killAll([]int) {}
