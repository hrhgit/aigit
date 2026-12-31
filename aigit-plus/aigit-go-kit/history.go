package kit

import (
	"encoding/json/jsontext"
	"strconv"
	"strings"
)

func (g *Git) ListRefs(prefixes ...string) (map[string]string, error) {
	data, err := g.Run(nil, append([]string{"for-each-ref", "--format=%(refname) %(objectname)"}, prefixes...)...)
	if err != nil {
		return nil, err
	}
	refs := map[string]string{}
	for line := range strings.Lines(string(data)) {
		name, oid, ok := strings.Cut(strings.TrimSpace(line), " ")
		if !ok || !ValidOID(oid) {
			return nil, Errorf("git", "无法读取引用 %q", line)
		}
		refs[name] = oid
	}
	return refs, nil
}

func (g *Git) MissingCommits(ids []string) (map[string]bool, error) {
	missing := map[string]bool{}
	if len(ids) == 0 {
		return missing, nil
	}
	data, err := g.Run([]byte(strings.Join(ids, "\n")+"\n"), "cat-file", "--batch-check=%(objecttype)")
	if err != nil {
		return nil, err
	}
	lines := strings.Split(strings.TrimSuffix(string(data), "\n"), "\n")
	if len(lines) != len(ids) {
		return nil, Errorf("git", "git cat-file --batch-check 的输出数量不符")
	}
	for i, id := range ids {
		if strings.TrimSpace(lines[i]) != "commit" {
			missing[id] = true
		}
	}
	return missing, nil
}

func (g *Git) IsAncestor(ancestor, tip string) (bool, error) {
	if ancestor == tip {
		return true, nil
	}
	out, err := g.run(nil, "merge-base", "--is-ancestor", ancestor, tip)
	if err != nil {
		return false, err
	}
	if out.code != 0 && out.code != 1 {
		return false, Errorf("git", "git merge-base --is-ancestor 失败：%s", out.stderr)
	}
	return out.code == 0, nil
}

// Turn 把统一管理的开关写入主干。未统一管理时由调用方写本机。
func (g *Git) Turn(dir, key string, on bool) (bool, error) {
	managed, err := g.Managed()
	if err != nil || !managed {
		return false, err
	}
	data, code, err := AigitOutput(dir, "settings", "--json", "set", key, "--", strconv.FormatBool(on))
	var reply struct {
		OK      bool    `json:"ok"`
		Message *string `json:"message"`
		Changed *bool   `json:"changed"`
		Entry   *struct {
			Number jsontext.Value `json:"entry"`
		} `json:"entry"`
	}
	if err != nil || Decode(data, &reply) != nil {
		return false, Errorf("settings", "无法运行 aigit settings")
	}
	if code != 0 || !reply.OK {
		why := "没有给出原因"
		if reply.Message != nil {
			why = *reply.Message
		}
		return false, Errorf("settings", "%s 没改成：%s", key, why)
	}
	if !Says(reply.Changed) && reply.Entry != nil {
		return false, Errorf("queued", "%s 的改动还在排队（%s 号），落地后再运行一次", key, reply.Entry.Number)
	}
	if reply.Changed == nil {
		return false, Errorf("settings", "%s 的回答缺少 changed", key)
	}
	return true, nil
}
