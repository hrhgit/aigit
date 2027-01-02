package serve

import (
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func outputWindow(c *Call) (any, error) {
	var args struct {
		host.OutputQuery
		Session string  `json:"session"`
		Actor   *string `json:"actor"`
	}
	if err := c.decode(&args); err != nil {
		return nil, err
	}
	if args.At <= 0 || args.Count <= 0 {
		return nil, kit.Errorf("usage", "送话时间和输出条数应为正")
	}
	if cursor := args.Cursor; cursor != nil && (cursor.Offset < 0 || cursor.Collected < 0 ||
		cursor.Collected >= args.Count || len(cursor.Prior) > args.Count) {
		return nil, kit.Errorf("usage", "输出游标无效")
	}
	if args.Actor != nil {
		return nil, kit.Errorf("unsupported", "这次送话没有可单独读取的子会话记录")
	}
	v, err := c.subject()
	if err != nil {
		return nil, err
	}
	reader, ok := adapterAt(c.req.Cwd, v.host).(host.OutputReader)
	if !ok {
		return nil, kit.Errorf("unsupported", "这家宿主无法读取送话前后的输出")
	}
	page, err := reader.Outputs(v.target, args.OutputQuery)
	return struct {
		host.OutputPage
		Ended bool `json:"ended"`
	}{page, v.phase == session.Ended}, err
}
