package main

func (q *entry) active() bool { return q.State == "queued" || q.State == "waiting" }

// broken 是环境出错才被拒的。同一版过会儿再排可能就好了。
func (q *entry) broken() bool {
	return q != nil && q.State == "rejected" && q.Detail != nil && q.Detail.Infra
}

func (s snapshot) needsRequest() bool {
	v := s.version()
	if s.Status.Last != nil && s.Status.Last.Version == v {
		return false
	}
	q := s.Status.Queue
	if q == nil || q.Version != v {
		return true
	}
	main := value(q.Main)
	if main == "" && q.Detail != nil {
		main = value(q.Detail.Main)
	}
	return q.State == "noop" || q.State == "rejected" && (q.Reason == "conflict" || main != "" && main != s.Main)
}

func (w *work) land(s snapshot) error {
	if found := s.unfinished(); len(found) > 0 {
		return w.settle(found)
	}
	if s.Missed.Kind() != 'n' {
		return w.settle([]trouble{{Kind: "following", By: itself, Text: "目录还没跟上自己先前的落地"}})
	}
	held, err := occupied(w.Dir)
	if err != nil {
		return w.settle([]trouble{centerFailed(err)})
	}
	if held {
		return w.settle([]trouble{{Kind: "held", By: itself, Text: "目录一直被占着"}})
	}
	q := s.Status.Queue
	if s.needsRequest() || w.Type == "timer.fired" && q != nil && q.Version == w.Version && q.broken() {
		// 被杀后重复核对同一版，已有条目或已经落地时由中心给出结局。
		if err := w.save(); err != nil {
			return err
		}
		if q, err = enqueue(w.Dir, s); err != nil {
			return w.settle([]trouble{centerFailed(err)})
		}
	}
	w.Due, w.Commit, w.Asked = "", false, w.Version
	if q == nil || q.Version != w.Version {
		return w.finished() // 这一版早就落过了
	}
	if q.active() && w.Ending != "" {
		if q, err = finish(w.Dir, q); err != nil {
			return w.settle([]trouble{centerFailed(err)})
		}
	}
	if q.State == "landed" || q.State == "noop" {
		clear(w.Failed)
		clear(w.Writers)
		return w.finished()
	}
	return w.settle([]trouble{q.trouble(s.Status.Version.Base, w.Dir)})
}
