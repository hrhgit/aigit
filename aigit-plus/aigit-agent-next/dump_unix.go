//go:build unix

package main

import (
	"syscall"
	"time"
)

// dump 让 Go 程序把所有协程停在哪写到标准错误。
func dump(pid int) {
	if syscall.Kill(pid, syscall.SIGQUIT) == nil {
		time.Sleep(200 * time.Millisecond)
	}
}
