package serve

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 独立读完宿主输出。第一行告诉服务会话号，退出时再交回结构化错误码。
// 服务重启时继续排空管道，以免宿主因为管道断开退出。
func ReadSession(name, speed string) {
	adapter, ok := Hosts[name].(host.Controller)
	if !ok {
		adapter = external{name: name}
	}
	check, _ := adapter.(interface {
		LaunchResult([]byte, string, bool) (string, bool)
	})
	lines := bufio.NewReader(io.TeeReader(os.Stdin, os.Stderr))
	var sent, executed bool
	var code string
	for {
		line, err := lines.ReadBytes('\n')
		if !sent {
			if id := adapter.SessionID(line); id != "" {
				if !validID(id) || strings.ContainsAny(id, "\r\n") {
					return
				}
				if _, writeErr := fmt.Println(id); writeErr != nil {
					_, _ = io.Copy(io.Discard, lines)
					return
				}
				sent = true
			}
		}
		if check != nil {
			reason, ran := check.LaunchResult(line, speed, executed)
			executed = executed || ran
			if reason != "" {
				code = reason
			}
		} else if sent {
			_, _ = io.Copy(io.Discard, lines)
			return
		}
		if err != nil {
			break
		}
	}
	if !sent {
		fmt.Println()
	}
	fmt.Print(code)
}

func startHost(cmd *exec.Cmd, name, speed string) (*kit.ProcessGroup, string, <-chan string, error) {
	self, err := os.Executable()
	if err != nil {
		return nil, "", nil, err
	}
	read, write, err := os.Pipe()
	if err != nil {
		return nil, "", nil, err
	}
	defer func() { _ = read.Close() }()
	relay := exec.Command(self, "_read-session", name, speed)
	relay.Stdin = read
	relay.Stderr = cmd.Stderr
	result, err := relay.StdoutPipe()
	if err == nil {
		err = relay.Start()
	}
	if err != nil {
		_ = write.Close()
		return nil, "", nil, err
	}
	cmd.Stdout = write
	group, err := kit.StartGroup(cmd)
	_ = write.Close()
	lines := bufio.NewReader(result)
	id, readErr := lines.ReadString('\n')
	done := make(chan string, 1)
	go func() { data, _ := io.ReadAll(lines); _ = relay.Wait(); done <- string(data) }()
	if err != nil {
		return nil, "", nil, err
	}
	if readErr != nil {
		_ = group.Finish(0)
		group.Close()
		return nil, "", nil, readErr
	}
	return group, strings.TrimSuffix(id, "\n"), done, nil
}
