// Package multi 读多机现状单，提供草稿收发和远端订阅的共同格式。
package multi

import (
	"bytes"
	"crypto/sha1"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	"fmt"
	"maps"
	"math"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	MachinePrefix = "refs/aigit/machines/"
	VersionPrefix = "refs/aigit/v/"
	DraftPins     = "refs/aigit/draft-pins/"
)

func Branch(name string) string { return "refs/heads/" + name }
func Machine(name string) *string {
	id, ok := strings.CutPrefix(name, MachinePrefix)
	if !ok || id == "" || strings.Contains(id, "/") {
		return nil
	}
	return &id
}

func Staging(remote string) string   { return "refs/aigit/remote/" + remote + "/v/" }
func PinGroup(machine string) string { return "pin-" + machine }

type Directory struct {
	Path   *string `json:"path,omitzero"`
	GitDir *string `json:"git_dir,omitzero"`
	ID     *string `json:"id,omitzero"`
}

func (d *Directory) Publish(machine string) map[string]string {
	out := map[string]string{"machine": machine}
	if d != nil {
		if d.Path != nil {
			out["path"] = *d.Path
		}
		if d.GitDir != nil {
			out["git_dir"] = *d.GitDir
		}
		if d.ID != nil {
			out["id"] = *d.ID
		}
	}
	return out
}

type ChangeEntry struct {
	Latest *string    `json:"latest,omitzero"`
	Head   *string    `json:"head,omitzero"`
	Dir    *Directory `json:"dir,omitzero"`
}

type LandedEntry struct {
	Change string `json:"change"`
	Commit string `json:"commit"`
}

type Offer struct {
	Changes map[string]ChangeEntry `json:"changes"`
	Landed  map[string]LandedEntry `json:"landed"`
	Pins    []string               `json:"pins,omitempty" kit:"default"`
}

type Manifest struct {
	Machine    string              `json:"machine"`
	Name       string              `json:"name"`
	Site       string              `json:"site"`
	Written    int64               `json:"written"`
	Seq        int64               `json:"seq"`
	Branch     string              `json:"branch"`
	Main       string              `json:"main"`
	Synced     *string             `json:"synced_shared"`
	MergeRules string              `json:"merge_rules"`
	Versions   []string            `json:"versions"`
	Facts      map[string]string   `json:"facts" kit:"default"`
	FactParts  map[string][]string `json:"fact_parts" kit:"default"`
	Paused     bool                `json:"drafts_paused" kit:"default"`
	Offer      Offer               `json:"-"`
}

type Forgotten struct {
	Machine string  `json:"machine"`
	Name    *string `json:"name"`
	Written int64   `json:"written"`
	Seq     int64   `json:"seq"`
}

type Unsupported struct {
	Format  uint32  `json:"format"`
	Machine *string `json:"machine"`
	Written int64   `json:"written"`
	Seq     *int64  `json:"seq"`
}

type Sheet struct {
	Active      *Manifest
	Forgotten   *Forgotten
	Unsupported *Unsupported
}

// ParseSheet 只取草稿分块。事实仍由对应的提供方解读。
func ParseSheet(data []byte, read func([]string) ([]byte, error)) (*Sheet, error) {
	sheet, err := parseHeader(data)
	if err != nil {
		return nil, err
	}
	if err = sheet.loadOffer(read); err != nil {
		return nil, err
	}
	return sheet, nil
}

func parseHeader(data []byte) (*Sheet, error) {
	var obj map[string]jsontext.Value
	if err := kit.Decode(data, &obj); err != nil {
		if jsontext.Value(data).IsValid() {
			return nil, kit.Errorf("manifest", "现状单不是 JSON 对象")
		}
		return nil, err
	}
	var format uint64
	if kit.Decode(obj["format"], &format) != nil {
		return nil, kit.Errorf("manifest", "现状单缺少整数 format 字段")
	}
	if format != 2 {
		future := Unsupported{Format: uint32(min(format, math.MaxUint32))}
		var machine string
		if kit.Decode(obj["machine"], &machine) == nil {
			future.Machine = &machine
		}
		var seq int64
		if kit.Decode(obj["seq"], &seq) == nil {
			future.Seq = &seq
		}
		_ = kit.Decode(obj["written"], &future.Written)
		return &Sheet{Unsupported: &future}, nil
	}
	if string(obj["forgotten"]) == "true" {
		var f Forgotten
		if err := kit.Decode(data, &f); err != nil {
			return nil, err
		}
		return &Sheet{Forgotten: &f}, nil
	}
	var m Manifest
	if err := kit.Decode(data, &m); err != nil {
		return nil, err
	}
	if !slices.Equal(slices.Sorted(maps.Keys(m.Facts)), slices.Sorted(maps.Keys(m.FactParts))) {
		return nil, kit.Errorf("manifest", "事实与分块清单不一致")
	}
	// 顶层也要核对类型。协议规定最终以分块为准。
	if obj["changes"] != nil || obj["landed"] != nil || obj["pins"] != nil {
		var inline struct {
			Changes map[string]ChangeEntry `json:"changes" kit:"default"`
			Landed  map[string]LandedEntry `json:"landed" kit:"default"`
			Pins    *[]string              `json:"pins"`
		}
		if err := kit.Decode(data, &inline); err != nil {
			return nil, err
		}
	}
	return &Sheet{Active: &m}, nil
}

