package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 落地被别人撤回时说什么。原作者只在下一轮开始时看到一句事实，不叫醒它，
// 它离开了就留着。作者不在时，谁先碰到相关文件谁看到一次中性提示，
// 作者那条不受影响。这两条分别按提交里记的人生成，不从提示文字倒推。

const undoneFile = "reverted.json"

// keepUndone 是说完的撤回还记多久。没说成的一直留着。
const keepUndone = 30 * 24 * time.Hour

type undoneBook struct {
	Format int          `json:"format"`
	Items  []undoneItem `json:"items"`
	path   string
}

// undoneItem 是一笔被撤回的落地。
type undoneItem struct {
	Landing string   `json:"landing"`
	Undo    string   `json:"undo"` // 撤回提交，一个可以撤掉几笔
	Title   string   `json:"title"`
	Author  string   `json:"author"` // 空的是不知道
	By      string   `json:"by"`
	Paths   []string `json:"paths"`
	At      int64    `json:"at"`
	Sent    bool     `json:"sent"` // 给作者的那句已经交给底座
	Open    bool     `json:"open"` // 作者不在，还没有别人碰到
}

func readUndone(repo string) (*undoneBook, error) {
	b := &undoneBook{Format: 1, path: filepath.Join(repo, "aigit", "autoland", undoneFile)}
	data, err := os.ReadFile(b.path)
	if os.IsNotExist(err) {
		return b, nil
	}
	if err == nil {
		err = kit.Decode(data, b)
	}
	if err == nil && b.Format != 1 {
		err = kit.Errorf("format", "无法读取 %s 的格式 %d", b.path, b.Format)
	}
	return b, err
}

func (b *undoneBook) save() error {
	old := time.Now().Add(-keepUndone).UnixMilli()
	b.Items = slices.DeleteFunc(b.Items, func(i undoneItem) bool { return i.Sent && i.At < old })
	data, err := json.Marshal(b)
	if err != nil {
		return err
	}
	return kit.WriteFileAtomic(b.path, data, false)
}

// undone 处理和撤回有关的几种事件，别的事件很快放过。
func undone(p *kit.Peer, e event) error {
	if !slices.Contains([]string{"aigit.reverted", "turn.start", "session.end", "tool.end"}, e.Type) {
		return nil
	}
	b, err := readUndone(e.Repo)
	if err != nil || len(b.Items) == 0 && e.Type != "aigit.reverted" {
		return err
	}
	switch e.Type {
	case "aigit.reverted":
		return b.reverted(p, e)
	case "turn.start":
		return b.owed(p, e)
	case "session.end":
		return b.left(p, e)
	}
	return b.touched(p, e)
}

func (b *undoneBook) reverted(p *kit.Peer, e event) error {
	var d struct {
		Landing string `json:"landing"`
		Main    string `json:"main"`
	}
	if err := kit.Decode(e.Data, &d); err != nil {
		return err
	}
	i := slices.IndexFunc(b.Items, func(i undoneItem) bool { return i.Landing == d.Landing && i.Undo == d.Main })
	if i < 0 {
		item, parked, err := facts(e.Repo, d.Landing, d.Main)
		if err != nil {
			return err
		}
		// 停放的由 aigit-fix 叫回原会话，自己撤的自己知道。
		if parked || item.Author != "" && item.Author == item.By {
			return nil
		}
		item.At = time.Now().UnixMilli()
		if item.Author == "" {
			item.Sent, item.Open = true, true
		} else if item.Open, err = p.Left(e.Dir, item.Author); err != nil {
			return err
		}
		// 先存下，话没送成也还记得欠着。
		i, b.Items = len(b.Items), append(b.Items, item)
		if err := b.save(); err != nil {
			return err
		}
	}
	if b.Items[i].Sent {
		return nil
	}
	return b.tellAuthor(p, e.Dir, d.Main, b.Items[i].Author)
}

// facts 从提交里读出这笔落地是谁的、改了什么，又是谁撤的。
func facts(repo, landing, undo string) (item undoneItem, parked bool, err error) {
	read := func(commit string, format string) ([]string, error) {
		out, err := kit.GitAt(repo, "读提交", nil, nil, "show", "-s", "--format="+format, commit, "--")
		return strings.Split(strings.TrimRight(string(out), "\n"), "\x00"), err
	}
	const agent = "%(trailers:key=Aigit-Agent,valueonly,separator=%x1f)"
	was, err := read(landing, "%s%x00"+agent)
	if err != nil {
		return item, false, err
	}
	by, err := read(undo, agent+"%x00%(trailers:key=Aigit-Parked,valueonly,separator=%x1f)")
	if err != nil {
		return item, false, err
	}
	names, err := kit.GitAt(repo, "读改到的文件", nil, nil, "diff", "--name-only", "-z", "--no-renames", landing+"^1", landing, "--")
	if err != nil {
		return item, false, err
	}
	paths := strings.FieldsFunc(string(names), func(r rune) bool { return r == 0 })
	item = undoneItem{Landing: landing, Undo: undo, Title: was[0], Author: was[1], By: by[0], Paths: paths}
	return item, slices.Contains(strings.Split(by[1], "\x1f"), landing), nil
}

