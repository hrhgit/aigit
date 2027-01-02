package main

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math"
	"os"
	"path"
	"runtime"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type metric struct {
	Unit   string    `json:"unit"`
	Values []float64 `json:"values"`
}

type document struct {
	Path    string `json:"path"`
	Section string `json:"section" kit:"default"`
	Commit  string `json:"commit" kit:"default"`
}

type scenario struct {
	Goal       string            `json:"goal"`
	Conditions map[string]string `json:"conditions"`
	Docs       []document        `json:"docs"`
}

type input struct {
	Object     string            `json:"object"`
	Scene      string            `json:"scene"`
	Goal       string            `json:"goal" kit:"default"`
	Conditions map[string]string `json:"conditions" kit:"default"`
	Docs       []document        `json:"docs" kit:"default"`
	Reports    []document        `json:"reports" kit:"default"`
	At         string            `json:"at" kit:"default"`
	Commit     string            `json:"commit" kit:"default"`
	Metrics    map[string]metric `json:"metrics" kit:"default"`
	Data       jsontext.Value    `json:"data,omitempty"`
}

type sample struct {
	ID       string            `json:"id"`
	Object   string            `json:"object"`
	Scene    string            `json:"scene"`
	Version  string            `json:"scene_version"`
	Scenario scenario          `json:"scenario"`
	Reports  []document        `json:"reports"`
	At       string            `json:"at"`
	Machine  string            `json:"machine"`
	Platform string            `json:"platform"`
	Commit   string            `json:"commit"`
	Metrics  map[string]metric `json:"metrics"`
	Data     jsontext.Value    `json:"data,omitempty"`
}

func encode(v any) ([]byte, error) {
	return json.Marshal(v, json.Deterministic(true))
}

func (s scenario) version() (string, error) {
	raw, err := encode(s)
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("%x", sha256.Sum256(raw)), nil
}

const timestamp = "2006-01-02T15:04:05.000000000Z"

func utc(at string) (string, error) {
	t, err := time.Parse(time.RFC3339Nano, at)
	if err != nil {
		return "", kit.Errorf("time", "采集时间须带时区，如 2027-01-02T10:30:00-08:00")
	}
	return t.UTC().Format(timestamp), nil
}

func (s sample) validate() error {
	if s.ID == "" || strings.TrimSpace(s.Object) == "" || strings.TrimSpace(s.Scene) == "" || strings.TrimSpace(s.Scenario.Goal) == "" || s.Machine == "" || s.Platform == "" || !kit.ValidOID(s.Commit) {
		return kit.Errorf("record", "缺少有效的编号、对象、场景、目标、机器、平台或提交号")
	}
	if at, err := utc(s.At); err != nil || at != s.At {
		return kit.Errorf("time", "采集时间无效")
	}
	if version, err := s.Scenario.version(); err != nil || version != s.Version {
		return kit.Errorf("record", "场景版本不符")
	}
	if len(s.Metrics) == 0 && len(s.Data) == 0 {
		return kit.Errorf("record", "请提供指标或原始数据")
	}
	for name, m := range s.Metrics {
		if strings.TrimSpace(name) == "" || strings.TrimSpace(m.Unit) == "" || len(m.Values) == 0 {
			return kit.Errorf("metric", "指标 %s 需要名称、单位和至少一个读数", name)
		}
		for _, v := range m.Values {
			if math.IsNaN(v) || math.IsInf(v, 0) {
				return kit.Errorf("metric", "指标 %s 需要有限数值", name)
			}
		}
	}
	for _, docs := range [][]document{s.Scenario.Docs, s.Reports} {
		for _, doc := range docs {
			if doc.Path == "" || strings.ContainsAny(doc.Path, "\\\x00") || path.IsAbs(doc.Path) || path.Clean(doc.Path) != doc.Path || strings.HasPrefix(doc.Path, "../") || doc.Path == "." || doc.Path == ".." || !kit.ValidOID(doc.Commit) {
				return kit.Errorf("doc", "请给出仓库内的文档路径和完整提交号：%s", doc.Path)
			}
		}
	}
	return nil
}

func (in input) prepare(g *kit.Git, previous *sample) (sample, error) {
	s := sample{ID: rand.Text(), Object: in.Object, Scene: in.Scene, At: in.At, Metrics: in.Metrics, Data: in.Data, Reports: in.Reports, Platform: runtime.GOOS + "/" + runtime.GOARCH}

	var err error

	if g.WorkTree == "" {
		return s, kit.Errorf("worktree", "请在工作目录中采集")
	}
	rev := in.Commit
	if rev == "" {
		rev = "HEAD"
	}
	head, _, err := g.WorkGit(g.WorkTree, "读取被测提交", nil, nil, "rev-parse", "--verify", "--end-of-options", rev+"^{commit}")
	if err != nil {
		return s, err
	}
	s.Commit = strings.TrimSpace(string(head))
	name, err := g.Config("aigit.machineName")
	if err != nil {
		return s, err
	}
	if name != nil {
		s.Machine = *name
	} else if s.Machine, err = os.Hostname(); err != nil {
		return s, err
	}
	if main, err := g.ReadRef("refs/aigit/main"); err != nil {
		return s, err
	} else if main != nil {
		var info struct {
			Machine string `json:"machine"`
		}
		if err = kit.Request(g.CommonDir, map[string]any{"op": "main"}, &info); err != nil {
			return s, err
		}
		s.Machine = info.Machine
	}
	if previous == nil && strings.TrimSpace(in.Goal) == "" {
		return s, kit.Errorf("goal", "首次采样请填写目标 --goal")
	}
	if previous != nil {
		s.Scenario = previous.Scenario
	}
	if in.Goal != "" {
		s.Scenario.Goal = in.Goal
	}
	if in.Conditions != nil {
		s.Scenario.Conditions = in.Conditions
	}
	if in.Docs != nil {
		s.Scenario.Docs = in.Docs
	}
	for _, docs := range [][]document{in.Docs, s.Reports} {
		for i := range docs {
			if docs[i].Commit == "" {
				docs[i].Commit = s.Commit
			} else if docs[i].Commit, err = g.Commit(docs[i].Commit); err != nil {
				return s, err
			}
		}
	}
	if s.Scenario.Conditions == nil {
		s.Scenario.Conditions = map[string]string{}
	}
	if s.Scenario.Docs == nil {
		s.Scenario.Docs = []document{}
	}
	if s.Reports == nil {
		s.Reports = []document{}
	}
	if s.Metrics == nil {
		s.Metrics = map[string]metric{}
	}
	if s.Version, err = s.Scenario.version(); err != nil {
		return s, err
	}
	return s, s.validate()
}
