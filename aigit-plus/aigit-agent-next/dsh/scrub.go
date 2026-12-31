package dsh

import (
	"encoding/json/v2"
	"fmt"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Scrub 工具结果经常在 content、meta、value 三处重复文件内容。
func (Host) Scrub(raw []byte) ([]byte, error) {
	var in map[string]any
	if err := kit.Decode(raw, &in); err != nil {
		return nil, err
	}
	out := pick(in, "hook", "root", "session", "source", "turn", "step", "again", "name", "callId")
	out["cwd"] = "/repo"
	if msgs, ok := in["messages"].([]any); ok {
		clean := []any{}
		for _, item := range msgs {
			msg, _ := item.(map[string]any)
			source, _ := msg["source"].(map[string]any)
			parts, _ := msg["content"].([]any)
			content := []any{}
			for _, part := range parts {
				segment, _ := part.(map[string]any)
				c := pick(segment, "type")
				if segment["text"] != nil {
					c["text"] = "x"
				}
				content = append(content, c)
			}
			clean = append(clean, map[string]any{"source": pick(source, "kind"), "content": content})
		}
		out["messages"] = clean
	}
	if args, ok := in["args"].(map[string]any); ok {
		clean := pick(args, "run_in_background", "limit", "offset")
		if args["file_path"] != nil {
			clean["file_path"] = "/repo/file"
		}
		for k, v := range args {
			if _, ok := v.(string); ok && k != "file_path" {
				clean[k] = "x"
			}
		}
		if patch, ok := args["input"].(string); ok && in["name"] == "apply_patch" {
			clean["input"] = host.ScrubPatch(patch)
		}
		out["args"] = clean
	}
	if result, ok := in["result"].(map[string]any); ok {
		clean := pick(result, "isError")
		if value, ok := result["value"].(map[string]any); ok {
			v := pick(value, "kind", "jobId", "operation", "exitCode", "offset", "totalLines")
			if paths, ok := value["affectedPaths"].([]any); ok {
				for i := range paths {
					paths[i] = fmt.Sprintf("/repo/file%d", i+1)
				}
				v["affectedPaths"] = paths
			}
			if lines, ok := value["lines"].([]any); ok {
				v["lines"] = make([]string, len(lines))
			}
			clean["value"] = v
		}
		out["result"] = clean
	}
	if data, ok := in["data"].(map[string]any); ok {
		clean := pick(data, "jobId", "status", "turn", "toolName")
		if reason, ok := data["reason"].(map[string]any); ok {
			clean["reason"] = pick(reason, "kind")
		}
		out["data"] = clean
	}
	return json.Marshal(out, json.Deterministic(true))
}

func pick(src map[string]any, keys ...string) map[string]any {
	dst := map[string]any{}
	for _, k := range keys {
		if v, ok := src[k]; ok {
			dst[k] = v
		}
	}
	return dst
}
