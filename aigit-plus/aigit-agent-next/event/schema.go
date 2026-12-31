package event

import (
	"encoding/json/v2"
	"reflect"
	"strings"
)

// Schema 由上面的类型生成 JSON Schema，插件作者照它读事件。
func Schema() ([]byte, error) {
	base := object(reflect.TypeFor[Event]())
	kinds := map[string]any{}
	for _, i := range All {
		d := object(reflect.TypeOf(i.Data))
		d["description"] = i.About
		kinds[string(i.Type)] = d
	}
	return json.Marshal(map[string]any{
		"$schema": "https://json-schema.org/draft/2020-12/schema",
		"title":   "aigit-agent 事件", "event": base, "data": kinds,
	}, json.Deterministic(true))
}

func object(t reflect.Type) map[string]any {
	props, required := map[string]any{}, []string{}
	for f := range t.Fields() {
		name, opts, _ := strings.Cut(f.Tag.Get("json"), ",")
		if name == "-" || !f.IsExported() {
			continue
		}
		p := schemaOf(f.Type)
		if doc := f.Tag.Get("doc"); doc != "" {
			p["description"] = doc
		}
		props[name] = p
		if !strings.Contains(opts, "omitzero") {
			required = append(required, name)
		}
	}
	return map[string]any{"type": "object", "properties": props, "required": required}
}

func schemaOf(t reflect.Type) map[string]any {
	switch {
	case t == reflect.TypeFor[Commands]():
		return map[string]any{"type": []string{"array", "null"}, "items": schemaOf(reflect.TypeFor[[]string]())}
	case t.Kind() == reflect.Pointer:
		p := schemaOf(t.Elem())
		p["type"] = []any{p["type"], "null"}
		return p
	case t.Kind() == reflect.Slice:
		return map[string]any{"type": "array", "items": schemaOf(t.Elem())}
	case t.Kind() == reflect.Struct:
		return object(t)
	case t.Kind() == reflect.String:
		return map[string]any{"type": "string"}
	case t.Kind() == reflect.Bool:
		return map[string]any{"type": "boolean"}
	case t.Kind() == reflect.Interface:
		return map[string]any{"type": "object"}
	default:
		return map[string]any{"type": "integer"}
	}
}
