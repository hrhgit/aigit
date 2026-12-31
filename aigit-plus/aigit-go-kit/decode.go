package kit

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"reflect"
	"strings"
	"sync"
)

// MissingField 让调用方能按字段名处理缺项，无需解析错误说明。
type MissingField struct {
	cause *Error
	Field string
}

func (e *MissingField) Error() string { return e.cause.Message }
func (e *MissingField) Unwrap() error { return e.cause }

// Decode 读 JSON。Go 自带的读法把缺的字段悄悄变成 0 或空，“不知道”就成了“没有”。
// 这里不是指针的字段都必须写，缺了或是 null 就报错；可以没有的写成指针，
// kit:"optional" 允许缺失或 null，kit:"default" 只允许缺失，kit:"nullable" 要求键存在。
// 不认识的字段照旧忽略。
func Decode(data []byte, into any) error {
	if err := json.Unmarshal(data, into); err != nil {
		return Errorf("json", "%v", err)
	}
	want := reflect.TypeOf(into).Elem()
	// 类型和语法已由 Unmarshal 验过。第二遍只查必填字段，不再构造一棵 map[string]any。
	if (want.Kind() == reflect.Map || want.Kind() == reflect.Slice) && want.Elem().Kind() == reflect.Interface && !bytes.Equal(bytes.TrimSpace(data), []byte("null")) {
		return nil
	}
	d := jsontext.NewDecoder(bytes.NewReader(data), jsontext.AllowDuplicateNames(true))
	field, err := checkValue(d, want)
	if err != nil {
		return Errorf("json", "%v", err)
	}
	if field != "" {
		field = strings.TrimSuffix(strings.TrimPrefix(field, "."), ".")
		return &MissingField{cause: &Error{Code: "json", Message: "缺少字段 " + field}, Field: field}
	}
	return nil
}

// 只保留类型的字段约定。递归类型在实际读到子对象时才查它的字段。
type fieldRule struct {
	name     string
	typ      reflect.Type
	mode     string
	index    int
	required bool
}

type shape struct {
	fields []fieldRule
	byName map[string]fieldRule
}

var shapes sync.Map

func fieldsOf(t reflect.Type) *shape {
	if cached, ok := shapes.Load(t); ok {
		return cached.(*shape)
	}
	s := &shape{byName: map[string]fieldRule{}}
	for field := range t.Fields() {
		name, _, _ := strings.Cut(field.Tag.Get("json"), ",")
		if field.Anonymous && name == "" && field.Type.Kind() == reflect.Struct {
			s.fields = append(s.fields, fieldsOf(field.Type).fields...)
		} else if name != "" && name != "-" {
			s.fields = append(s.fields, fieldRule{name: name, typ: field.Type, mode: field.Tag.Get("kit")})
		}
	}
	for i, f := range s.fields {
		f.index = i
		f.required = f.mode == "nullable" || f.mode == "" && f.typ.Kind() != reflect.Pointer && f.typ != reflect.TypeFor[jsontext.Value]()
		s.fields[i] = f
		s.byName[f.name] = f
	}
	shapes.Store(t, s)
	return s
}

func checkValue(d *jsontext.Decoder, t reflect.Type) (string, error) {
	kind := d.PeekKind()
	if kind == 'n' {
		if t.Kind() != reflect.Pointer && t != reflect.TypeFor[jsontext.Value]() {
			return ".", d.SkipValue()
		}
		return "", d.SkipValue()
	}
	for t.Kind() == reflect.Pointer {
		t = t.Elem()
	}
	if kind == '{' && t.Kind() == reflect.Struct {
		return checkFields(d, fieldsOf(t))
	}
	isMap := kind == '{' && t.Kind() == reflect.Map
	isList := kind == '[' && (t.Kind() == reflect.Slice || t.Kind() == reflect.Array)
	if !isMap && !isList || t.Elem().Kind() == reflect.Interface || t == reflect.TypeFor[jsontext.Value]() {
		return "", d.SkipValue()
	}
	if _, err := d.ReadToken(); err != nil {
		return "", err
	}
	var missing string
	for i := 0; d.PeekKind() != '}' && d.PeekKind() != ']'; i++ {
		var key string
		if kind == '{' {
			name, err := d.ReadToken()
			if err != nil {
				return "", err
			}
			key = name.String()
		}
		sub, err := checkValue(d, t.Elem())
		if err != nil {
			return "", err
		}
		if sub != "" && missing == "" {
			if kind == '{' {
				missing = "." + key + sub
			} else {
				missing = fmt.Sprintf("[%d]%s", i, sub)
			}
		}
	}
	_, err := d.ReadToken()
	return missing, err
}

// 同一对象中有多处缺项时，按结构声明顺序报第一处，和 JSON 键的排列无关。
func checkFields(d *jsontext.Decoder, s *shape) (string, error) {
	if _, err := d.ReadToken(); err != nil {
		return "", err
	}
	seen := make([]bool, len(s.fields))
	first := len(s.fields)
	var missing string
	for d.PeekKind() != '}' {
		key, err := d.ReadToken()
		if err != nil {
			return "", err
		}
		rule, ok := s.byName[key.String()]
		if !ok || rule.mode == "optional" && d.PeekKind() == 'n' {
			if err := d.SkipValue(); err != nil {
				return "", err
			}
			continue
		}
		seen[rule.index] = true
		sub, err := checkValue(d, rule.typ)
		if err != nil {
			return "", err
		}
		if sub != "" && rule.index < first {
			first = rule.index
			missing = "." + rule.name + sub
		}
	}
	if _, err := d.ReadToken(); err != nil {
		return "", err
	}
	for i, f := range s.fields[:first] {
		if !seen[i] && f.required {
			return "." + f.name, nil
		}
	}
	return missing, nil
}
