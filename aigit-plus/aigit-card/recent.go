package main

import (
	"maps"
	"slices"
	"strconv"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 同一个请求在卡换会话后仍可能保留。只用同一会话、同一条数的成功回答。
type recentVersion struct {
	Worker   string `json:"worker"`
	Last     int    `json:"last"`
	Revision string `json:"revision"`
}

type recentGroup struct {
	host string
	last int
}

// 一批里每个会话只问一次，结果交给所有请求它的卡。
type recentBatches map[recentGroup]map[string][]string

func (reads recentBatches) add(host, session string, last int, key string) {
	group := recentGroup{host, last}
	if reads[group] == nil {
		reads[group] = map[string][]string{}
	}
	reads[group][session] = append(reads[group][session], key)
}

type recentResult struct {
	Session   string  `json:"session"`
	OK        bool    `json:"ok"`
	Recent    []any   `json:"recent" kit:"optional"`
	Revision  string  `json:"revision" kit:"optional"`
	Unchanged bool    `json:"unchanged" kit:"optional"`
	Message   *string `json:"message"`
}

func (group recentGroup) fetch(work string, sessions []string, known map[string]string) ([]recentResult, error) {
	query := encode(object{"sessions": sessions, "known": known})
	var reply struct {
		Agent   string         `json:"agent"`
		Results []recentResult `json:"results"`
	}
	if err := kit.AigitWithInput(work, query, &reply, "agent", "recent", group.host, "--batch", "--last", strconv.Itoa(group.last), "--json"); err != nil {
		return nil, err
	}
	if reply.Agent != group.host || len(reply.Results) != len(sessions) {
		return nil, kit.Errorf("recent", "会话记录的宿主或条数与请求不符")
	}
	return reply.Results, nil
}

func (group recentGroup) previous(b *outbox, requests map[string][]string) (map[string]string, map[string][]any) {
	known := map[string]string{}
	previous := map[string][]any{}
	for session, keys := range requests {
		for _, key := range keys {
			version := b.RecentVersions[key]
			if version.Worker != group.host+"/"+session || version.Last != group.last || version.Revision == "" {
				continue
			}
			old := b.Answers[key]
			if recent, ok := old["recent"].([]any); ok && old["ok"] == true {
				known[session] = version.Revision
				previous[session] = recent
				break
			}
		}
	}
	return known, previous
}

func (reads recentBatches) resolve(work string, b *outbox, answers map[string]object) map[string]recentVersion {
	versions := map[string]recentVersion{}
	for group, requests := range reads {
		sessions := slices.Sorted(maps.Keys(requests))
		known, previous := group.previous(b, requests)
		rows, batchErr := group.fetch(work, sessions, known)
		for i, session := range sessions {
			var row recentResult
			err := batchErr
			if err == nil {
				row = rows[i]
				err = row.resolve(session, known[session], previous[session])
			}
			for _, key := range requests[session] {
				if err != nil {
					answers[key] = failure(kit.Errorf("recent", "读不到会话记录：%v", err))
					continue
				}
				answers[key]["recent"] = row.Recent
				if row.Revision != "" {
					versions[key] = recentVersion{group.host + "/" + session, group.last, row.Revision}
				}
			}
		}
	}
	return versions
}

func (row *recentResult) resolve(session, known string, previous []any) error {
	if row.Session != session {
		return kit.Errorf("recent", "会话号与请求不符")
	}
	if !row.OK {
		return kit.Errorf("recent", "%s", value(row.Message))
	}
	if row.Unchanged {
		if known == "" || row.Revision != known {
			return kit.Errorf("recent", "会话记录的版本与请求不符")
		}
		row.Recent = previous
	}
	if row.Recent == nil {
		return kit.Errorf("recent", "缺少会话记录")
	}
	return nil
}