func (i undoneItem) fact() string {
	text := "“" + i.Title + "”"
	if len(i.Paths) > 0 {
		text += "（改了 " + kit.PathList(i.Paths, "") + "）"
	}
	return text + "被撤回了，原来的内容用 git show " + i.Landing[:min(len(i.Landing), 12)] + " 看"
}

// tellAuthor 把同一次撤回里这个作者的几笔合成一条。没见过的会话先欠着。
func (b *undoneBook) tellAuthor(p *kit.Peer, cwd, undo, author string) error {
	var all, landings []string
	for _, i := range b.Items {
		if i.Undo == undo && i.Author == author {
			all, landings = append(all, i.fact()), append(landings, i.Landing)
		}
	}
	err := p.Say(cwd, kit.Say{
		To: author, Text: "你落地的" + strings.Join(all, "。另外，") + "。", Need: "read",
		When: []any{map[string]string{"type": "turn.start"}}, Key: authorKey(undo),
		ID: "autoland/" + authorKey(undo) + "/" + author + "/" + digest(strings.Join(landings, "\n")),
	})
	if kit.IsCode(err, "no_session") {
		return nil
	}
	if err != nil {
		return err
	}
	for n := range b.Items {
		if i := &b.Items[n]; i.Undo == undo && i.Author == author {
			i.Sent = true
		}
	}
	return b.save()
}

func authorKey(undo string) string { return "reverted/" + undo }

// owed 在会话开始新的一轮时，补上当初底座还不认识它、没能交出去的。
func (b *undoneBook) owed(p *kit.Peer, e event) error {
	for _, i := range slices.Clone(b.Items) {
		if i.Author == e.Session && !i.Sent {
			if err := b.tellAuthor(p, e.Dir, i.Undo, i.Author); err != nil {
				return err
			}
		}
	}
	return nil
}

// left 在作者离开时，看有没有它还没看到的。有就让先碰到文件的人看一次。
func (b *undoneBook) left(p *kit.Peer, e event) error {
	mine := func(i undoneItem) bool { return i.Author == e.Session && !i.Open }
	if !slices.ContainsFunc(b.Items, mine) {
		return nil
	}
	waiting, err := p.Waiting(e.Dir, e.Session)
	if err != nil {
		return err
	}
	for n := range b.Items {
		i := &b.Items[n]
		if mine(*i) && slices.ContainsFunc(waiting, func(m kit.Said) bool {
			return m.From == "autoland" && value(m.Key) == authorKey(i.Undo) && !m.Over()
		}) {
			i.Open = true
		}
	}
	return b.save()
}

// touched 是有人读写了文件。命令碰了哪些文件认不出时，这里也不知道。
func (b *undoneBook) touched(p *kit.Peer, e event) error {
	if e.Inferred || !slices.ContainsFunc(b.Items, func(i undoneItem) bool { return i.Open }) {
		return nil
	}
	var t struct {
		Reads []struct {
			Path   string `json:"path"`
			Search bool   `json:"search" kit:"default"`
		} `json:"reads" kit:"optional"`
		Writes *[]string `json:"writes" kit:"nullable"`
	}
	if err := kit.Decode(e.Data, &t); err != nil {
		return err
	}
	var paths []string
	for _, r := range t.Reads {
		if !r.Search {
			paths = append(paths, r.Path)
		}
	}
	if t.Writes != nil {
		paths = append(paths, *t.Writes...)
	}
	var all, landings []string
	for n := range b.Items {
		i := &b.Items[n]
		if !i.Open || e.Session == i.Author || e.Session == i.By || !slices.ContainsFunc(i.Paths, func(path string) bool { return slices.Contains(paths, path) }) {
			continue
		}
		i.Open = false
		all, landings = append(all, i.fact()), append(landings, i.Landing)
	}
	if len(all) == 0 {
		return nil
	}
	err := p.Say(e.Dir, kit.Say{
		To: e.Session, Actor: e.Actor, Text: "供参考：之前落地的" + strings.Join(all, "。另外，") + "。", Need: "read", When: []any{"next"},
		ID: fmt.Sprintf("autoland/reverted/files/%s", digest(strings.Join(landings, "\n"))),
	})
	if kit.IsCode(err, "no_actor") {
		return nil // 子 agent 刚好结束了，留给下一个碰到的
	}
	if err != nil {
		return err
	}
	return b.save()
}
