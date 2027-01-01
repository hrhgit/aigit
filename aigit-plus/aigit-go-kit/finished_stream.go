package kit

import (
	"bufio"
	"os"
	"time"
)

// FinishedStream 每行等 CLI 收尾后才返回。由一个调用方独占，断流后由
// 下一轮重新发起。即使只读请求，收尾也可能已经启动了后台工作。
type FinishedStream struct {
	group  *ProcessGroup
	input  *os.File
	output *os.File
	reader *bufio.Reader
}

func OpenFinishedStream(dir string) (*FinishedStream, error) {
	cmd := Command(dir, "", "request", "--stream", "--after-finish")
	RemoveEnv(cmd, "AIGIT_NO_RUNNER")
	// 直接传文件描述符，子进程退出时 Wait 不会卡在输出复制上。
	in, input, err := os.Pipe()
	if err != nil {
		return nil, err
	}
	defer func() { _ = in.Close() }()
	output, out, err := os.Pipe()
	if err != nil {
		_ = input.Close()
		return nil, err
	}
	defer func() { _ = out.Close() }()
	cmd.Stdin, cmd.Stdout, cmd.Stderr = in, out, os.Stderr
	group, err := StartGroup(cmd)
	if err != nil {
		_ = input.Close()
		_ = output.Close()
		return nil, err
	}
	return &FinishedStream{group, input, output, bufio.NewReader(output)}, nil
}

func (s *FinishedStream) Alive() bool {
	select {
	case <-s.group.Done():
		return false
	default:
		return true
	}
}

func (s *FinishedStream) Close() {
	_ = s.input.Close()
	_ = s.output.Close()
	_, _ = s.group.Wait()
	s.group.Close()
}

func (s *FinishedStream) Main(limit time.Duration) error {
	result := make(chan error, 1)
	go func() {
		_, err := s.input.WriteString("{\"protocol\":2,\"op\":\"main\"}\n")
		if err == nil {
			var line []byte
			var ok bool
			line, ok, err = readReply(s.reader)
			if err == nil && !ok {
				var refused Refused
				if err = Decode(line, &refused); err == nil {
					err = &Error{Code: refused.Code, Message: refused.Message}
				}
			}
		}
		result <- err
	}()
	select {
	case err := <-result:
		return err
	case <-time.After(limit):
		s.group.group.kill()
		_ = s.group.cmd.Process.Kill()
		_ = s.input.Close()
		_ = s.output.Close()
		_ = <-result
		return Errorf("daemon", "核对超时")
	}
}
