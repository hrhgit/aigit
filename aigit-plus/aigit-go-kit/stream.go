package kit

import (
	"bufio"
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"os/exec"
	"strings"
)

// Stream 复用同一个 aigit request --stream 进程。一次只发一条请求。
type Stream struct {
	Dir    string
	shared *streamKey
	cmd    *exec.Cmd
	input  io.WriteCloser
	output *bufio.Reader
	stderr bytes.Buffer
}

type Refused struct {
	Code    string         `json:"error"`
	Message string         `json:"message"`
	Data    jsontext.Value `json:"data" kit:"optional"`
}

func readReply(output *bufio.Reader) ([]byte, bool, error) {
	line, err := output.ReadBytes('\n')
	if err != nil {
		return nil, false, err
	}
	var reply struct {
		OK bool `json:"ok"`
	}
	err = Decode(line, &reply)
	return line, reply.OK, err
}

func (s *Stream) open() error {
	var program string
	if s.shared != nil {
		program = s.shared.program
	}
	cmd := Command(s.Dir, program, "request", "--stream")
	if s.shared != nil && s.shared.hasAgent {
		cmd.Env = append(cmd.Env, "AIGIT_AGENT="+s.shared.agent)
	}
	s.stderr.Reset()
	cmd.Stderr = &s.stderr
	in, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		_ = in.Close()
		return err
	}
	if err = cmd.Start(); err != nil {
		return Errorf("aigit", "没能运行 aigit request --stream：%v", err)
	}
	s.cmd, s.input, s.output = cmd, in, bufio.NewReader(out)
	return nil
}

func (s *Stream) Close() {
	if s.cmd != nil {
		_ = s.input.Close()
		_ = s.cmd.Wait()
		s.cmd = nil
	}
}

func readOnly(req map[string]any) bool {
	switch req["op"] {
	case "main", "changes", "events", "queue", "merge":
		return true
	}
	return false
}

func canRepeat(req map[string]any) bool {
	if req["op"] == "close" {
		expect, _ := req["expect"].(map[string]any)
		return expect["queued"] == false
	}
	return readOnly(req)
}

// Answer 单独返回业务拒绝，以便调用方保留 data。沿用 Rust 的断流重开规则，
// 写入后丢了回答的 publish 不能重发。
func (s *Stream) Answer(req map[string]any, into any) (*Refused, error) {
	req["protocol"] = 2
	data, err := json.Marshal(req)
	if err != nil {
		return nil, Errorf("json", "%v", err)
	}
	for attempt := 0; ; attempt++ {
		if s.cmd == nil {
			if err := s.open(); err != nil {
				return nil, err
			}
		}
		n, err := s.input.Write(append(data, '\n'))
		var line []byte
		var ok bool
		if err == nil {
			line, ok, err = readReply(s.output)
		}
		if err != nil {
			s.Close()
			unknown := s.shared != nil && n != 0 && !readOnly(req)
			if attempt == 0 && !unknown && (n == 0 || canRepeat(req)) {
				continue
			}
			message := "读取 aigit request --stream 失败：" + err.Error()
			if err == io.EOF {
				message = "aigit request --stream 提前结束了"
			}
			if hint := strings.TrimSpace(s.stderr.String()); hint != "" {
				message += "：" + hint
			}
			if unknown {
				return nil, Errorf("result_unknown", "写请求已发出，结果未知：%s", message)
			}
			return nil, &Error{Code: "aigit", Message: message}
		}
		if !ok {
			var refused Refused
			if err := Decode(line, &refused); err != nil {
				return nil, err
			}
			return &refused, nil
		}
		if into == nil {
			return nil, nil
		}
		return nil, Decode(line, into)
	}
}

func (s *Stream) Ask(req map[string]any, into any) error {
	refusal, err := s.Answer(req, into)
	if refusal != nil {
		return &Error{Code: refusal.Code, Message: refusal.Message}
	}
	return err
}
