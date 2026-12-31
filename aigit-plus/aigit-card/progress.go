package main

import (
	"fmt"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (c *card) stopDestination(generation uint64, at int64) (string, int64, bool) {
	if c.On == nil {
		return "", 0, false
	}
	orders := c.HandoffOrders
	if m := c.Moving; m != nil {
		if *c.On != m.On || c.Generation != m.Previous.Generation+1 {
			return "", 0, false
		}
		orders = &handoffOrders{m.PauseOrder, c.ordered()}
	}
	if orders == nil {
		return "", 0, false
	}
	return *c.On, orders.Offer, c.Generation > 0 && c.Generation-1 == generation && at == orders.Pause || generation == c.Generation && at == orders.Offer
}

func (r repository) beginMove(c *card, key, on string, d *destination) error {
	if c.Append != nil && c.Dir == "" {
		return kit.Errorf("no_session", "追加卡要在原会话开工，无法单独换机")
	}
	if c.Moving != nil || c.claiming() {
		return kit.Errorf("handoff_pending", "这张卡正在交接，接手确认后才能再次换机")
	}
	previous := *c
	previous.MoveResults = nil
	previous.HandoffReceipts = nil
	next := *c
	next.pause(stopped, previous.Result)
	next.ReportPending = false
	next.Moving = &moving{key, on, d, &previous, next.ordered()}
	if err := next.save(r.root); err != nil {
		return err
	}
	*c = next
	return nil
}

func (c *card) restoreMove(afterOffer bool) {
	prev := *c.Moving.Previous
	prev.Moving = c.Moving
	prev.Execution = nil
	prev.MoveResults = c.MoveResults
	prev.HandoffReceipts = c.HandoffReceipts
	if afterOffer {
		prev.Generation = c.Generation + 1
	}
	old := prev.Order
	prev.Order = c.Order
	prev.restoreOrder(old)
	*c = prev
}

func failure(err error) object {
	e := kit.AsError(err)
	return object{"ok": false, "error": e.Code, "message": e.Message}
}

func cancelled() object { return failure(kit.Errorf("cancelled", "换机交接已取消")) }
func (c *card) settleOffer(reply receipt) bool {
	m := c.Moving
	var response object
	switch reply.State {
	case "accepted":
		c.HandoffOrders = &handoffOrders{m.PauseOrder, c.ordered()}
		c.Handoff = nil
		response = object{"ok": true, "generation": c.Generation, "state": "active"}
	case "cancelled":
		c.restoreMove(true)
		c.stop(reply.Blocked)
		response = cancelled()
	case "dropped":
		c.restoreMove(true)
		c.finish(dropped, reply.Result, nil, nil)
		response = cancelled()
	case "failed":
		c.restoreMove(true)
		response = object{"ok": false, "error": reply.Error, "message": reply.Message}
	default:
		return false
	}
	c.rememberResult(m.Key, response)
	return true
}

func (r repository) advanceStop(c *card, me, pin string) (bool, error) {
	m := c.Moving
	if !c.here() || c.State != paused || c.Generation != m.Previous.Generation || c.ordered() != m.PauseOrder {
		c.rememberResult(m.Key, cancelled())
		return true, nil
	}
	if running, err := r.running(c); err != nil || running {
		return false, err
	}
	offer := *c
	offer.Order = m.Previous.Order
	offer.Result = m.Previous.Result
	err := r.requireDrafts(me, m.On)
	if err == nil {
		err = r.pass(&offer, m.On)
	}
	if kit.IsCode(err, "running") {
		return false, nil
	}
	if err != nil {
		c.restoreMove(false)
		c.rememberResult(m.Key, failure(err))
		return true, nil
	}
	if v := offer.Handoff.Version; v != nil {
		if _, err = r.git.Run(nil, "update-ref", pin, *v); err != nil {
			return false, err
		}
	}
	offer.Order.At = max(offer.Order.At, m.PauseOrder+1)
	if m.Destination != nil {
		m.Destination.apply(&offer.plan)
	}
	*c = offer
	return true, nil
}

func (cs *cards) advanceMoves(me string) (bool, error) {
	changed := false
	for _, c := range cs.items {
		m := c.Moving
		if m == nil || c.machine != nil {
			continue
		}
		generation := m.Previous.Generation + 1
		pin := fmt.Sprintf("refs/aigit/draft-pins/%s/%d", c.ID, generation)
		if c.MoveResults[m.Key] == nil {
			var progressed bool
			if value(c.On) == m.On && c.Generation == generation {
				for _, target := range cs.items {
					if value(target.machine) == m.On && target.ID == c.ID && c.settleOffer(target.receipt(generation)) {
						progressed = true
						break
					}
				}
			} else {
				var err error
				progressed, err = cs.advanceStop(c, me, pin)
				if err != nil {
					return false, err
				}
			}
			if !progressed {
				continue
			}
			if err := c.save(cs.root); err != nil {
				return false, err
			}
			changed = true
		}
		if c.MoveResults[m.Key] != nil {
			if _, err := cs.git.Run(nil, "update-ref", "-d", pin); err != nil {
				return false, err
			}
			c.Moving = nil
			if err := c.save(cs.root); err != nil {
				return false, err
			}
			changed = true
		}
	}
	return changed, nil
}
