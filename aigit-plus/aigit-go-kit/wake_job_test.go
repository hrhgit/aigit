package kit

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"testing"
)

// 和命令行共用一份交接样例。退出时只允许登记的进程接手最后一笔。
func TestWakeHandoff(t *testing.T) {
	var sample struct {
		Owner   WakeOwner `json:"owner"`
		Waiting WakeJob   `json:"waiting"`
		Started WakeJob   `json:"started"`
	}
	readSample(t, "wake.json", &sample)
	dir := t.TempDir()
	file := func(name string) []byte {
		t.Helper()
		data, err := os.ReadFile(filepath.Join(dir, name))
		if err != nil {
			t.Fatal(err)
		}
		return data
	}
	launches := 0
	launch := func() (int, error) {
		launches++
		return sample.Started.PID, nil
	}
	if changed, err := UpdateWake(dir, &sample.Owner, 0, launch); err != nil || !changed {
		t.Fatalf("登记 %v %v", changed, err)
	}
	waiting, err := json.Marshal(sample.Waiting)
	if err != nil {
		t.Fatal(err)
	}
	if err := WriteAtomic(filepath.Join(dir, "job.json"), waiting); err != nil {
		t.Fatal(err)
	}
	if _, err := UpdateWake(dir, nil, sample.Owner.PID+1, launch); err != nil {
		t.Fatal(err)
	}
	var owner WakeOwner
	if err := Decode(file("ready.json"), &owner); err != nil {
		t.Fatal(err)
	}
	equal(t, owner, sample.Owner)
	equal(t, launches, 0)
	if _, err := UpdateWake(dir, nil, sample.Owner.PID, launch); err != nil {
		t.Fatal(err)
	}
	if _, err := UpdateWake(dir, nil, 0, launch); err != nil {
		t.Fatal(err)
	}
	var job WakeJob
	if err := Decode(file("job.json"), &job); err != nil {
		t.Fatal(err)
	}
	equal(t, job, sample.Started)
	equal(t, launches, 1)
}
