package dsh

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net"
	"path/filepath"
	"regexp"
	"strconv"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

// dsh 没有从外面发话的命令，由转接模块在进程里开一个只听本机的端口，随每次通知报来端口和口令。

// bridge 是转接模块送进去的话的来源名，和 bridge.mjs 里的一样。
const bridge = "aigit-agent-next"

func address(p *payload, env map[string]string) host.Address {
	a := host.Address{}
	if p.Wake != nil {
		a["port"], a["token"] = strconv.Itoa(p.Wake.Port), p.Wake.Token
	}
	if home := env["DSH_HOME"]; home != "" {
		a["home"] = home
	}
	return a
}

// Wake 见接口。转接模块先核对会话确实闲着，再开新的一轮。
func (Host) Wake(ctx context.Context, to host.Target, text string) host.Receipt {
	if to.Address["port"] == "" {
		return host.Refuse("转接模块没开收话的端口")
	}
	line, err := json.Marshal(map[string]string{
		"token": to.Address["token"], "session": to.Session, "text": text,
	}, json.Deterministic(true))
	if err != nil {
		return host.Refuse(err.Error())
	}
	c, err := (&net.Dialer{}).DialContext(ctx, "tcp", net.JoinHostPort("127.0.0.1", to.Address["port"]))
	if err != nil {
		return host.Refuse(fmt.Sprintf("连不上 dsh 的转接模块：%v", err))
	}
	defer func() { _ = c.Close() }()
	if until, ok := ctx.Deadline(); ok {
		_ = c.SetDeadline(until)
	}
	if _, err := c.Write(append(line, '\n')); err != nil {
		return host.Receipt{Why: "写给 dsh 的转接模块时断了"}
	}
	var got struct {
		OK  *bool  `json:"ok"`
		Why string `json:"why"`
	}
	if err := host.ReadAnswer(c, &got); err != nil || got.OK == nil {
		return host.Receipt{Why: "dsh 的转接模块没有回音"}
	}
	if !*got.OK {
		return host.Refuse("dsh 没有收下：" + got.Why)
	}
	return host.Receipt{Got: host.Took}
}

var logName = regexp.MustCompile(`^session(?:\.v([1-9]\d*))?\.jsonl(\.zstd)?$`)

// Trace 见接口。一个会话可能有几代格式的记录，看最新的一代。
func (Host) Trace(to host.Target, sent host.Sent, marks []string) (host.Trace, error) {
	log, err := history(to)
	if err != nil {
		return host.Trace{}, err
	}
	if filepath.Ext(log) == ".zstd" {
		return host.Trace{}, errors.New("dsh 的会话记录是压缩的，暂时无法核对送达")
	}
	return host.Search(log, sent.At, marks, recorded)
}

func history(to host.Target) (string, error) {
	home := to.Address["home"]
	if home == "" {
		home = host.Home("DSH_HOME", ".dsh")
	}
	files, err := filepath.Glob(filepath.Join(home, "sessions", "*", to.Session, "session*"))
	if err != nil {
		return "", err
	}
	newest, log := -1, ""
	for _, file := range files {
		if m := logName.FindStringSubmatch(filepath.Base(file)); m != nil {
			if n, _ := strconv.Atoi(m[1]); n > newest {
				newest, log = n, file
			}
		}
	}
	if log == "" {
		return "", errors.New("找不到 dsh 的会话记录")
	}
	return log, nil
}

func recorded(raw []byte) host.Line {
	var row struct {
		Type string `json:"type"`
		Time int64  `json:"time"`
		Data struct {
			Content any `json:"content"`
		} `json:"data"`
	}
	if json.Unmarshal(raw, &row) != nil {
		return host.Line{}
	}
	var l host.Line
	if row.Time != 0 {
		l.At = time.UnixMilli(row.Time)
	}
	switch row.Type {
	case "user/message":
		l.Heard = host.Texts(row.Data.Content)
	case "turn/end":
		l.Asked = true
	}
	return l
}
