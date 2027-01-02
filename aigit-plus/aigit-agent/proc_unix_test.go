//go:build unix

package main

import (
	"os"
	"os/exec"
	"strconv"
	"strings"
	"testing"
)

// pids 是正在跑的、命令行以 program 开头的进程。
func pids(t testing.TB, program string) (all []int) {
	t.Helper()
	out, err := exec.Command("ps", "-axo", "pid=,command=").Output()
	if err != nil {
		t.Fatal(err)
	}
	for line := range strings.Lines(string(out)) {
		fields := strings.Fields(line)
		if len(fields) > 1 && strings.HasPrefix(strings.Join(fields[1:], " ")+" ", program+" ") {
			pid, _ := strconv.Atoi(fields[0])
			all = append(all, pid)
		}
	}
	return all
}

func killAll(all []int) {
	for _, pid := range all {
		if p, err := os.FindProcess(pid); err == nil {
			_ = p.Kill()
		}
	}
}
