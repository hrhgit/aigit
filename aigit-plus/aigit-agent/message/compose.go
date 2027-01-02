package message

import (
	"fmt"
	"regexp"
	"slices"
	"strings"
	"unicode/utf8"
)

const (
	// MaxText 是一次附话最多多少字，Claude Code 单个 hook 的上限。
	MaxText = 10000
	// MaxNote 是一家只要它看看的话，一次最多多少字。
	MaxNote = 1000
	// minShare 是一句话再怎么挤也留这么多字，不够就等下一次。
	minShare = 120
)

// Mark 是一句话在会话里的记号，凭它在宿主报来的内容和会话记录里认出这句话。
func (m *Message) Mark() string { return "· " + m.ID + "]" }

var marked = regexp.MustCompile(`· ([0-9a-f]{16})\]`)

// Marks 找出一段文字里的记号。
func Marks(text string) (ids []string) {
	for _, m := range marked.FindAllStringSubmatch(text, -1) {
		if !slices.Contains(ids, m[1]) {
			ids = append(ids, m[1])
		}
	}
	return ids
}

// Compose 把几句话合成一条，按发送者分段，要动手的在前。room 是还能写多少字。
// 放不下的在 rest 里，留到下一次。
func Compose(all []*Message, room int) (text string, used, rest []*Message) {
	all = slices.Clone(all)
	first := map[string]int{}
	for i, m := range all {
		if _, ok := first[m.From]; !ok {
			first[m.From] = i
		}
	}
	slices.SortStableFunc(all, func(a, b *Message) int {
		if a.Need != b.Need {
			return strings.Compare(string(a.Need), string(b.Need)) // act 排在 read 前面
		}
		return first[a.From] - first[b.From]
	})
	notes := shares(all)
	var parts []string
	for _, m := range all {
		head := "[" + m.From + " " + m.Mark() + " "
		if m.Again {
			head += "（可能已经送到过，办过就不用再办）"
		}
		left := room - utf8.RuneCountInString(head) - 2
		limit := left
		if m.Need == Read {
			limit = min(left, notes[m])
		}
		size := utf8.RuneCountInString(m.Text)
		if left < min(size, minShare) {
			rest = append(rest, m)
			continue
		}
		part := head + Clip(m.Text, limit, "aigit agent messages "+m.ID)
		room -= utf8.RuneCountInString(part) + 2
		parts, used = append(parts, part), append(used, m)
	}
	return strings.Join(parts, "\n\n"), used, rest
}

// shares 把一家的字数分给它的几句话：短的先拿够，省下的给长的。
func shares(all []*Message) map[*Message]int {
	by := map[string][]*Message{}
	for _, m := range all {
		if m.Need == Read {
			by[m.From] = append(by[m.From], m)
		}
	}
	got := map[*Message]int{}
	for _, mine := range by {
		slices.SortStableFunc(mine, func(a, b *Message) int {
			return utf8.RuneCountInString(a.Text) - utf8.RuneCountInString(b.Text)
		})
		room := MaxNote
		for i, m := range mine {
			share := max(room/(len(mine)-i), minShare)
			got[m] = share
			room -= min(share, utf8.RuneCountInString(m.Text))
		}
	}
	return got
}

// Clip 太长时留头尾，写明用哪条命令看全文。
func Clip(text string, limit int, whole string) string {
	runes := []rune(text)
	if len(runes) <= limit {
		return text
	}
	gap := fmt.Sprintf("\n…（共 %d 字，全文：%s）…\n", len(runes), whole)
	keep := max(0, limit-utf8.RuneCountInString(gap))
	head := keep * 2 / 3
	return string(runes[:head]) + gap + string(runes[len(runes)-(keep-head):])
}
