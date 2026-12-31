package kit

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"os"
	"path/filepath"
	"strings"
	"time"
)

type stamp [2]int64
type snapshot struct {
	Format int            `json:"format"`
	ReadAt int64          `json:"read_at"`
	Answer jsontext.Value `json:"answer"`
	Basis  struct {
		Program [2]jsontext.Value  `json:"program"`
		Env     map[string]string  `json:"env"`
		Files   map[string]*stamp  `json:"files"`
		Refs    map[string]*string `json:"refs"`
		Locks   []struct {
			Path  string  `json:"path"`
			Guard *string `json:"probe_guard"`
		} `json:"locks"`
	} `json:"basis"`
}

func observedFile(path string) (*stamp, error) {
	info, err := os.Stat(path)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &stamp{info.ModTime().UnixNano(), info.Size()}, nil
}
func idle(path string, guard *string) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	if guard != nil {
		if !filepath.IsAbs(*guard) {
			return false
		}
		f, err := os.OpenFile(*guard, os.O_RDWR, 0)
		if os.IsNotExist(err) {
			_, err = os.Lstat(path)
			return os.IsNotExist(err)
		}
		if err != nil {
			return false
		}
		defer func() { _ = f.Close() }()
		if held, err := lock(f, false); err != nil || !held {
			return false
		}
	}
	info, err := os.Lstat(path)
	if err != nil {
		return os.IsNotExist(err)
	}
	if !info.Mode().IsRegular() {
		return false
	}
	f, err := os.OpenFile(path, os.O_RDWR, 0)
	if err != nil {
		return false
	}
	defer func() { _ = f.Close() }()
	held, err := lock(f, false)
	return err == nil && held
}

// StatusSnapshot 只用一分钟内、程序和读过的依据仍一致、锁都空着的回答。
func (g *Git) StatusSnapshot(name string) jsontext.Value {
	return g.inspectSnapshot(name, "", false).Answer
}

// SnapshotInspection 同时给出核对过的回答和当前依据。快照过期后，
// 定时检查仍能看出依赖文件又改过，无需反复启动同一个插件。
type SnapshotInspection struct {
	Signature string
	Answer    jsontext.Value
}

func (g *Git) InspectSnapshot(name, exe string) SnapshotInspection {
	return g.inspectSnapshot(name, exe, true)
}

func (g *Git) inspectSnapshot(name, exe string, observe bool) SnapshotInspection {
	if os.Getenv("AIGIT_NO_SNAPSHOT") != "" {
		return SnapshotInspection{}
	}
	data, err := os.ReadFile(filepath.Join(g.DataDir(), name, "status-snapshot.json"))
	var saved snapshot
	if err != nil || Decode(data, &saved) != nil || saved.Format != 2 || saved.Answer.Kind() != '{' {
		return SnapshotInspection{}
	}
	basis := saved.Basis
	var file string
	var info stamp
	if Decode(basis.Program[0], &file) != nil || Decode(basis.Program[1], &info) != nil {
		return SnapshotInspection{}
	}
	if !observe {
		exe = g.Plugins().Find(name)
	}
	if exe == "" {
		return SnapshotInspection{}
	}
	program, err := filepath.EvalSymlinks(exe)
	if err != nil {
		return SnapshotInspection{}
	}
	actual, err := observedFile(program)
	if err != nil || actual == nil {
		return SnapshotInspection{}
	}
	valid := program == file && *actual == info
	env := map[string]string{}
	for _, pair := range os.Environ() {
		k, v, _ := strings.Cut(pair, "=")
		if k == "HOME" || k == "XDG_CONFIG_HOME" || strings.HasPrefix(k, "GIT_CONFIG") {
			env[k] = v
		}
	}
	valid = valid && maps.Equal(env, basis.Env)
	for path, want := range basis.Files {
		if !filepath.IsAbs(path) {
			return SnapshotInspection{}
		}
		got, err := observedFile(path)
		if err != nil {
			return SnapshotInspection{}
		}
		valid = valid && same(got, want)
		basis.Files[path] = got
	}
	for ref, want := range basis.Refs {
		if !strings.HasPrefix(ref, "refs/") || filepath.ToSlash(filepath.Clean(ref)) != ref {
			return SnapshotInspection{}
		}
		got, err := g.ReadRef(ref)
		if err != nil {
			return SnapshotInspection{}
		}
		valid = valid && same(got, want)
		basis.Refs[ref] = got
	}
	free := make([]bool, len(basis.Locks))
	for i, l := range basis.Locks {
		free[i] = idle(l.Path, l.Guard)
		valid = valid && free[i]
	}
	var out SnapshotInspection
	if observe {
		signature, err := json.Marshal([]any{program, actual, env, basis.Files, basis.Refs, basis.Locks, free}, json.Deterministic(true))
		if err != nil {
			return SnapshotInspection{}
		}
		out.Signature = string(signature)
	}
	if age := time.Now().Unix() - saved.ReadAt; valid && age >= 0 && age <= 60 {
		out.Answer = saved.Answer
	}
	return out
}
