package kit

import (
	"testing"
)

func TestHostAgent(t *testing.T) {
	var rows [][3]*string
	readSample(t, "agent.json", &rows)
	for _, row := range rows {
		equal(t, HostAgent(*row[0], *row[1]), row[2])
	}
}
