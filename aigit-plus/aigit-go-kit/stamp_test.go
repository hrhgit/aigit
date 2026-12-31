package kit

import (
	"bytes"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"testing"
)

func TestStampFormat(t *testing.T) {
	sample, err := os.ReadFile(filepath.Join(samples, "file-stamp.json"))
	if err != nil {
		t.Fatal(err)
	}
	actual, err := json.Marshal(FileStamp{FileIdentity{11, 42}, 107, 1798569900123456789})
	if err != nil || !bytes.Equal(bytes.TrimSpace(sample), actual) {
		t.Fatal(string(actual), err)
	}
}
