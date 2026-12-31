package multi

import (
	"encoding/json/jsontext"
	"slices"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type CenterDir struct {
	Machine  *string `json:"machine"`
	Attached *bool   `json:"attached"`
	Path     *string `json:"path"`
	GitDir   *string `json:"git_dir"`
	ID       *string `json:"id"`
}

func (d *CenterDir) Owner(local string) string {
	if d == nil || d.Machine == nil || *d.Machine == "" {
		return local
	}
	return *d.Machine
}

func nonempty(s *string) *string {
	if s == nil || *s == "" {
		return nil
	}
	return s
}

func (d *CenterDir) Directory() *Directory {
	if d == nil {
		return nil
	}
	dir := Directory{Path: nonempty(d.Path), GitDir: nonempty(d.GitDir), ID: nonempty(d.ID)}
	if dir == (Directory{}) {
		return nil
	}
	return &dir
}

type Landing struct {
	Version  string  `json:"version"`
	Main     string  `json:"main_commit"`
	Reverted *string `json:"reverted" kit:"nullable"`
}

type Change struct {
	ID     string     `json:"id"`
	Dir    *CenterDir `json:"dir"`
	Latest *struct {
		Commit string  `json:"commit"`
		Head   *string `json:"head"`
	} `json:"latest" kit:"nullable"`
	LandingCount int64     `json:"landing_count"`
	State        string    `json:"state"`
	Landings     []Landing `json:"landings" kit:"optional"`
}

func (c *Change) Entry() ChangeEntry {
	if c.Latest == nil {
		return ChangeEntry{}
	}
	return ChangeEntry{Latest: &c.Latest.Commit, Head: nonempty(c.Latest.Head), Dir: c.Dir.Directory()}
}

func OpenChanges(center *kit.Stream) (map[string]Change, error) {
	var reply struct {
		Changes []Change `json:"changes"`
	}
	if err := center.Ask(map[string]any{"op": "changes", "open": true, "with": []string{"dir"}}, &reply); err != nil {
		return nil, err
	}
	out := make(map[string]Change, len(reply.Changes))
	for _, c := range reply.Changes {
		out[c.ID] = c
	}
	return out, nil
}

// Changes 只返回查到的改动。单项拒绝与整批请求失败分开处理。
func Changes(center *kit.Stream, ids []string, with ...string) ([]Change, error) {
	var changes []Change
	for chunk := range slices.Chunk(ids, 200) {
		var reply struct {
			Changes []jsontext.Value `json:"changes"`
		}
		if err := center.Ask(map[string]any{"op": "changes", "ids": chunk, "with": with}, &reply); err != nil {
			return nil, err
		}
		if len(reply.Changes) != len(chunk) {
			return nil, kit.Errorf("json", "中心返回的改动数量与请求不符")
		}
		for _, raw := range reply.Changes {
			var result struct {
				OK bool `json:"ok"`
			}
			if err := kit.Decode(raw, &result); err != nil {
				return nil, err
			}
			if !result.OK {
				continue
			}
			var c Change
			if err := kit.Decode(raw, &c); err != nil {
				return nil, err
			}
			if slices.Contains(with, "landings") && c.Landings == nil {
				return nil, kit.Errorf("json", "缺少字段 landings")
			}
			changes = append(changes, c)
		}
	}
	return changes, nil
}

type PeerError struct {
	Machine string `json:"machine"`
	Text    string `json:"text"`
	Since   int64  `json:"since"`
}

type AppliedPeer struct {
	OID      string `json:"oid"`
	Main     string `json:"main"`
	Complete bool   `json:"complete"`
}

type Received struct {
	Updates   [][2]any    `json:"applied_updates"`
	Published [][2]string `json:"published"`
	Closed    []string    `json:"closed"`
	Waiting   int         `json:"waiting"`
	Errors    []PeerError `json:"peer_errors"`
}
