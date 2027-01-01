package main

import (
	"cmp"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type object = map[string]any

const mainRef = "refs/aigit/main"

func now() int64        { return time.Now().Unix() }
func ptr[T any](v T) *T { return &v }
func value[T any](p *T) T {
	if p != nil {
		return *p
	}
	var zero T
	return zero
}

func equal[T comparable](a, b *T) bool { return a == b || a != nil && b != nil && *a == *b }
func first[T any](ps ...*T) *T {
	for _, p := range ps {
		if p != nil {
			return p
		}
	}
	return nil
}

func normalize(s string) string {
	if strings.HasPrefix(s, "\\\\?\\UNC\\") {
		return "\\\\" + s[8:]
	}
	return strings.TrimPrefix(s, "\\\\?\\")
}

func randomID(n int) string {
	data := make([]byte, n)
	_, _ = rand.Read(data)
	return hex.EncodeToString(data)
}

func digest(data []byte) string { return fmt.Sprintf("%x", sha256.Sum256(data)) }
func encode(v any) []byte {
	data, err := json.Marshal(v, json.Deterministic(true))
	if err != nil {
		panic(err)
	}
	return data
}

func asObject(v any) object {
	var obj object
	if err := kit.Decode(encode(v), &obj); err != nil {
		panic(err)
	}
	return obj
}

func readJSON(path string, v any) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	return kit.Decode(data, v)
}

func input(v any) error {
	data, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	return kit.Decode(data, v)
}

func warn(err error, format string, args ...any) {
	var code string
	if err != nil {
		code = kit.AsError(err).Code
	}
	text := fmt.Sprintf(format, args...)
	_, _ = fmt.Fprintln(os.Stderr, text)
	kit.Log(kit.LevelWarn, code, text)
}

func (p *plan) assigns() bool {
	return p.To != nil || p.Model != nil || p.Effort != nil || p.Speed != nil || p.On != nil
}

// headline 是列表和提醒里显示的一行：标题，没写就是目标的第一行。
func (p *plan) headline() string {
	if title := oneLine(value(p.Title)); title != "" {
		return title
	}
	line, _, _ := strings.Cut(strings.TrimSpace(value(p.Goal)), "\n")
	return strings.TrimSuffix(line, "\r")
}

func (p *plan) update(q plan) {
	p.Title = first(q.Title, p.Title)
	p.Goal = first(q.Goal, p.Goal)
	p.DoneWhen = first(q.DoneWhen, p.DoneWhen)
	p.Plan = first(q.Plan, p.Plan)
	p.Minutes = first(q.Minutes, p.Minutes)
	p.Follows = first(q.Follows, p.Follows)
	p.To = first(q.To, p.To)
	p.Model = first(q.Model, p.Model)
	p.Effort = first(q.Effort, p.Effort)
	p.Speed = first(q.Speed, p.Speed)
	p.On = first(q.On, p.On)
	if len(q.Bounds) > 0 {
		p.Bounds = q.Bounds
	}
	if len(q.Files) > 0 {
		p.Files = q.Files
	}
	if len(q.Alters) > 0 {
		p.Alters = q.Alters
	}
	if len(q.Tests) > 0 {
		p.Tests = q.Tests
	}
	if len(q.Parts) > 0 {
		p.Parts = q.Parts
	}
	if len(q.After) > 0 {
		p.After = q.After
		if p.Append != nil && !slices.Contains(p.After, *p.Append) {
			p.After = append(p.After, *p.Append)
		}
	}
}

func newCard(id string, p plan, agent *string, dir, main string, at int64) *card {
	return &card{Format: 2, ID: id, plan: p, Agent: agent, Dir: dir, Main: main, Start: at, last: at, State: active}
}

func queue(id string, p plan, by *string, main string) *card {
	c := newCard(id, p, nil, "", main, now())
	c.State = waiting
	c.By = by
	c.Published = ptr(c.Start)
	return c
}

