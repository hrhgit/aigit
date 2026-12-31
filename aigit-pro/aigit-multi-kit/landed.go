package multi

import (
	"fmt"
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type LandedQuery struct {
	Shared   *string `json:"shared"`
	KeepDays uint64  `json:"keep_days"`
	Now      int64   `json:"now"`
}

// Landed 从主干挑提交，按中心记录确认归属，只发布对象仍在本机的版本。
func (q LandedQuery) Landed(repo *kit.Git, center *kit.Stream, machine, main string) (map[string]LandedEntry, error) {
	candidates, err := q.candidates(repo, main)
	if err != nil {
		return nil, err
	}
	ids := slices.Compact(slices.Sorted(maps.Values(candidates)))
	changes, err := Changes(center, ids, "dir", "landings")
	if err != nil {
		return nil, err
	}
	entries := map[string]LandedEntry{}
	var versions []string
	for _, c := range changes {
		if c.Dir.Owner(machine) != machine {
			continue
		}
		for _, landing := range c.Landings {
			if candidates[landing.Main] == c.ID {
				entries[landing.Main] = LandedEntry{Change: c.ID, Commit: landing.Version}
				versions = append(versions, landing.Version)
			}
		}
	}
	slices.Sort(versions)
	missing, err := repo.MissingCommits(slices.Compact(versions))
	if err != nil {
		return nil, err
	}
	for id, entry := range entries {
		if missing[entry.Commit] {
			delete(entries, id)
		}
	}
	return entries, nil
}

func (q LandedQuery) candidates(repo *kit.Git, main string) (map[string]string, error) {
	found := map[string]string{}
	tip := main
	if q.Shared != nil {
		tip = *q.Shared
		included, err := repo.IsAncestor(main, tip)
		if err != nil {
			return nil, err
		}
		if !included {
			if err = segment(repo, tip+".."+main, math.MinInt64, found); err != nil {
				return nil, err
			}
		}
	}
	if q.KeepDays > 0 {
		seconds := int64(math.MaxInt64)
		if q.KeepDays <= math.MaxInt64/86400 {
			seconds = int64(q.KeepDays) * 86400
		}
		cutoff := max(q.Now, math.MinInt64+seconds) - seconds
		if err := segment(repo, tip, cutoff, found); err != nil {
			return nil, err
		}
	}
	return found, nil
}

func record(found map[string]string, sha, body string) {
	changes := kit.Trailers(body, "Aigit-Change")
	if len(changes) > 0 && changes[len(changes)-1] != "" {
		found[sha] = changes[len(changes)-1]
	}
}

// 第一父线连续的一段只需再查一次侧枝。时间过滤造成的断点将区间隔开，
// 侧枝按引入它的合并时间决定是否保留。
func segment(repo *kit.Git, spec string, cutoff int64, found map[string]string) error {
	args := []string{"log", "--first-parent", "--format=%H%x1f%P%x1f%ct%x1f%B%x1e"}
	if cutoff > 0 {
		args = append(args, fmt.Sprintf("--since=@%d", cutoff))
	}
	data, err := repo.Run(nil, append(args, spec)...)
	if err != nil {
		return err
	}
	var next, oldestParent, newestMerge string
	recordMerges := func() error {
		if newestMerge == "" {
			return nil
		}
		history, err := repo.Run(nil, "log", "--format=%H%x1f%B%x1e", oldestParent+".."+newestMerge)
		if err != nil {
			return err
		}
		for line := range strings.SplitSeq(string(history), "\x1e") {
			if sha, msg, ok := strings.Cut(line, "\x1f"); ok {
				record(found, strings.TrimSpace(sha), msg)
			}
		}
		newestMerge = ""
		return nil
	}
	for raw := range strings.SplitSeq(string(data), "\x1e") {
		if strings.TrimSpace(raw) == "" {
			continue
		}
		fields := strings.SplitN(raw, "\x1f", 4)
		if len(fields) != 4 {
			return kit.Errorf("git", "无法解析 git log 记录：%q", raw)
		}
		sha := strings.TrimSpace(fields[0])
		when, err := strconv.ParseInt(fields[2], 10, 64)
		if err != nil {
			return kit.Errorf("git", "无法解析提交 %s 的时间：%s", sha, fields[2])
		}
		if when < cutoff {
			continue
		}
		if sha != next {
			if err = recordMerges(); err != nil {
				return err
			}
		}
		record(found, sha, fields[3])
		first, _, merge := strings.Cut(fields[1], " ")
		next = first
		if merge {
			if newestMerge == "" {
				newestMerge = sha
			}
			oldestParent = first
		}
	}
	return recordMerges()
}
