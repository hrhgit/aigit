package serve

import (
	"encoding/json/v2"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"os"
	"path/filepath"
	"strings"
)

type activityReader interface {
	Missing(dirs map[string]int64, seen map[string]bool) ([]map[string]any, error)
}

func missingHooks(home wire.Home, g *kit.Git) ([]map[string]any, error) {
	var alarms []map[string]any
	for id, adapter := range Hosts {
		reader, ok := adapter.(activityReader)
		if !ok {
			continue
		}
		path, err := g.Config("aigit-agent.host." + id + ".path")
		if err != nil {
			return nil, err
		}
		if path == nil {
			continue
		}
		var connected struct {
			Dirs []struct {
				Dir string `json:"dir"`
			} `json:"dirs"`
		}
		if err := kit.Aigit(g.CommonDir, &connected, "dirs", "--json"); err != nil {
			return nil, err
		}
		since := map[string]int64{}
		for _, row := range connected.Dirs {
			tree, err := kit.DiscoverLocal(row.Dir)
			if err != nil {
				continue
			}
			if info, err := os.Stat(filepath.Join(tree.GitDir, "aigit-dir-id")); err == nil {
				since[row.Dir] = info.ModTime().Unix()
			}
		}
		entries, _, err := store.ReadTable(home.Path(sessionsName))
		if err != nil {
			return nil, err
		}
		seen := map[string]bool{}
		for name, row := range entries {
			if !strings.HasPrefix(name, id+"/") {
				continue
			}
			var st session.State
			if err := json.Unmarshal(row, &st); err != nil {
				return nil, err
			}
			seen[name] = true
			// 同一目录、同一宿主后来收到新会话，旧的失联记录就不再报警。
			if connected, ok := since[st.Place.Dir]; ok {
				since[st.Place.Dir] = max(connected, st.Started/1000)
			}
		}
		got, err := reader.Missing(since, seen)
		if err != nil {
			return nil, err
		}
		alarms = append(alarms, got...)
	}
	return alarms, nil
}
