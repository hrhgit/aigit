package kit

import (
	"strconv"
)

func Enabled(name string, enabled bool, title string) Setting {
	value := strconv.FormatBool(enabled)
	return Setting{Key: "aigit-setup." + name + ".enabled", Scope: "repo", Type: "switch", Default: &value, Group: "插件", Title: title}
}