func readCard(root, id string) (*card, error) {
	var c card
	err := readJSON(filepath.Join(root, id+".json"), &c)
	if c.Format != 2 && c.Format != 0 {
		return nil, kit.Errorf("format", "不支持的任务卡格式，需要格式 2，原文件已保留")
	}
	if err != nil {
		return nil, err
	}
	if err = c.validate(); err != nil {
		return nil, err
	}
	if c.ID != id || c.Goal == nil {
		return nil, kit.Errorf("format", "任务卡号或目标有误")
	}
	c.last = c.Start
	return &c, nil
}

func hintPath(root, owner string) string {
	return filepath.Join(root, "current", digest([]byte(owner)))
}

func (c *card) remember(root string) {
	owner := *first(c.Agent, &c.Dir)
	if owner == "" || c.ephemeral || c.machine != nil || c.On != nil {
		return
	}
	path := hintPath(root, owner)
	data, _ := os.ReadFile(path)
	if c.State == closed {
		if string(data) == c.ID {
			_ = os.Remove(path)
		}
	} else if string(data) != c.ID {
		_ = kit.WriteFileAtomic(path, []byte(c.ID), false)
	}
}

func confirmed(root string, agent *string, dir string) bool {
	for _, owner := range []*string{agent, &dir} {
		if owner == nil {
			continue
		}
		data, err := os.ReadFile(hintPath(root, *owner))
		if err != nil || len(data) != 8 {
			continue
		}
		if _, err = hex.DecodeString(string(data)); err != nil {
			continue
		}
		if c, err := readCard(root, string(data)); err == nil && c.State != closed && c.owns(agent, dir) {
			return true
		}
	}
	return false
}

func (c *card) save(root string) error {
	durable := c.Watch != nil && c.Dir == "" || c.Moving != nil || len(c.MoveResults) > 0 || len(c.HandoffReceipts) > 0
	if err := kit.WriteFileAtomic(filepath.Join(root, c.ID+".json"), encode(c), durable); err != nil {
		return err
	}
	c.remember(root)
	return nil
}

type repository struct {
	git        *kit.Git
	root, work string
}

func (r repository) lock() (*kit.FileLock, error) {
	return kit.Lock(filepath.Join(r.root, "write.lock"))
}

func (r repository) gitText(args ...string) (string, error) {
	out, err := r.git.Run(nil, args...)
	return strings.TrimRight(string(out), "\r\n"), err
}

func (r repository) main() (string, error) { return r.gitText("rev-parse", mainRef) }

type localCards struct {
	repository
	items                []*card
	problems, unreadable []string
}

func (r repository) local() (*localCards, error) {
	cs := &localCards{repository: r}
	entries, err := os.ReadDir(r.root)
	if err != nil && !os.IsNotExist(err) {
		return nil, err
	}
	for _, entry := range entries {
		id, ok := strings.CutSuffix(entry.Name(), ".json")
		if !ok {
			continue
		}
		c, err := readCard(r.root, id)
		if err != nil {
			msg := fmt.Sprintf("%s：%v", filepath.Join(r.root, entry.Name()), err)
			warn(nil, "%s", msg)
			cs.problems = append(cs.problems, msg)
			cs.unreadable = append(cs.unreadable, id)
			continue
		}
		cs.items = append(cs.items, c)
	}
	slices.SortFunc(cs.items, func(a, b *card) int { return cmp.Or(cmp.Compare(b.Start, a.Start), strings.Compare(a.ID, b.ID)) })
	return cs, nil
}

func (cs *localCards) id() string {
	for {
		id := randomID(4)
		if !slices.Contains(cs.unreadable, id) && !slices.ContainsFunc(cs.items, func(c *card) bool { return c.ID == id }) {
			return id
		}
	}
}

func (cs *localCards) owned(agent *string, dir string, fits func(*card) bool) *card {
	var fallback *card
	for _, c := range cs.items {
		if !c.ephemeral && c.owns(agent, dir) && fits(c) {
			if c.Agent != nil {
				return c
			}
			if fallback == nil {
				fallback = c
			}
		}
	}
	return fallback
}

func (cs *localCards) current(agent *string, dir string) *card {
	if c := cs.owned(agent, dir, func(c *card) bool { return c.State != closed && !c.awaiting() }); c != nil {
		return c
	}
	return cs.owned(agent, dir, func(c *card) bool { return c.State != closed })
}
