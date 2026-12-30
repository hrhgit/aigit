package main

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/v2"
	"fmt"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 用多机事实传递查询与经过筛选的回答。请求人取走回答后撤掉请求，对方在下次同步时撤掉回答。

const (
	factRef    = "refs/aigit/facts/logs"
	factKey    = "aigit-multi.fact.logs"
	refreshKey = "aigit-multi.factRefresh.logs"
	// 只在第一次登记时有事做，之后每次都是空跑，所以隔一天才叫一次。没叫过时下一轮就会叫。
	refreshSeconds = "86400"
	mailFormat     = 1
)

type request struct {
	On     string `json:"on"`
	Filter filter `json:"filter"`
	// 每次请求都有自己的号，防止上一次的迟到回答被当成新结果。
	ID string `json:"id"`
}

type reply struct {
	ID     string `json:"id"`
	Answer answer `json:"answer"`
}

// mail 是一台机器发出去的全部查询和回答，和 Rust 写的旧版格式相同，新旧机器可以互查。
type mail struct {
	Format  uint32             `json:"format"`
	Machine string             `json:"machine"`
	Queries map[string]request `json:"queries"`
	Replies map[string]reply   `json:"replies"`
}

func decodeMail(data []byte, machine string) (*mail, error) {
	var m mail
	if err := kit.Decode(data, &m); err != nil {
		return nil, kit.Errorf("format", "机器 %s 的日志查询格式不兼容，请核对 aigit-logs 版本", machine)
	}
	if m.Format != mailFormat || m.Machine != machine {
		return nil, kit.Errorf("format", "机器 %s 的日志查询版本或来源不符", machine)
	}
	return &m, nil
}

func readMail(git *kit.Git, oid, machine string) (*mail, error) {
	if !kit.ValidOID(oid) {
		return nil, kit.Errorf("protocol", "日志查询的对象号无效")
	}
	data, err := git.Run(nil, "cat-file", "blob", oid)
	if err != nil {
		return nil, err
	}
	return decodeMail(data, machine)
}

// update 拿着锁改本机发出去的那一份。
func update(git *kit.Git, me string, change func(*mail) error) error {
	held, err := kit.Lock(filepath.Join(git.DataDir(), "logs", "write.lock"))
	if err != nil {
		return err
	}
	defer held.Unlock()
	before, err := git.ReadRef(factRef)
	if err != nil {
		return err
	}
	m := &mail{Format: mailFormat, Machine: me, Queries: map[string]request{}, Replies: map[string]reply{}}
	if before != nil {
		if m, err = readMail(git, *before, me); err != nil {
			return err
		}
	}
	if err := change(m); err != nil {
		return err
	}
	data, err := json.Marshal(m, json.Deterministic(true))
	if err != nil {
		return err
	}
	oid, err := git.WriteBlob(data)
	if err != nil || before != nil && *before == oid {
		return err
	}
	_, err = git.Run(nil, "update-ref", factRef, oid)
	return err
}

type peerError struct {
	Machine string `json:"machine"`
	Error   string `json:"error"`
	Text    string `json:"text"`
}

// serve 答多机插件的 multi-facts。
func serve(git *kit.Git) (any, error) {
	input, err := io.ReadAll(os.Stdin)
	if err != nil {
		return nil, err
	}
	var asked struct {
		Protocol uint32            `json:"protocol"`
		Op       string            `json:"op"`
		Machine  string            `json:"machine"`
		Sources  map[string]string `json:"sources" kit:"optional"`
	}
	if err := kit.Decode(input, &asked); err != nil {
		return nil, err
	}
	if asked.Protocol != 1 {
		return nil, kit.Errorf("protocol", "日志查询需要 multi-facts v1")
	}
	problems := []peerError{}
	switch asked.Op {
	case "refresh":
		have, err := git.ReadRef(factRef)
		if err != nil {
			return nil, err
		}
		if have == nil {
			if err := update(git, asked.Machine, func(*mail) error { return nil }); err != nil {
				return nil, err
			}
		}
	case "receive":
		if problems, err = receive(git, asked.Machine, asked.Sources); err != nil {
			return nil, err
		}
	default:
		return nil, kit.Errorf("protocol", "日志查询需要 refresh 或 receive")
	}
	return map[string]any{
		"ok": true, "protocol": 1, "op": asked.Op, "result": map[string]any{"peer_errors": problems},
	}, nil
}

// receive 读各机发来的查询，答问到本机的，撤掉对方已经取走的回答。
func receive(git *kit.Git, me string, sources map[string]string) ([]peerError, error) {
	problems := []peerError{}
	var from, oids []string
	for _, machine := range slices.Sorted(maps.Keys(sources)) {
		if oid := sources[machine]; kit.ValidOID(oid) {
			from, oids = append(from, machine), append(oids, oid)
		} else {
			problems = append(problems, peerError{machine, "protocol", "日志查询的对象号无效"})
		}
	}
	objects, err := git.Objects(oids)
	if err != nil {
		return nil, err
	}
	err = update(git, me, func(m *mail) error {
		maps.DeleteFunc(m.Replies, func(key string, _ reply) bool {
			machine, _, found := strings.Cut(key, "/")
			_, known := sources[machine]
			return !found || !known
		})
		var logs []kit.Row
		loaded := false
		for i, machine := range from {
			incoming, err := decodeObject(objects[i], machine)
			if err != nil {
				e := kit.AsError(err)
				problems = append(problems, peerError{machine, e.Code, e.Message})
				continue
			}
			prefix := machine + "/"
			maps.DeleteFunc(m.Replies, func(key string, _ reply) bool {
				_, wanted := incoming.Queries[key]
				return strings.HasPrefix(key, prefix) && !wanted
			})
			for key, asked := range incoming.Queries {
				if asked.On != me || !strings.HasPrefix(key, prefix) || m.Replies[key].ID == asked.ID {
					continue
				}
				if !loaded {
					logs, loaded = git.Logs(), true
				}
				m.Replies[key] = reply{ID: asked.ID, Answer: *asked.Filter.pick(logs)}
			}
		}
		return nil
	})
	return problems, err
}

