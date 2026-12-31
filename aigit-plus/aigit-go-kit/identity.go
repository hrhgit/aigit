package kit

import (
	"fmt"
	"os"
	"regexp"
	"strings"
)

var validHost = regexp.MustCompile("^[a-zA-Z0-9][a-zA-Z0-9._-]*$")

func HostAgent(host, session string) *string {
	session = strings.TrimSpace(session)
	if !validHost.MatchString(host) || session == "" || strings.ContainsAny(session, "\r\n\x00") {
		return nil
	}
	id := host + "/" + session
	return &id
}
func CurrentAgent(dir string) *string {
	if agent := os.Getenv("AIGIT_AGENT"); strings.TrimSpace(agent) != "" {
		return &agent
	}
	var answer struct {
		Agent *string `json:"agent"`
	}
	if Aigit(dir, &answer, "agent", "whoami", "--json") == nil && answer.Agent != nil && *answer.Agent != "" {
		return answer.Agent
	}
	return nil
}
func FormatDuration(seconds int64) string {
	switch {
	case seconds < 60:
		return fmt.Sprintf("%d 秒", max(0, seconds))
	case seconds < 3600:
		return fmt.Sprintf("%d 分钟", seconds/60)
	case seconds < 86400:
		return fmt.Sprintf("%d 小时", seconds/3600)
	default:
		return fmt.Sprintf("%d 天", seconds/86400)
	}
}
