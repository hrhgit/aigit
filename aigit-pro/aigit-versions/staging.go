package main

import (
	"maps"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

// 每轮只索引一次。按改动号或源机的 pin 组取引用，保留每个名字的独立寿命。
type staging struct {
	prefix string
	before map[string]string
	groups map[string]map[string]string
}

func (s *staging) read(g *kit.Git, prefix string) error {
	refs, err := g.ListRefs(prefix)
	if err != nil {
		return err
	}
	s.prefix, s.before = prefix, refs
	s.groups = make(map[string]map[string]string)
	for ref, oid := range refs {
		group, _, _ := strings.Cut(strings.TrimPrefix(ref, prefix), "/")
		s.set(group, ref, oid)
	}
	return nil
}

func (s *staging) set(group, ref, oid string) {
	if s.groups[group] == nil {
		s.groups[group] = make(map[string]string)
	}
	s.groups[group][ref] = oid
}

func (s *staging) keep(group, oid string) {
	s.set(group, s.prefix+group+"/"+oid, oid)
}

func (s *staging) drop(group, keep string) {
	if keep == "" {
		delete(s.groups, group)
		return
	}
	for ref := range s.groups[group] {
		if ref != s.prefix+group+"/"+keep {
			delete(s.groups[group], ref)
		}
	}
}

// 固定版先保护，再发草稿。只写有变化的引用，带上原值以免覆盖并发更新。
func (s *staging) write(g *kit.Git) error {
	after := make(map[string]string, len(s.before))
	for _, refs := range s.groups {
		maps.Copy(after, refs)
	}
	var changed []string
	for ref, oid := range after {
		if s.before[ref] != oid {
			changed = append(changed, ref)
		}
	}
	for ref := range s.before {
		if _, ok := after[ref]; !ok {
			changed = append(changed, ref)
		}
	}
	if len(changed) == 0 {
		return nil
	}
	slices.Sort(changed)
	var commands strings.Builder
	for _, ref := range changed {
		old, oid := s.before[ref], after[ref]
		if strings.ContainsRune(ref, 0) {
			return kit.Errorf("git", "暂存引用名无效：%q", ref)
		}
		if oid == "" {
			commands.WriteString("delete " + ref + "\x00" + old + "\x00")
			continue
		}
		if old == "" {
			old = strings.Repeat("0", len(oid))
		}
		commands.WriteString("update " + ref + "\x00" + oid + "\x00" + old + "\x00")
	}
	if _, err := g.Run([]byte(commands.String()), "update-ref", "--stdin", "-z"); err != nil {
		return err
	}
	// 重新核对实际引用。新出现的名字不纳入这一轮的清理范围。
	actual, err := g.ListRefs(s.prefix)
	if err != nil {
		return err
	}
	for ref, oid := range after {
		if actual[ref] != oid {
			return kit.Errorf("git", "暂存引用 %s 写入后不一致", ref)
		}
	}
	for ref := range s.before {
		if actual[ref] != after[ref] {
			return kit.Errorf("git", "暂存引用 %s 写入后不一致", ref)
		}
	}
	s.before = after
	return nil
}

// 只有已接受的有效单子能释放固定版。暂停、缺单、未知格式均保留。
// 普通草稿的孤儿按现有规则清理，已知归属但缺单的改动保留。
func (r *receiver) cleanup(sources map[string]string) error {
	if len(r.staging.groups) == 0 {
		return nil
	}
	needed := make(map[string]bool)
	all := false
	for group := range r.staging.groups {
		if machine, pin := strings.CutPrefix(group, "pin-"); pin {
			needed[machine] = true
		} else if c, known := r.open[group]; known {
			needed[c.Dir.Owner(r.local)] = true
		} else {
			all = true
			break
		}
	}
	var ids []string
	for machine, oid := range sources {
		if machine != r.local && (all || needed[machine]) {
			ids = append(ids, oid)
		}
	}
	if err := r.sheets.Load(r.repo, ids); err != nil {
		return err
	}
	keep := make(map[string]bool)
	uncertain := false
	confirmed := make(map[string]bool)
	for machine, oid := range sources {
		if machine == r.local || (!all && !needed[machine]) {
			continue
		}
		sheet := r.sheets.Parsed[oid]
		if sheet == nil || sheet.Unsupported != nil {
			uncertain = true
			continue
		}
		group := multi.PinGroup(machine)
		if m := sheet.Active; m != nil {
			if m.Paused {
				uncertain = true
				continue
			}
			for _, ver := range m.Offer.Pins {
				keep[r.staging.prefix+group+"/"+ver] = true
			}
			for id, c := range m.Offer.Changes {
				if c.Latest != nil {
					keep[r.staging.prefix+id+"/"+*c.Latest] = true
				}
			}
		}
		confirmed[machine] = true
	}
	for group, refs := range r.staging.groups {
		if machine, pin := strings.CutPrefix(group, "pin-"); pin {
			if !confirmed[machine] {
				continue
			}
		} else if c, known := r.open[group]; known {
			if !confirmed[c.Dir.Owner(r.local)] {
				continue
			}
		} else if uncertain || len(confirmed) == 0 {
			// 接收方还没发布过的草稿没有归属记录。
			continue
		}
		for ref := range refs {
			if !keep[ref] {
				delete(refs, ref)
			}
		}
	}
	return nil
}
