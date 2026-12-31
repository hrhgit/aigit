package kit

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"reflect"
	"strings"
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
	var raw any
	if err := json.Unmarshal(data, &raw); err != nil {
		return Errorf("json", "%v", err)
	}
	if at := missing(raw, reflect.TypeOf(into).Elem(), ""); at != "" {
		field := strings.TrimPrefix(at, ".")
		return &MissingField{cause: &Error{Code: "json", Message: "缺少字段 " + field}, Field: field}
	}
	return nil
}

// missing 给出第一个没写的必填字段在哪，都有时是空的。
func missing(raw any, want reflect.Type, at string) string {
	if want.Kind() == reflect.Pointer {
		if raw == nil {
			return ""
		}
		return missing(raw, want.Elem(), at)
	}
	if want == reflect.TypeFor[jsontext.Value]() {
		return ""
	}
	if raw == nil {
		if at == "" {
			return "."
		}
		return at
	}
	// 只有这几种里面还有字段。
	//exhaustive:ignore
	switch want.Kind() {
	case reflect.Struct:
		object, ok := raw.(map[string]any)
		if !ok {
			return "" // 类型自己定义了读法，如写成字符串的枚举
		}
		for field := range want.Fields() {
			name, _, _ := strings.Cut(field.Tag.Get("json"), ",")
			if field.Anonymous && name == "" && field.Type.Kind() == reflect.Struct {
				if found := missing(raw, field.Type, at); found != "" {
					return found
				}
				continue
			}
			if name == "" || name == "-" {
				continue
			}
			value, exists := object[name]
			mode := field.Tag.Get("kit")
			if !exists && mode == "nullable" {
				return at + "." + name
			}
			if !exists && mode == "default" || value == nil && mode == "optional" {
				continue
			}
			if found := missing(value, field.Type, at+"."+name); found != "" {
				return found
			}
		}
	case reflect.Map:
		if want.Elem().Kind() == reflect.Interface {
			return ""
		} // 动态 JSON 对象的值允许为 null
		object, _ := raw.(map[string]any)
		for key, value := range object {
			if found := missing(value, want.Elem(), at+"."+key); found != "" {
				return found
			}
		}
	case reflect.Slice, reflect.Array:
		if want.Elem().Kind() == reflect.Interface {
			return ""
		}
		items, _ := raw.([]any)
		for i, value := range items {
			if found := missing(value, want.Elem(), fmt.Sprintf("%s[%d]", at, i)); found != "" {
				return found
			}
		}
	}
	return ""
}
