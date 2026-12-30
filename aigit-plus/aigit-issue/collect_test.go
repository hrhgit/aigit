package main

import (
	"fmt"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const epoch = 1800000000

func alarm(t *testing.T, since int64) []sight {
	t.Helper()
	var reply summary
	if err := kit.Decode([]byte(fmt.Sprintf(`{"ok":true,"alarms":[{"kind":"full","text":"满了","since":%d}]}`, since)), &reply); err != nil {
		t.Fatal(err)
	}
	return readStatus("disk", reply, nil)
}
func TestAlarmCountsOncePerStartAndNeedsThreeInAWeek(t *testing.T) {
	s := state{Signals: map[string]*signal{}}
	for _, since := range []int64{epoch, epoch, epoch + 100} {
		s.absorb(alarm(t, since), epoch+200)
	}
	if len(s.candidates(epoch+200)) != 0 {
		t.Fatal(s)
	}
	s.absorb(alarm(t, epoch+300), epoch+400)
	if got := s.candidates(epoch + 400); len(got) != 1 || got[0].Times != 3 {
		t.Fatal(got)
	}
	s.absorb(nil, epoch+500)
	if len(s.candidates(epoch+6*day)) != 1 || len(s.candidates(epoch+9*day)) != 0 {
		t.Fatal(s)
	}
}
func TestDayOldAlarmCountsOnlyWhileActive(t *testing.T) {
	s := state{Signals: map[string]*signal{}}
	s.absorb(alarm(t, epoch), epoch+day)
	if len(s.candidates(epoch+day)) != 1 {
		t.Fatal(s)
	}
	s.absorb(nil, epoch+day+1)
	if len(s.candidates(epoch+day+1)) != 0 {
		t.Fatal(s)
	}
}
func TestSilentPluginCountsEachTimeItBreaksAgain(t *testing.T) {
	s := state{Signals: map[string]*signal{}}
	for n, broken := range []bool{true, true, false, true, false, true} {
		var items []sight
		if broken {
			items = readStatus("web", summary{}, kit.Errorf("aigit", "没有回答"))
		}
		s.absorb(items, epoch+int64(n))
	}
	if got := s.candidates(epoch + 6); len(got) != 1 || got[0].Times != 3 {
		t.Fatal(got)
	}
}
func TestFlakyTestIsOfferedAtOnceAndNeverAfterSettlement(t *testing.T) {
	var reply summary
	if err := kit.Decode([]byte(`{"ok":true,"failures":[{"block":"all","state":"flaky","failed_tests":["a::b"],"updated_at":1800000000},{"block":"x","state":"failing","failed_tests":["c"],"updated_at":1800000000}]}`), &reply); err != nil {
		t.Fatal(err)
	}
	s := state{Signals: map[string]*signal{}}
	s.absorb(readStatus("test", reply, nil), epoch)
	got := s.candidates(epoch)
	if len(got) != 1 || !strings.Contains(got[0].What, "a::b") {
		t.Fatal(got)
	}
	s.Signals[got[0].ID].Done = true
	s.absorb(readStatus("test", reply, nil), epoch+9)
	if len(s.candidates(epoch+9)) != 0 {
		t.Fatal(s)
	}
}