func decodeObject(data []byte, machine string) (*mail, error) {
	if data == nil {
		return nil, kit.Errorf("git", "缺少日志查询对象")
	}
	return decodeMail(data, machine)
}

// machines 问多机插件有哪些机器。
func machines(dir string) ([]kit.Machine, error) {
	var said struct {
		Installed *bool         `json:"installed"`
		Versions  *bool         `json:"versions"`
		Machines  []kit.Machine `json:"machines" kit:"optional"`
	}
	if err := kit.Aigit(dir, &said, "multi", "machines", "--json"); err != nil {
		return nil, kit.Errorf("no_multi", "跨机看日志需要安装并启用多机插件 aigit-multi")
	}
	if !kit.Says(said.Installed) || !kit.Says(said.Versions) {
		return nil, kit.Errorf("no_multi", "跨机看日志需要启用多机同步和现状单，见 aigit multi")
	}
	return said.Machines, nil
}

// own 是本机的机器号。
func own(dir string) (string, error) {
	var said struct {
		Machine *string `json:"machine"`
	}
	if err := kit.Request(dir, map[string]any{"op": "main"}, &said); err != nil {
		return "", err
	}
	if said.Machine == nil {
		return "", kit.Errorf("machine", "没有本机号")
	}
	return *said.Machine, nil
}

func install(git *kit.Git, dir string) error {
	if _, err := machines(dir); err != nil {
		return err
	}
	me, err := own(dir)
	if err != nil {
		return err
	}
	managed, err := git.Managed()
	if err != nil {
		return err
	}
	if managed {
		return kit.Errorf("managed", "仓库统一管理设置，请用 aigit settings on %s 和 aigit settings set %s -- %s",
			factKey, refreshKey, refreshSeconds)
	}
	if err := git.SetConfig(factKey, "v1:both"); err != nil {
		return err
	}
	if err := git.SetConfig(refreshKey, refreshSeconds); err != nil {
		return err
	}
	return update(git, me, func(*mail) error { return nil })
}

// query 查另一台机器。问的就是本机时给出 nil，由调用的一方读本机日志。
func query(git *kit.Git, dir, name string, want filter) (*answer, string, error) {
	known, err := machines(dir)
	if err != nil {
		return nil, "", err
	}
	me, err := own(dir)
	if err != nil {
		return nil, "", err
	}
	if name == me || name == "self" {
		return nil, "", nil
	}
	peer, err := kit.FindMachine(known, name)
	if err != nil {
		return nil, "", err
	}
	on := *peer.ID
	if on == me {
		return nil, "", nil
	}
	if kit.Says(peer.MissingOnRemote) {
		return nil, "", kit.Errorf("offline", "远端上找不到机器 %s 的现状单，请检查对方的同步状态", name)
	}
	if kit.Says(peer.Stale) {
		return nil, "", kit.Errorf("offline", "机器 %s 长时间未同步，请检查对方的同步状态", name)
	}
	if mode, err := git.Config(factKey); err != nil {
		return nil, "", err
	} else if mode == nil || *mode != "v1:both" {
		return nil, "", kit.Errorf("not_registered", "请先在本机执行 aigit logs --enable-remote，启用跨机日志查询")
	}
	oid := peer.FactOIDs["logs"]
	if oid == nil {
		return nil, "", kit.Errorf("no_remote_logs",
			"机器 %s 未发布日志查询能力，可能版本太旧或尚未启用。请在对方运行 aigit logs --enable-remote 并同步", name)
	}
	incoming, err := readMail(git, *oid, on)
	if err != nil {
		return nil, "", err
	}
	asked, err := json.Marshal([]any{on, want}) // 同样的条件要得到同一个键
	if err != nil {
		return nil, "", err
	}
	sum := sha256.Sum256(asked)
	key := me + "/" + hex.EncodeToString(sum[:])
	var found *answer
	err = update(git, me, func(m *mail) error {
		if mine, sent := m.Queries[key]; sent {
			if got, back := incoming.Replies[key]; back && got.ID == mine.ID {
				delete(m.Queries, key)
				found = &got.Answer
			}
			return nil
		}
		id := make([]byte, 16)
		_, _ = rand.Read(id) // 从不出错
		m.Queries[key] = request{On: on, Filter: want, ID: fmt.Sprintf("%x", id)}
		return nil
	})
	if err == nil && found == nil {
		err = kit.Errorf("log_pending",
			"已向机器 %s 请求日志。两机同步后重试同一命令。若持续等待，请检查对方是否离线或已停止同步", name)
	}
	return found, on, err
}
