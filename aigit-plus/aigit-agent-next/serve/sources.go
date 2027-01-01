package serve

import (
	"fmt"
	"hash/fnv"
	"io/fs"
	"maps"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 规则放在三处：自己的、仓库共用的、插件带来的。每次 hook 都要看有没有改过，所以没改过时只看几眼文件属性。

const (
	// mine 和 shared 是前两处的规则名开头，插件带来的用插件名。
	mine   = "me"
	shared = "repo"

	trunkRef  = "refs/aigit/main"
	trunkDir  = ".aigit/rules"
	maxSource = 4 << 20
)

// shelf 是一处规则：名字开头相同的一批文件。
type shelf struct {
	name  string
	show  string // 给人看的路径开头
	stamp string // 没变就不用重读
	files map[string]string
	wrong string // 读不出来的原因
}

// mains 是里面的规则文件，只算最外一层的 .js。别的放在下一层目录，供它们引用。
func (s *shelf) mains() (names []string) {
	for _, name := range slices.Sorted(maps.Keys(s.files)) {
		if !strings.Contains(name, "/") && path.Ext(name) == ".js" {
			names = append(names, name)
		}
	}
	return names
}

// look 重看一处目录，没变过就给原来的。
func look(name, dir, show string, old *shelf) *shelf {
	stamp := fnv.New64a()
	var found []string
	size := int64(0)
	err := filepath.WalkDir(dir, func(at string, d fs.DirEntry, err error) error {
		switch {
		case err != nil:
			if at == dir && os.IsNotExist(err) {
				return filepath.SkipAll
			}
			return err
		case at != dir && (strings.HasPrefix(d.Name(), ".") || d.Name() == "node_modules"):
			if d.IsDir() {
				return filepath.SkipDir
			}
			return nil
		case d.IsDir() || !usable(at):
			return nil
		}
		info, err := os.Stat(at)
		if err != nil {
			return nil // 刚好删掉了
		}
		size += info.Size()
		found = append(found, at)
		_, _ = fmt.Fprintf(stamp, "%s %d %d %s\n", at, info.Size(), info.ModTime().UnixNano(), info.Mode())
		return nil
	})
	s := &shelf{name: name, show: show, files: map[string]string{}, stamp: fmt.Sprintf("%s %x %v", dir, stamp.Sum64(), err)}
	if old != nil && old.stamp == s.stamp {
		return old
	}
	if err == nil && size > maxSource {
		err = kit.Errorf("size", "一共超过 %d MB", maxSource>>20)
	}
	for _, at := range found {
		if err != nil {
			break
		}
		var data []byte
		if data, err = os.ReadFile(at); err == nil {
			rel, _ := filepath.Rel(dir, at)
			s.files[filepath.ToSlash(rel)] = string(data)
		}
	}
	if err != nil {
		// 读不出来不等于删掉了，接着用原来的。
		s.files, s.wrong = map[string]string{}, fmt.Sprintf("%s 读不出来：%v", show, err)
		if old != nil {
			s.files = old.files
		}
	}
	return s
}

func usable(name string) bool { return path.Ext(name) == ".js" || path.Ext(name) == ".json" }

// trunk 看主干上的规则。主干每次落地都会变，里面的规则很少变。
func trunk(g *kit.Git, old *shelf) *shelf {
	data, err := os.ReadFile(filepath.Join(g.CommonDir, filepath.FromSlash(trunkRef)))
	at := strings.TrimSpace(string(data))
	if err != nil {
		// 引用可能打了包，或者还没有主干。包没变时不用再问 git。
		packed, _ := kit.Stamp(filepath.Join(g.CommonDir, "packed-refs"))
		at = fmt.Sprint(packed)
	}
	if old != nil && old.stamp == at {
		return old
	}
	s := &shelf{name: shared, show: trunkDir + "/", stamp: at, files: map[string]string{}}
	if err != nil {
		ref, err := g.ReadRef(trunkRef)
		if err != nil || ref == nil {
			return s
		}
	}
	if err := s.fromTrunk(g); err != nil {
		if old != nil {
			s.files = old.files
		}
		s.wrong = fmt.Sprintf("主干上的 %s 读不出来：%v", trunkDir, err)
	}
	return s
}

func (s *shelf) fromTrunk(g *kit.Git) error {
	out, err := g.Run(nil, "ls-tree", "-r", "-z", trunkRef, "--", trunkDir+"/")
	if err != nil {
		return err
	}
	var names, ids []string
	for line := range strings.SplitSeq(string(out), "\x00") {
		meta, file, ok := strings.Cut(line, "\t")
		if fields := strings.Fields(meta); ok && len(fields) == 3 && fields[1] == "blob" && usable(file) {
			names, ids = append(names, strings.TrimPrefix(file, trunkDir+"/")), append(ids, fields[2])
		}
	}
	if len(ids) == 0 {
		return nil
	}
	contents, err := g.Objects(ids)
	if err != nil {
		return err
	}
	for i, data := range contents {
		s.files[names[i]] = string(data)
	}
	return nil
}
