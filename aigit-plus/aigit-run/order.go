package main

import (
	"cmp"
	"slices"
)

// 谁能拿到大家都要的目录或名字。规则和证明见 formal/README.md，数值从哪来见
// docs/plan-native/test-scheduling.md。

// canStart 看这一刻轮没轮到 j。jobs 里可能有它早先存下的那份，以传进来的为准。
func canStart(j *job, jobs []*job) bool {
	line := reservations{busy: map[string]bool{}, owners: map[string][]*job{}, children: map[string][]*job{}}
	all := append(slices.DeleteFunc(slices.Clone(jobs), func(other *job) bool { return other.ID == j.ID }), j)
	for _, child := range all {
		if child.Parent != nil {
			line.children[*child.Parent] = append(line.children[*child.Parent], child)
		}
	}
	var waiting []*job
	for _, other := range all {
		if other == j || other.State == waitingState {
			waiting = append(waiting, other)
			continue
		}
		for _, name := range other.Resources {
			if len(line.children[other.ID]) > 0 {
				line.owners[name] = append(line.owners[name], other)
			} else {
				line.busy[name] = true
			}
		}
	}
	for _, other := range lineUp(waiting) {
		if ok := line.reserve(other); other == j {
			return ok
		}
	}
	return false
}

// lineUp 排先后。嵌套的命令按取号先走，别人可能正等着外层手里的东西。新来的按提交时间加
// 预计用时排，短的可以越过还没等够这个差的长的。用时未知的按大家的中位数算。
func lineUp(waiting []*job) []*job {
	var known []uint64
	for _, j := range waiting {
		if j.Parent == nil && j.EstimatedMS != nil {
			known = append(known, *j.EstimatedMS)
		}
	}
	slices.Sort(known)
	typical := uint64(0)
	if len(known) > 0 {
		typical = known[len(known)/2]
	}
	score := func(j *job) uint64 {
		if j.EstimatedMS != nil {
			return j.SubmittedAtMS + *j.EstimatedMS
		}
		return j.SubmittedAtMS + typical
	}
	slices.SortFunc(waiting, func(a, b *job) int {
		switch {
		case a.Parent != nil && b.Parent != nil:
			return cmp.Compare(a.Order, b.Order)
		case a.Parent != nil:
			return -1
		case b.Parent != nil:
			return 1
		}
		return cmp.Or(cmp.Compare(score(a), score(b)), cmp.Compare(a.Order, b.Order))
	})
	return waiting
}

type reservations struct {
	busy     map[string]bool
	owners   map[string][]*job // 里面还有嵌套命令的，手里的东西可以借给挡着它的那些
	children map[string][]*job
}

// reserve 按次序替每一家先占上，没轮到的也占，后来的就不能越过它。
func (r *reservations) reserve(j *job) bool {
	for _, name := range j.Resources {
		for _, owner := range r.owners[name] {
			if !r.dependsOn(owner, j) {
				return false
			}
		}
	}
	ok := true
	for _, name := range j.Resources {
		ok = ok && !r.busy[name]
		r.busy[name] = true
	}
	return ok
}

// dependsOn 看 owner 是不是在等 candidate 跑完。经过别的目录也算，两边互相等时才走得开。
func (r *reservations) dependsOn(owner, candidate *job) bool {
	if candidate.Parent == nil {
		return false
	}
	pending := []*job{owner}
	seen := map[string]bool{}
	for len(pending) > 0 {
		parent := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if seen[parent.ID] {
			continue
		}
		seen[parent.ID] = true
		for _, child := range r.children[parent.ID] {
			if child.ID == candidate.ID {
				return true
			}
			pending = append(pending, child)
			if child.State == waitingState {
				for _, name := range child.Resources {
					pending = append(pending, r.owners[name]...)
				}
			}
		}
	}
	return false
}
