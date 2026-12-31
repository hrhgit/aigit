package main

import (
	"maps"
	"path/filepath"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

var refRoots = []string{"refs/heads/", multi.MachinePrefix, multi.VersionPrefix}

// site 从裸仓库引用整理工作记录。跨请求只在内存保留读过的对象和上次总表。
type site struct {
	repo     *kit.Git
	watch    *multi.RefWatch
	refs     map[string]string
	sheets   sheets
	history  history
	distance map[string]webkit.Object
	view     webkit.Object
	rev      int64
}

func canonicalPath(path string) (string, bool) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return "", false
	}
	real, err := filepath.EvalSymlinks(abs)
	if err != nil {
		return "", false
	}
	return real, true
}

func openSite(repoPath string) (*site, error) {
	repo, err := kit.Discover(repoPath)
	if err != nil {
		return nil, err
	}
	inPath, okIn := canonicalPath(repoPath)
	commonPath, okCommon := canonicalPath(repo.CommonDir)
	bareOut, bareErr := repo.Run(nil, "rev-parse", "--is-bare-repository")
	if !okIn || !okCommon || inPath != commonPath || bareErr != nil || strings.TrimSpace(string(bareOut)) != "true" {
		return nil, kit.Errorf("repository", "请指定裸 Git 仓库的目录")
	}
	return &site{
		repo:     repo,
		sheets:   newSheets(),
		history:  newHistory(),
		distance: map[string]webkit.Object{},
	}, nil
}

// work 只有页面连接或取总表时才调用。文件戳变了才问 Git，引用值变了才重算。
func (s *site) work() (webkit.Object, error) {
	if s.view == nil {
		s.watch = multi.NewRefWatch(s.repo.CommonDir, refRoots...)
	}
	if s.view == nil || s.watch.Changed() {
		current, err := s.repo.ListRefs(refRoots...)
		if err != nil {
			return nil, err
		}
		for name := range current {
			s.watch.AddParents(name)
		}
		if s.view == nil || !maps.Equal(current, s.refs) {
			s.refs = current
			view, err := s.build()
			if err != nil {
				return nil, err
			}
			s.view = view
			s.rev++
		}
	}
	return s.view, nil
}

func (s *site) build() (webkit.Object, error) {
	now := time.Now().Unix()
	since := now - 14*86400
	machines, err := s.sheets.read(s.repo, s.refs)
	if err != nil {
		return nil, err
	}
	branch := "main"
	if len(machines.active) > 0 {
		branch = machines.active[0].Branch
	}
	shared := s.refs[multi.Branch(branch)]
	changes, err := s.history.read(s.repo, shared, since, machines)
	if err != nil {
		return nil, err
	}
	s.distance = webkit.MeasureDistance(s.repo, machines.rows, shared, s.distance)
	in := webkit.WorkInput{
		Now:       now,
		Since:     since,
		Repo:      s.repo.CommonDir,
		Decisions: []webkit.Object{},
		Errors:    machines.errors,
		Local:     nil,
		Turns:     nil,
		Titles:    nil,
		Cards:     machines.cards,
		Reported:  machines.reported,
		Machines:  machines.rows,
		Names:     webkit.Object{},
		Shared:    shared,
		Changes:   changes,
		Commits:   s.history.commits,
		Unshared:  map[string]bool{},
		Distance:  s.distance,
	}
	return in.Build(), nil
}
