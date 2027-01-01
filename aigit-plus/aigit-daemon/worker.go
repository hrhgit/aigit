package main

import (
	"encoding/json/jsontext"
	"path/filepath"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 每个登记目录有一个 worker，同一时刻只有一轮使用它。引用和插件登记每轮重读。
type worker struct {
	job     chan jsontext.Value
	git     *kit.Git
	binding binding
	stream  *kit.FinishedStream
}

type binding struct {
	common, objects, center kit.FileIdentity
	executable              kit.FileStamp
}

func identify(git *kit.Git) (binding, error) {
	var b binding
	for path, id := range map[string]*kit.FileIdentity{
		git.CommonDir:                            &b.common,
		filepath.Join(git.CommonDir, "objects"):  &b.objects,
		filepath.Join(git.DataDir(), "state.db"): &b.center,
	} {
		stamp, err := kit.Stamp(path)
		if err != nil {
			return binding{}, err
		}
		*id = stamp.ID
	}
	cmd := kit.Command(git.CommonDir, "")
	if cmd.Err != nil {
		return binding{}, cmd.Err
	}
	path := cmd.Path
	if !filepath.IsAbs(path) {
		path = filepath.Join(git.CommonDir, path)
	}
	var err error
	b.executable, err = kit.Stamp(path)
	return b, err
}

func (w *worker) close() {
	if w.stream != nil {
		w.stream.Close()
		w.stream = nil
	}
	w.git = nil
}

func (w *worker) main(git *kit.Git) error {
	b, err := identify(git)
	if err != nil || w.git == nil || *w.git != *git || b != w.binding || !w.stream.Alive() {
		w.close()
		if err != nil {
			return err
		}
		w.stream, err = kit.OpenFinishedStream(git.CommonDir)
		if err != nil {
			return err
		}
		w.git, w.binding = git, b
	}
	if err := w.stream.Main(30 * time.Second); err != nil {
		w.close()
		return err
	}
	return nil
}