func (s *Sheet) loadOffer(read func([]string) ([]byte, error)) error {
	if m := s.Active; m != nil && len(m.Versions) > 0 {
		raw, err := read(m.Versions)
		if err != nil {
			return err
		}
		if err = kit.Decode(raw, &m.Offer); err != nil {
			return err
		}
		slices.Sort(m.Offer.Pins)
		m.Offer.Pins = slices.Compact(m.Offer.Pins)
	}
	return nil
}

var unescape = strings.NewReplacer("%0A", "\n", "%0D", "\r", "%00", "\x00", "%25", "%")

// ReadParts 只认提交头，分块可以在任意字节处断开，拼完再解 JSON。
func ReadParts(commits [][]byte) ([]byte, error) {
	var out bytes.Buffer
	for _, raw := range commits {
		if raw == nil {
			return nil, kit.Errorf("manifest", "缺少现状单分块")
		}
		header, _, _ := bytes.Cut(raw, []byte("\n\n"))
		var found bool
		for line := range bytes.SplitSeq(header, []byte("\n")) {
			if len(line) == 0 {
				break
			}
			if payload, ok := bytes.CutPrefix(line, []byte("aigit-part ")); ok {
				out.WriteString(unescape.Replace(string(payload)))
				found = true
				break
			}
		}
		if !found {
			return nil, kit.Errorf("manifest", "现状单分块缺少 aigit-part")
		}
	}
	return out.Bytes(), nil
}

// GitBlobOID 按 Git blob 格式计算 SHA-1（40 位）或 SHA-256（64 位）对象号。
func GitBlobOID(data []byte, useSHA256 bool) string {
	header := fmt.Sprintf("blob %d\x00", len(data))
	if useSHA256 {
		h := sha256.New()
		h.Write([]byte(header))
		h.Write(data)
		return hex.EncodeToString(h.Sum(nil))
	}
	h := sha1.New()
	h.Write([]byte(header))
	h.Write(data)
	return hex.EncodeToString(h.Sum(nil))
}

// ReadFact 从现状单记录的分块提交重组事实字节，并核对与原始 Git 对象号一致。
func (m *Manifest) ReadFact(g *kit.Git, name string) ([]byte, error) {
	partIDs, ok := m.FactParts[name]
	if !ok {
		return nil, kit.Errorf("manifest", "缺少事实 %s 的分块", name)
	}
	expected, ok := m.Facts[name]
	if !ok || !kit.ValidOID(expected) {
		return nil, kit.Errorf("manifest", "事实 %s 的内容与对象号不一致", name)
	}
	objects, err := g.Objects(partIDs)
	if err != nil {
		return nil, err
	}
	data, err := ReadParts(objects)
	if err != nil {
		return nil, err
	}
	if GitBlobOID(data, len(expected) == 64) != strings.ToLower(expected) {
		return nil, kit.Errorf("manifest", "事实 %s 的内容与对象号不一致", name)
	}
	return data, nil
}

type Sheets struct {
	Parsed map[string]*Sheet
	Errors map[string]error
}

// Load 批读本轮尚未解析的现状单，每台的损坏独立报告。
func (s *Sheets) Load(g *kit.Git, ids []string) error {
	if s.Parsed == nil {
		s.Parsed = map[string]*Sheet{}
		s.Errors = map[string]error{}
	}
	var specs, keys []string
	slices.Sort(ids)
	for _, oid := range slices.Compact(ids) {
		if s.Parsed[oid] == nil && s.Errors[oid] == nil {
			specs = append(specs, oid+":manifest.json")
			keys = append(keys, oid)
		}
	}
	blobs, err := g.ObjectSpecs(specs)
	if err != nil {
		return err
	}
	// 先核对每张单的头，再合读不同分块。拼接仍按每张单声明的顺序，
	// 同一块在单内出现多次时也要保留每个位置。
	pending := make(map[string]*Sheet, len(keys))
	parts := map[string][]byte{}
	for i, raw := range blobs {
		oid := keys[i]
		if raw == nil {
			s.Errors[oid] = kit.Errorf("manifest", "读现状单 %s 失败：缺少 manifest.json", oid)
			continue
		}
		sheet, err := parseHeader(raw)
		if err != nil {
			s.Errors[oid] = err
			continue
		}
		if m := sheet.Active; m != nil {
			for _, id := range m.Versions {
				if !kit.ValidOID(id) {
					s.Errors[oid] = kit.Errorf("git", "对象号无效：%s", id)
					break
				}
			}
			if s.Errors[oid] != nil {
				continue
			}
			for _, id := range m.Versions {
				parts[id] = nil
			}
		}
		pending[oid] = sheet
	}
	names := slices.Sorted(maps.Keys(parts))
	objects, err := g.Objects(names)
	if err != nil {
		return err
	}
	for i, id := range names {
		parts[id] = objects[i]
	}
	for oid, sheet := range pending {
		err := sheet.loadOffer(func(ids []string) ([]byte, error) {
			blocks := make([][]byte, len(ids))
			for i, id := range ids {
				blocks[i] = parts[id]
			}
			return ReadParts(blocks)
		})
		if err != nil {
			s.Errors[oid] = err
			continue
		}
		s.Parsed[oid] = sheet
	}
	return nil
}
