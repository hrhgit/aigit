// Package webkit 提供 aigit-web 与 aigit-site 共用的只读网页底座：HTTP/SSE、工作记录整理和提交历史读取。
// 任何写操作或动作接口都留在 aigit-web 内，绝不进入本包。
package webkit

import (
	"cmp"
	"encoding/json/v2"
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// MaxFiles 是单次落地或任务实际文件列表展示的上限。
const MaxFiles = 200

// Object 表示需要原样透传扩展字段的动态 JSON 对象。
type Object = map[string]any

// DecodeObject 把字节流严格解码为 JSON 对象。
func DecodeObject(data []byte) (Object, error) {
	var value any
	if err := kit.Decode(data, &value); err != nil {
		return nil, err
	}
	if m, ok := value.(Object); ok {
		return m, nil
	}
	return nil, kit.Errorf("json", "回答要是一个 JSON 对象")
}

// Encode 以键名有序的紧凑 JSON 编码任意值。
func Encode(value any) string {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		panic(err)
	}
	return string(data)
}

func Obj(v any) Object { m, _ := v.(Object); return m }

func Str(v any) string { s, _ := v.(string); return s }

func Integer(v any) (int64, bool) {
	switch n := v.(type) {
	case float64:
		return int64(n), float64(int64(n)) == n
	case int64:
		return n, true
	case int:
		return int64(n), true
	case uint64:
		if n <= math.MaxInt64 {
			return int64(n), true
		}
	}
	return 0, false
}

func Number(v any) int64 { n, _ := Integer(v); return n }

func Decimal(n int64) string { return strconv.FormatInt(n, 10) }

func ParseInt(s string) (int64, error) { return strconv.ParseInt(strings.TrimSpace(s), 10, 64) }

func Rows(v any) []Object {
	if list, ok := v.([]Object); ok {
		return list
	}
	raw, _ := v.([]any)
	result := make([]Object, 0, len(raw))
	for _, item := range raw {
		if m := Obj(item); m != nil {
			result = append(result, m)
		}
	}
	return result
}

func StringsOf(v any) []string {
	if list, ok := v.([]string); ok {
		return list
	}
	raw, _ := v.([]any)
	result := make([]string, 0, len(raw))
	for _, item := range raw {
		if s, ok := item.(string); ok {
			result = append(result, s)
		}
	}
	return result
}

func SelectFields(m Object, keys ...string) Object {
	out := make(Object, len(keys))
	for _, key := range keys {
		out[key] = m[key]
	}
	return out
}

func SortedKeys[T any](m map[string]T) []string { return slices.Sorted(maps.Keys(m)) }

// Clip 按字符数截断字符串。
func Clip(s string, limit int) string {
	for pos := range s {
		if limit == 0 {
			return s[:pos]
		}
		limit--
	}
	return s
}

func ByTime(field string) func(Object, Object) int {
	return func(a, b Object) int {
		x, knownX := Integer(a[field])
		y, knownY := Integer(b[field])
		if knownX != knownY {
			if knownX {
				return 1
			}
			return -1
		}
		return cmp.Compare(x, y)
	}
}
