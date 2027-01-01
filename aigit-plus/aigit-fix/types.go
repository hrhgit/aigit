package main

import "encoding/json/jsontext"

type failure struct {
	BlockKey   string   `json:"block_key"`
	Block      string   `json:"block"`
	State      string   `json:"state"`
	Since      *string  `json:"since_commit" kit:"nullable"`
	TimedOut   bool     `json:"timed_out"`
	Unverified bool     `json:"unverified"`
	Tests      []string `json:"failed_tests"`
	Jobs       []string `json:"jobs" kit:"optional"`
	Episode    uint64   `json:"episode" kit:"optional"`
}

type snapshot struct {
	Failures []failure         `json:"failures" kit:"optional"`
	Version  int               `json:"version"`
	Seq      map[string]uint64 `json:"seq"`
	Jobs     map[string]*job   `json:"jobs"`
}

type report struct {
	Failures []failure `json:"failures" kit:"optional"`
	Recovery string    `json:"recovery" kit:"optional"`
	Version  int       `json:"version"`
	Seq      uint64    `json:"seq"`
	Main     string    `json:"main"`
	Items    []item    `json:"items"`
}

type about struct {
	Landing string `json:"landing" kit:"optional"`
	Change  string `json:"change" kit:"optional"`
	Dir     string `json:"dir" kit:"optional"`
}

type item struct {
	Version  string           `json:"version" kit:"optional"`
	Level    int              `json:"level" kit:"optional"`
	Key      string           `json:"key"`
	About    about            `json:"about"`
	Need     string           `json:"need"`
	Text     string           `json:"text"`
	Paths    []string         `json:"paths"`
	Recheck  bool             `json:"recheck" kit:"optional"`
	Checking bool             `json:"checking" kit:"optional"`
	Also     string           `json:"also" kit:"optional"`
	Flaky    bool             `json:"flaky" kit:"optional"`
	Runner   bool             `json:"runner" kit:"optional"`
	Block    string           `json:"block" kit:"optional"`
	Display  string           `json:"display" kit:"optional"`
	Anchor   string           `json:"anchor" kit:"optional"`
	Checks   []jsontext.Value `json:"checks" kit:"optional"`
}

type job struct {
	Watched      bool             `json:"watched,omitzero" kit:"optional"`
	SentLevel    int              `json:"sent_level" kit:"optional"`
	ReplayClear  bool             `json:"replay_clear" kit:"optional"`
	Source       string           `json:"source"`
	Origin       string           `json:"origin"`
	Items        []item           `json:"items"`
	Checks       []jsontext.Value `json:"checks"`
	Checked      jsontext.Value   `json:"checked" kit:"optional"`
	VerifiedMain string           `json:"verified_main"`
	Other        string           `json:"other_landing"`
	Handoff      *handoff         `json:"handoff"`
	By           string           `json:"by"`
	State        string           `json:"state"`
	Reason       string           `json:"reason"`
	Since        int64            `json:"since"`
	Handed       int64            `json:"handed_at"`
	Overdue      bool             `json:"overdue"`
	Address      string           `json:"address"`
	Card         *string          `json:"card"`
	TellDir      *string          `json:"tell_dir"`
	Pending      bool             `json:"pending"`
	SentKey      string           `json:"sent_key"`
	SentText     string           `json:"sent_text"`
	SentPaths    []string         `json:"sent_paths"`
	Confirmed    string           `json:"confirmed"`
	Checking     bool             `json:"checking"`
	Target       target           `json:"target"`
	Main         string           `json:"main"`
	Resolved     bool             `json:"resolved"`
	Abandoned    bool             `json:"abandoned"`
}

type target struct {
	Change string `json:"change"`
	Dir    string `json:"dir"`
	Agent  string `json:"agent"`
	Reason string `json:"reason"`
}

type handoff struct {
	Version   int               `json:"version"`
	Key       string            `json:"key"`
	Origin    string            `json:"origin" kit:"optional"`
	Text      string            `json:"text" kit:"optional"`
	Paths     []string          `json:"paths" kit:"optional"`
	Verifying bool              `json:"verifying" kit:"optional"`
	Joined    []string          `json:"joined" kit:"optional"`
	Waiting   []string          `json:"waiting" kit:"optional"`
	Checked   map[string]string `json:"checked" kit:"optional"`
	After     string            `json:"after" kit:"optional"`
	Abandoned bool              `json:"abandoned" kit:"optional"`
}
