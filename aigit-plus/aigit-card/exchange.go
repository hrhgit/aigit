package main

import (
	"slices"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) serve() (object, error) {
	var req struct {
		Protocol uint32  `json:"protocol"`
		Op       string  `json:"op"`
		Machine  *string `json:"machine"`
		Sources  sources `json:"sources" kit:"optional"`
	}
	if err := input(&req); err != nil {
		return nil, err
	}
	if req.Protocol != 1 {
		return nil, kit.Errorf("protocol", "需要 multi-facts v1")
	}
	var result object
	var err error
	switch req.Op {
	case "refresh":
		result, err = r.exchange(req.Machine, true)
	case "receive":
		result, err = r.receive(req.Sources)
		if err == nil && req.Machine != nil {
			_, err = r.exchange(req.Machine, false)
		}
	default:
		return nil, kit.Errorf("protocol", "需要 refresh 或 receive")
	}
	return object{"ok": true, "protocol": 1, "op": req.Op, "result": result}, err
}

func (r repository) exchange(machine *string, refresh bool) (object, error) {
	var h *history
	if refresh {
		h = r.history()
	}
	lock, err := r.lock()
	if err != nil {
		return nil, err
	}
	defer func() {
		if lock != nil {
			lock.Unlock()
		}
	}()
	cs, err := r.load(true)
	if err != nil {
		return nil, err
	}
	dirty := refresh
	if refresh {
		if err = cs.finishManual(h); err != nil {
			return nil, err
		}
		if machine == nil {
			if me, err := machineID(r.work); err == nil {
				machine = &me
			}
		}
	} else {
		dirty, err = cs.adopt(*machine)
		if err != nil {
			return nil, err
		}
	}
	var drop []string
	receive := machine != nil &&
		(refresh || len(cs.inbox(*machine)) > 0 || len(cs.outgoing.Answers) > 0 || slices.ContainsFunc(cs.items, func(c *card) bool {
			return c.machine == nil &&
				c.Moving != nil
		}))
	if refresh || receive {
		if h == nil {
			h = r.history()
		}
		if err = h.collect(cs); err != nil {
			return nil, err
		}
	}
	if receive {
		var changed bool
		drop, changed, err = cs.receiveRequests(*machine, h)
		if err != nil {
			return nil, err
		}
		dirty = dirty || changed
		if changed && !refresh {
			adopted, err := cs.adopt(*machine)
			if err != nil {
				return nil, err
			}
			if adopted {
				h.invalidate()
				if err = h.collect(cs); err != nil {
					return nil, err
				}
			}
		}
	} else if cs.acknowledge() {
		if err = cs.outgoing.save(cs.root); err != nil {
			return nil, err
		}
		dirty = true
	}
	followed, err := cs.follow()
	if err != nil {
		return nil, err
	}
	settled, err := cs.settle(h)
	if err != nil {
		return nil, err
	}
	var result object
	if dirty || followed || settled {
		if h == nil {
			h = r.history()
			if err = h.collect(cs); err != nil {
				return nil, err
			}
		}
		result, err = cs.publish()
		if err != nil {
			if refresh {
				return nil, err
			}
			warn(err, "更新任务卡事实失败：%v", err)
		}
	}
	lock.Unlock()
	lock = nil
	_, err = cs.notify(drop)
	return result, err
}
