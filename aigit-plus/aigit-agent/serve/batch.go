package serve

import (
	"encoding/json/jsontext"
	"fmt"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 一次交出多条独立的送话或撤回请求。重发时沿用各项的请求号。
func messageBatch(c *Call, apply func(*Call) (any, error)) (any, error) {
	var batch struct {
		Items []jsontext.Value `json:"items"`
	}
	if err := c.decode(&batch); err != nil {
		return nil, err
	}
	if len(batch.Items) == 0 {
		return nil, kit.Errorf("usage", "items 需要至少一项")
	}
	results := make([]map[string]any, len(batch.Items))
	for i, raw := range batch.Items {
		var args map[string]any
		err := kit.Decode(raw, &args)
		key, _ := args["key"].(string)
		result := map[string]any{"ok": false, "key": key}
		results[i] = result
		if _, nested := args["items"]; err != nil || nested || key == "" {
			result["error"] = "usage"
			continue
		}
		item, req := *c, *c.req
		req.Args, req.ID = raw, fmt.Sprintf("%s/%d", c.req.ID, i)
		item.req, item.Args = &req, args
		if _, err := apply(&item); err != nil {
			result["error"] = kit.AsError(err).Code
		} else {
			result["ok"] = true
		}
	}
	return map[string]any{"protocol": 1, "results": results}, nil
}
