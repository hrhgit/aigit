package main

import (
	"cmp"
	"errors"
	"fmt"
	"math"
	"os"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type filter struct {
	object, scene, doc, machine, since, until string
	all                                       bool
	limit                                     int
}

func (f filter) history(file string) ([]entry, error) {
	files := []string{file}
	if !f.all {
		if _, err := os.Stat(file); errors.Is(err, os.ErrNotExist) {
			return []entry{}, nil
		}
	}
	if f.all {
		var err error
		if files, err = repositories(); err != nil {
			return nil, err
		}
	}
	var terms []string
	var args []any
	for _, p := range []struct{ clause, value string }{
		{"object=?", f.object}, {"scene=?", f.scene}, {"machine=?", f.machine}, {"id IN (SELECT id FROM documents WHERE path=?)", f.doc},
	} {
		if p.value != "" {
			terms = append(terms, p.clause)
			args = append(args, p.value)
		}
	}
	for _, p := range []struct{ clause, value string }{{"at>=?", f.since}, {"at<?", f.until}} {
		if p.value != "" {
			at, err := utc(p.value)
			if err != nil {
				return nil, err
			}
			terms = append(terms, p.clause)
			args = append(args, at)
		}
	}
	where := ""
	if len(terms) > 0 {
		where = "WHERE " + strings.Join(terms, " AND ")
	}
	where += " ORDER BY at DESC,id DESC"
	if f.limit > 0 {
		where += " LIMIT ?"
		args = append(args, f.limit)
	}
	result := []entry{}
	for _, file := range files {
		items, err := query(file, where, args...)
		if err != nil {
			return nil, err
		}
		result = append(result, items...)
	}
	slices.SortFunc(result, func(a, b entry) int {
		return cmp.Or(cmp.Compare(b.At, a.At), cmp.Compare(b.ID, a.ID), cmp.Compare(a.Repository, b.Repository))
	})
	if f.limit > 0 && len(result) > f.limit {
		result = result[:f.limit]
	}
	return result, nil
}

type change struct {
	Unit    string   `json:"unit"`
	Before  float64  `json:"before"`
	After   float64  `json:"after"`
	Delta   float64  `json:"delta"`
	Percent *float64 `json:"percent"`
}

func median(values []float64) float64 {
	sorted := slices.Clone(values)
	slices.Sort(sorted)
	mid := len(sorted) / 2
	if len(sorted)%2 != 0 {
		return sorted[mid]
	}
	a, b := sorted[mid-1], sorted[mid]
	if math.Signbit(a) == math.Signbit(b) {
		return a + (b-a)/2
	}
	return (a + b) / 2
}

func compare(file string, ids []string) (map[string]any, string, error) {
	if len(ids) < 1 || len(ids) > 2 {
		return nil, "", kit.Errorf("usage", "用法：aigit sample compare [旧编号] 新编号")
	}
	get := func(where string, args ...any) (entry, error) {
		rows, err := query(file, where, args...)
		if err != nil {
			return entry{}, err
		}
		if len(rows) == 0 {
			return entry{}, kit.Errorf("missing", "找不到指定采样或更早的同条件采样")
		}
		return rows[0], nil
	}
	after, err := get("WHERE id=?", ids[len(ids)-1])
	if err != nil {
		return nil, "", err
	}
	var before entry
	if len(ids) == 2 {
		before, err = get("WHERE id=?", ids[0])
	} else {
		before, err = get(`WHERE object=? AND scene=? AND version=? AND machine=? AND platform=? AND (at,id)<(?,?)
 ORDER BY at DESC,id DESC LIMIT 1`, after.Object, after.Scene, after.Version, after.Machine, after.Platform, after.At, after.ID)
	}
	if err != nil {
		return nil, "", err
	}
	if before.Object != after.Object {
		return nil, "", kit.Errorf("object", "两次采样属于不同对象")
	}
	differences := []string{}
	skipped := map[string]string{}
	if before.Scene != after.Scene {
		differences = append(differences, "场景")
	}
	if before.Version != after.Version {
		differences = append(differences, "场景版本")
	}
	if before.Machine != after.Machine {
		differences = append(differences, "机器")
	}
	if before.Platform != after.Platform {
		differences = append(differences, "平台")
	}
	lines := []string{before.ID + " → " + after.ID}
	if len(differences) > 0 {
		lines = append(lines, "有差异的条件："+strings.Join(differences, "、"))
	}
	changes := map[string]change{}
	var names []string
	for name := range before.Metrics {
		names = append(names, name)
	}
	for name := range after.Metrics {
		if _, ok := before.Metrics[name]; !ok {
			names = append(names, name)
		}
	}
	slices.Sort(names)
	for _, name := range names {
		a, b := before.Metrics[name], after.Metrics[name]
		if a.Unit == "" || a.Unit != b.Unit {
			skipped[name] = "unit_mismatch"
			if a.Unit == "" || b.Unit == "" {
				skipped[name] = "missing"
			}
			lines = append(lines, name+" 缺少读数或单位不一致")
			continue
		}
		x, y := median(a.Values), median(b.Values)
		c := change{Unit: a.Unit, Before: x, After: y, Delta: y - x}
		if math.IsInf(c.Delta, 0) {
			return nil, "", kit.Errorf("metric", "%s 差值超出数值范围", name)
		}
		line := fmt.Sprintf("%s  %g → %g %s  差值 %+g", name, x, y, c.Unit, c.Delta)
		if x != 0 {
			pct := c.Delta / math.Abs(x) * 100
			if !math.IsInf(pct, 0) {
				c.Percent = &pct
				line += fmt.Sprintf("  %+.2f%%", pct)
			}
		}
		changes[name] = c
		lines = append(lines, line)
	}
	if len(changes) == 0 {
		lines = append(lines, "没有单位相同的共同指标")
	}
	return map[string]any{"ok": true, "before": before, "after": after, "differences": differences, "changes": changes, "skipped": skipped}, strings.Join(lines, "\n"), nil
}
