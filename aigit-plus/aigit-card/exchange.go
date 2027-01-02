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
	if req.Op != "refresh" && req.Op != "receive" {
		return nil, kit.Errorf("protocol", "需要 refresh 或 receive")
	}
	result, err := r.exchange(req.Machine, req.Op == "refresh", req.Sources)
	return object{"ok": true, "protocol": 1, "op": req.Op, "result": result}, err
}

func (r repository) exchange(machine *string, refresh bool, src sources) (object, error) {
	var h *history
	var incoming map[string]incomingFact
	if refresh {
		h = r.history()
	} else {
		var err error
		incoming, err = r.incoming(src)
		if err != nil {
			return nil, err
		}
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
	var report object
	var received *receivedFacts
	if !refresh {
		report, received, err = r.receive(incoming)
		if err != nil || machine == nil {
			return report, err
		}
	}
	cs, err := r.load(false)
	if err != nil {
		return nil, err
	}
	if err = cs.loadReceived(received); err != nil {
		return nil, err
	}
	result, drop, err := cs.processExchange(machine, refresh, h)
	if err != nil {
		return nil, err
	}
	lock.Unlock()
	lock = nil
	_, err = cs.notify(drop)
	if !refresh {
		return report, err
	}
	return result, err
}

func (cs *cards) processExchange(machine *string, refresh bool, h *history) (object, []string, error) {
	var err error
	dirty := refresh
	if refresh {
		if err = cs.finishManual(h); err != nil {
			return nil, nil, err
		}
		if machine == nil {
			if me, err := machineID(cs.work); err == nil {
				machine = &me
			}
		}
	} else {
		dirty, err = cs.adopt(*machine)
		if err != nil {
			return nil, nil, err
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
			h = cs.history()
		}
		if err = h.collect(cs); err != nil {
			return nil, nil, err
		}
	}
	if receive {
		var changed bool
		drop, changed, err = cs.receiveRequests(*machine, h)
		if err != nil {
			return nil, nil, err
		}
		dirty = dirty || changed
		if changed && !refresh {
			adopted, err := cs.adopt(*machine)
			if err != nil {
				return nil, nil, err
			}
			if adopted {
				h.invalidate()
				if err = h.collect(cs); err != nil {
					return nil, nil, err
				}
			}
		}
	} else if cs.acknowledge() {
		if err = cs.outgoing.save(cs.root); err != nil {
			return nil, nil, err
		}
		dirty = true
	}
	followed, err := cs.follow()
	if err != nil {
		return nil, nil, err
	}
	settled, err := cs.settle(h)
	if err != nil {
		return nil, nil, err
	}
	var result object
	if dirty || followed || settled {
		if h == nil {
			h = cs.history()
			if err = h.collect(cs); err != nil {
				return nil, nil, err
			}
		}
		result, err = cs.publish()
		if err != nil {
			if refresh {
				return nil, nil, err
			}
			warn(err, "更新任务卡事实失败：%v", err)
		}
	}
	return result, drop, nil
}
