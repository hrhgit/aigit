package pipe

import "encoding/json/jsontext"

// Replay 让脚本从头算到下一个要等的地方。结果按完成顺序交回，保留 race 的赢家。
type Replay struct {
	Hash    string    `json:"hash"`
	Source  Load      `json:"source"`
	Name    string    `json:"name"`
	At      int64     `json:"at"`
	Seed    uint64    `json:"seed"`
	Results []Outcome `json:"results"`
}

type Action struct {
	Op   string         `json:"op"`
	Args jsontext.Value `json:"args"`
}

type Outcome struct {
	Index   int            `json:"index"`
	At      int64          `json:"at"`
	Data    jsontext.Value `json:"data,omitzero"`
	Code    string         `json:"code,omitzero" kit:"default"`
	Message string         `json:"message,omitzero" kit:"default"`
}
