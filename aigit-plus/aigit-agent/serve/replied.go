package serve

import (
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (s *Service) directPath(id string) string {
	return s.home.Path(filepath.Join("hook-replies", id+".json"))
}

// saveDirect 先记下这次要附什么，等 hook 确认写出再发事件。
func (t *turn) saveDirect() error {
	t.direct.Hook, t.direct.Offered = t.r.Hook, time.Now().UnixMilli()
	e := event.Event{
		V: event.Version, ID: t.id + ".replied", Type: event.HookReplied,
		Session: t.name, Actor: t.r.Actor, Turn: t.r.Turn,
		Repo: t.place.Repo, Dir: t.place.Dir, Cwd: t.place.Cwd, Can: []string{}, Data: *t.direct,
	}
	raw, err := e.Encode()
	if err != nil {
		return err
	}
	return kit.WriteCacheAtomic(t.s.directPath(t.id), raw)
}

func (s *Service) finishDirect(id string, ok bool) error {
	if !validID(id) {
		return kit.Errorf("usage", "回执编号无效")
	}
	path := s.directPath(id)
	if ok {
		raw, err := os.ReadFile(path)
		if errors.Is(err, os.ErrNotExist) {
			return nil
		}
		if err != nil {
			return err
		}
		var e event.Event
		if err = json.Unmarshal(raw, &e); err != nil {
			return err
		}
		e.At = time.Now().UnixMilli()
		r, err := s.open(session.Place{Repo: e.Repo, Dir: e.Dir, Cwd: e.Cwd})
		if err != nil {
			return err
		}
		if err = r.log.Append(&e); err != nil {
			return err
		}
	}
	if err := os.Remove(path); !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}
