// aigit-agent-hook 是宿主每次触发 hook 时启动的程序：把原文交给底座，把回答原样写给宿主。
// 它不解析内容，也不管出了问题怎么办。没办成的交给旁边的主程序，用同一个编号接着办。
// 它很小、很少改：小是为了启动快，很少改是因为 Codex 的 hook 程序一变就要重新信任。
package main

import (
	"bytes"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/buildinfo"
)

func main() {
	if line, ok := buildinfo.Reply("aigit-agent-hook", os.Args[1:]); ok {
		fmt.Println(line)
		return
	}
	if len(os.Args) != 2 {
		_, _ = os.Stderr.WriteString("用法：aigit-agent-hook <宿主>，由宿主的 hook 启动\n")
		os.Exit(2)
	}
	cwd, err := os.Getwd()
	if err != nil || !insideGit(cwd) {
		return
	}
	raw, err := io.ReadAll(os.Stdin)
	if err != nil {
		return
	}
	id := wire.NewID()
	hook, why := ask(id, cwd, raw)
	if why != "" {
		handOver(id, why, raw)
		return
	}
	_, err = os.Stdout.WriteString(hook.Out)
	if hook.Ack {
		if home, lost := wire.FindHome(); lost == nil {
			home.Ack(id, err == nil)
		}
	}
}

// insideGit 粗看一眼，不在任何 git 仓库里时不必连底座。接没接入 aigit 由底座看。
func insideGit(dir string) bool {
	for {
		if _, err := os.Lstat(filepath.Join(dir, ".git")); err == nil {
			return true
		}
		up := filepath.Dir(dir)
		if up == dir {
			return false
		}
		dir = up
	}
}

// ask 问一次。没办成时 why 说明原因。
func ask(id, cwd string, raw []byte) (hook wire.HookReply, why string) {
	home, err := wire.FindHome()
	h := wire.NewHook(os.Args[1])
	if err != nil || h == nil {
		return hook, wire.WhyDown
	}
	c, err := home.Dial(wire.Silence)
	if err != nil {
		return hook, wire.WhyDown
	}
	reply, why := home.Ask(c, wire.Request{V: wire.Version, Op: "hook", ID: id, Cwd: cwd, Size: len(raw)}, *h, raw)
	if why != "" {
		return hook, why
	}
	if !reply.OK || json.Unmarshal(reply.Data, &hook) != nil {
		return hook, wire.WhyDown // 底座拒绝了，由主程序重问一次并记下原因
	}
	return hook, ""
}

// handOver 让主程序接着办。它也不成时，什么都不写就是放行。
func handOver(id, why string, raw []byte) {
	self, err := os.Executable()
	if err != nil {
		return
	}
	name := strings.Replace(filepath.Base(self), "aigit-agent-hook", "aigit-agent", 1)
	cmd := exec.Command(filepath.Join(filepath.Dir(self), name), "hook", os.Args[1])
	cmd.Env = append(os.Environ(), wire.HookID+"="+id, wire.HookWhy+"="+why)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = bytes.NewReader(raw), os.Stdout, os.Stderr
	_ = cmd.Run()
}
