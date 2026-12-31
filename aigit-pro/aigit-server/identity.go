package main

import (
	"maps"
	"os"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

type identity struct {
	machine, name, email string
	versions             map[string]string
}

func denied(format string, args ...any) error { return kit.Errorf("identity", format, args...) }
func loadIdentity() (*identity, error) {
	actor := &identity{versions: map[string]string{}}
	actor.machine = os.Getenv("AIGIT_PUSH_MACHINE")
	actor.name = os.Getenv("AIGIT_PUSH_NAME")
	actor.email = os.Getenv("AIGIT_PUSH_EMAIL")
	switch {
	case actor.machine == "":
		return nil, denied("推送端缺少传输层身份 AIGIT_PUSH_MACHINE")
	case actor.name == "":
		return nil, denied("推送端缺少传输层身份 AIGIT_PUSH_NAME")
	case actor.email == "":
		return nil, denied("推送端缺少传输层身份 AIGIT_PUSH_EMAIL")
	}
	return actor, nil
}

func (a *identity) reference(u update) error {
	if machine, ok := strings.CutPrefix(u.name, multi.MachinePrefix); ok {
		if machine != a.machine || absent(u.new) {
			return denied("只能用本机的现状单登记或注销")
		}
		return a.manifest(u.new)
	}
	if version, ok := strings.CutPrefix(u.name, multi.VersionPrefix); ok {
		change, oid, ok := strings.Cut(version, "/")
		if !ok {
			return denied("版本引用格式错误")
		}
		tip := u.new
		if absent(tip) {
			tip = u.old
		}
		if oid != tip || !absent(u.old) && !absent(u.new) {
			return denied("版本引用只能按原提交号创建或删除")
		}
		return a.version(change, oid)
	}
	if strings.HasPrefix(u.name, "refs/aigit/") {
		return denied("未登记的多机引用")
	}
	return nil
}

func (a *identity) version(change, oid string) error {
	if !kit.ValidOID(oid) {
		return denied("版本提交号无效")
	}
	if old, ok := a.versions[oid]; ok && old != change {
		return denied("同一个版本指向不同改动")
	}
	a.versions[oid] = change
	return nil
}

func readParts(ids []string) ([]byte, error) {
	for _, id := range ids {
		if len(id) != 40 || !kit.ValidOID(id) {
			return nil, kit.Errorf("git", "现状单对象读写失败：%s", id)
		}
	}
	raw, err := checked("读取现状单分块", []byte(strings.Join(ids, "\n")+"\n"), "cat-file", "--batch")
	if err != nil {
		return nil, err
	}
	objects, err := kit.ParseObjects(raw, len(ids))
	if err != nil {
		return nil, err
	}
	return multi.ReadParts(objects)
}

func (a *identity) manifest(oid string) error {
	data, err := checked("读取现状单", nil, "cat-file", "blob", oid+":manifest.json")
	if err != nil {
		return err
	}
	parsed, err := multi.ParseSheet(data, readParts)
	if err != nil {
		return err
	}
	if parsed.Unsupported != nil {
		return kit.Errorf("format", "现状单格式不受支持，请各机一起升级")
	}
	if parsed.Forgotten != nil && parsed.Forgotten.Machine == a.machine {
		return nil
	}
	m := parsed.Active
	if m == nil || m.Machine != a.machine {
		return denied("现状单上填写的机器和推送身份不同")
	}
	for _, change := range slices.Sorted(maps.Keys(m.Offer.Changes)) {
		if latest := m.Offer.Changes[change].Latest; latest != nil {
			if err = a.version(change, *latest); err != nil {
				return err
			}
		}
	}
	for _, oid := range slices.Sorted(maps.Keys(m.Offer.Landed)) {
		entry := m.Offer.Landed[oid]
		if err = a.version(entry.Change, entry.Commit); err != nil {
			return err
		}
	}
	return nil
}

// 版本批量查。主干取新引入的整个祖先差集，含合并带入的侧枝。
func (a *identity) verify(main *update) error {
	if len(a.versions) > 0 {
		input := strings.Join(slices.Sorted(maps.Keys(a.versions)), "\n")
		if err := a.verifyLog([]byte(input), "--no-walk", "--stdin"); err != nil {
			return err
		}
	}
	if main == nil {
		return nil
	}
	revisions := main.new
	if !absent(main.old) {
		revisions = main.old + ".." + main.new
	}
	return a.verifyLog(nil, revisions)
}

func (a *identity) verifyLog(input []byte, extra ...string) error {
	args := append([]string{"log", "-z", "--format=%H%x00%an%x00%ae%x00%B"}, extra...)
	raw, err := checked("批量核对提交身份", input, args...)
	if err != nil {
		return err
	}
	records := strings.TrimSuffix(string(raw), "\x00")
	versions := input != nil
	count := 0
	if len(raw) > 0 {
		fields := strings.Split(records, "\x00")
		if len(fields)%4 != 0 {
			return kit.Errorf("format", "Git 提交记录缺少作者或说明")
		}
		for i := 0; i < len(fields); i += 4 {
			if err = a.verifyCommit(fields[i], fields[i+1], fields[i+2], fields[i+3], versions); err != nil {
				return err
			}
			count++
		}
	}
	if versions && count != len(a.versions) {
		return denied("没有查到现状单声明的全部版本")
	}
	return nil
}

func (a *identity) verifyCommit(sha, name, email, message string, versions bool) error {
	changes := kit.Trailers(message, "Aigit-Change")
	labels := kit.Trailers(message, "Aigit-Version")
	machines := kit.Trailers(message, "Aigit-Machine")
	if !versions && len(changes)+len(labels)+len(machines) == 0 {
		return nil
	}
	if len(machines) != 1 || name != a.name || email != a.email {
		return denied("提交 %s 的作者或机器号不符合推送身份", sha)
	}
	machine, _, ok := strings.Cut(machines[0], " ")
	if !ok || machine != a.machine {
		return denied("提交 %s 的作者或机器号不符合推送身份", sha)
	}
	expected, ok := a.versions[sha]
	if versions && (!ok || len(changes) != 1 || changes[0] != expected || len(labels) != 0) {
		return denied("版本 %s 的改动号与引用不一致", sha)
	}
	if !versions && len(changes)+len(labels) > 0 && (len(changes) != 1 || len(labels) != 1) {
		return denied("落地 %s 的改动或版本信息不完整", sha)
	}
	return nil
}
