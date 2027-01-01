package serve

import "testing"

func TestSeveralIntervalsMissed(t *testing.T) {
	for _, missed := range []string{"latest", "skip"} {
		a := alarm{Next: 100, Every: 10, Missed: missed}
		got := a.plan(149, true)
		if got.Next != 150 || missed == "latest" && got.Firing != 140 || missed == "skip" && got.Firing != 0 {
			t.Fatalf("%+v", got)
		}
		if got.Firing != 0 && got.plan(165, true) != got {
			t.Fatal("已选中的一次还没发完，重启时又换了一次")
		}
		got.Firing = 0
		if next := got.plan(150, false); next.Firing != 150 || next.Next != 160 {
			t.Fatal(next)
		}
	}
}

func TestSkipAfterInterruptedFiring(t *testing.T) {
	pending := alarm{Firing: 100, Since: 7, Next: 110, Every: 10, Missed: "skip"}
	got := pending.plan(149, true)
	if got.Firing != 100 || got.Since != 7 || got.Next != 150 {
		t.Fatalf("重启要先核对原来那次，跳过停机期间的其他时刻：%+v", got)
	}
}
