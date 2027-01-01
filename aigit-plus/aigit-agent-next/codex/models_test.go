package codex

import (
	"os"
	"path/filepath"
	"slices"
	"testing"
)

func TestLinuxCatalog(t *testing.T) {
	home := t.TempDir()
	t.Setenv("CODEX_HOME", home)
	catalogs := []string{
		`{"data":[{"id":"m","supportedReasoningEfforts":[{"reasoningEffort":"high"}]}]}`,
		`{"models":[{"slug":"m","supported_reasoning_levels":["high"]}]}`,
		`[{"model":"m","supported_reasoning_efforts":[{"reasoning_effort":"high"}]}]`,
	}
	for _, catalog := range catalogs {
		if err := os.WriteFile(filepath.Join(home, "magpie-models.json"), []byte(catalog), 0600); err != nil {
			t.Fatal(err)
		}
		got, err := Host{}.Models(home)
		if err != nil || len(got.Models) != 1 || got.Models[0].Model != "m" || !slices.Equal(got.Models[0].Efforts, []string{"high"}) {
			t.Fatalf("%+v %v", got, err)
		}
	}
}
