package main

import (
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 同一主干上的补交可能来自不同父链。只在需要查先后时读父关系，
// 不把日志的排列次序当作祖先关系。工作目录交接仍用单次 merge-base。
type ancestry struct {
	parents map[string][]string
	answers map[[2]string]bool
}

func (t *trunk) contains(r repository, from, to string) bool {
	if t == nil || t.Main == nil || !kit.ValidOID(from) || !kit.ValidOID(to) {
		return false
	}
	if t.graph == nil {
		data, err := r.git.Run(nil, "rev-list", "--parents", *t.Main, "--")
		if err != nil {
			return false
		}
		t.graph = &ancestry{parents: map[string][]string{}, answers: map[[2]string]bool{}}
		for line := range strings.Lines(string(data)) {
			ids := strings.Fields(line)
			t.graph.parents[ids[0]] = ids[1:]
		}
	}
	g := t.graph
	if to == *t.Main {
		_, ok := g.parents[from]
		return ok
	}
	key := [2]string{from, to}
	if yes, ok := g.answers[key]; ok {
		return yes
	}
	yes := g.reaches(from, to)
	g.answers[key] = yes
	return yes
}

func (g *ancestry) reaches(from, to string) bool {
	seen := map[string]bool{}
	stack := []string{to}
	for len(stack) > 0 {
		cur := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if seen[cur] {
			continue
		}
		if cur == from {
			return true
		}
		seen[cur] = true
		stack = append(stack, g.parents[cur]...)
	}
	return false
}
