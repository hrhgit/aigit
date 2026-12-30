package kit

import (
	"bufio"
	"encoding/json/jsontext"
	"io"
	"strconv"
)

// Event 是 on-event 和 aigit events 共用的外层。事件各自的载荷由订阅者按种类解读。
type Event struct {
	Seq    int64                     `json:"seq"`
	Time   int64                     `json:"time"`
	Kind   string                    `json:"kind"`
	Change *string                   `json:"change" kit:"nullable"`
	Data   map[string]jsontext.Value `json:"data"`
}

// ReceiveEvents 逐行接收。读取或处理失败时把错误交还给调用方，避免误报已接收。
func ReceiveEvents(input io.Reader, handle func(Event) error) error {
	reader := bufio.NewReader(input)
	for {
		line, err := reader.ReadBytes('\n')
		if err != nil && err != io.EOF {
			return err
		}
		if len(line) > 0 {
			var event Event
			if bad := Decode(line, &event); bad != nil {
				return bad
			}
			if bad := handle(event); bad != nil {
				return bad
			}
		}
		if err == io.EOF {
			return nil
		}
	}
}

// Events 读 since 之后的事件，next 用于下次接着读。
func Events(dir string, since int64, wait uint64, kinds ...string) (events []Event, next int64, err error) {
	args := []string{"events", "--json", "--since", strconv.FormatInt(since, 10), "--wait", strconv.FormatUint(wait, 10)}
	for _, kind := range kinds {
		args = append(args, "--kind", kind)
	}
	var reply struct {
		Events []Event `json:"events"`
		Next   int64   `json:"next"`
	}
	err = Aigit(dir, &reply, args...)
	return reply.Events, reply.Next, err
}
