package main

type plan struct {
	Claims   []string `json:"claims,omitzero" kit:"optional"`
	Title    *string  `json:"title,omitzero" kit:"optional"`
	Goal     *string  `json:"goal"`
	DoneWhen *string  `json:"done_when"`
	Plan     *string  `json:"plan"`
	Bounds   []string `json:"bounds" kit:"optional"`
	Files    []string `json:"files"`
	Alters   []string `json:"alters"`
	Tests    []string `json:"tests"`
	Parts    []part   `json:"parts,omitempty" kit:"optional"`
	Minutes  *uint32  `json:"minutes"`
	After    []string `json:"after"`
	Follows  *string  `json:"follows"`
	Append   *string  `json:"append,omitzero" kit:"optional"`
	Watch    *origin  `json:"watch,omitzero" kit:"optional"`
	To       *string  `json:"to"`
	Model    *string  `json:"model"`
	Effort   *string  `json:"effort"`
	Speed    *string  `json:"speed"`
	On       *string  `json:"on"`
}

type origin struct {
	Rule   string `json:"rule"`
	Number uint64 `json:"number"`
	Key    string `json:"key"`
	Reason string `json:"reason"`
	At     int64  `json:"at"`
}

type order struct {
	At  int64   `json:"at"`
	Say *string `json:"say"`
}

type executionResult struct {
	Execution string   `json:"execution"`
	Result    string   `json:"result"`
	Lessons   []string `json:"lessons"`
	Left      []string `json:"left,omitempty" kit:"optional"`
}

type wait struct {
	Reason         string `json:"reason"`
	CheckAt        int64  `json:"check_at"`
	Since          int64  `json:"since"`
	StartedOrderAt *int64 `json:"started_order_at,omitzero" kit:"optional"`
}

type evidence struct {
	Execution string  `json:"execution"`
	Confirmed bool    `json:"confirmed"`
	Reason    *string `json:"reason"`
	Error     *string `json:"error"`
	Model     *string `json:"model"`
	Effort    *string `json:"effort"`
	Speed     *string `json:"speed"`
}

type landing struct {
	Version *string `json:"version"`
	Commit  string  `json:"commit"`
}

type record struct {
	Agent           *string   `json:"agent,omitzero" kit:"optional"`
	Result          *string   `json:"result,omitzero" kit:"optional"`
	Lessons         []string  `json:"lessons,omitempty" kit:"optional"`
	Left            []string  `json:"left,omitempty" kit:"optional"`
	Requests        []object  `json:"requests,omitempty" kit:"optional"`
	Actual          []string  `json:"actual,omitempty" kit:"optional"`
	Landed          []string  `json:"landed,omitempty" kit:"optional"`
	Pending         []string  `json:"pending,omitempty" kit:"optional"`
	Delivery        *delivery `json:"delivery,omitzero" kit:"optional"`
	DeliveryUnknown bool      `json:"delivery_unknown,omitzero" kit:"optional"`
}

type transfer struct {
	Base     string         `json:"base"`
	Version  *string        `json:"version,omitzero" kit:"optional"`
	History  []record       `json:"history,omitempty" kit:"optional"`
	Received *receivedDraft `json:"received,omitzero" kit:"optional"`
}

type receivedDraft struct {
	Change  string `json:"change"`
	Version string `json:"version"`
}

type moving struct {
	Key         string       `json:"key"`
	On          string       `json:"on"`
	Destination *destination `json:"destination,omitzero" kit:"optional"`
	Previous    *card        `json:"previous"`
	PauseOrder  int64        `json:"pause_order"`
}

type handoffOrders struct {
	Pause int64 `json:"pause"`
	Offer int64 `json:"offer"`
}

type settings struct {
	Model  *string `json:"model"`
	Effort *string `json:"effort"`
	Speed  *string `json:"speed"`
}

type destination struct {
	To *string `json:"to"`
	settings
}

type delivery []landing
type card struct {
	Format uint32 `json:"format"`
	ID     string `json:"id"`
	plan
	Agent             *string            `json:"agent"`
	Dir               string             `json:"dir"`
	Main              string             `json:"main"`
	Start             int64              `json:"start"`
	OpenedAt          *versionBoundary   `json:"opened_at,omitzero" kit:"optional"`
	ClosedAt          *versionBoundary   `json:"closed_at,omitzero" kit:"optional"`
	End               *int64             `json:"end"`
	State             state              `json:"state"`
	Reason            reason             `json:"reason,omitzero" kit:"optional"`
	Result            *string            `json:"result"`
	Lessons           []string           `json:"lessons"`
	Left              []string           `json:"left" kit:"optional"`
	ReplacedBy        *string            `json:"replaced_by"`
	By                *string            `json:"by"`
	ByDir             *string            `json:"by_dir"`
	ReportPending     bool               `json:"report_pending" kit:"optional"`
	Published         *int64             `json:"published"`
	Log               *string            `json:"log"`
	Generation        uint64             `json:"generation" kit:"optional"`
	Revision          uint64             `json:"revision,omitzero" kit:"optional"`
	EditPending       bool               `json:"edit_pending,omitzero" kit:"optional"`
	Started           *uint64            `json:"started_revision,omitzero" kit:"optional"` // 上次开工时给的是哪版计划
	Execution         *string            `json:"execution,omitzero" kit:"optional"`
	Launch            *evidence          `json:"launch,omitzero" kit:"optional"`
	ResumeOnly        bool               `json:"resume_only,omitzero" kit:"optional"`
	ExecutionResults  []executionResult  `json:"execution_results,omitempty" kit:"optional"`
	AssignedBy        *string            `json:"assigned_by,omitzero" kit:"optional"`
	Handoff           *transfer          `json:"handoff,omitzero" kit:"optional"`
	Delivery          *delivery          `json:"delivery,omitzero" kit:"optional"`
	PartsDone         []partDone         `json:"parts_done,omitempty" kit:"optional"`
	OwnStop           bool               `json:"own_stop,omitzero" kit:"optional"`
	ManualRecordClean *bool              `json:"manual_record_clean,omitzero" kit:"optional"`
	Moving            *moving            `json:"moving,omitzero" kit:"optional"`
	HandoffOrders     *handoffOrders     `json:"handoff_orders,omitzero" kit:"optional"`
	MoveResults       map[string]object  `json:"move_results,omitempty" kit:"optional"`
	HandoffReceipts   map[string]receipt `json:"handoff_receipts,omitempty" kit:"optional"`
	Message           *string            `json:"message,omitzero" kit:"optional"`
	Order             *order             `json:"order,omitzero" kit:"optional"`
	Wait              *wait              `json:"wait,omitzero" kit:"optional"`
	Auto              bool               `json:"auto,omitzero" kit:"optional"`
	// 以下只在查卡时计算。
	ledger      `json:"-"`
	running     *bool
	ephemeral   bool
	actual      []string
	turns       []*turn
	machine     *string
	unavailable bool
	last        int64
	actualTotal int
	fromReply   bool
}

type turn struct {
	Agent    string  `json:"agent"`
	Session  string  `json:"session"`
	Dir      string  `json:"dir"`
	Start    int64   `json:"start"`
	End      *int64  `json:"end"`
	LastSeen *int64  `json:"last_seen"`
	State    string  `json:"state"`
	Text     *string `json:"text"`
	Reply    *string `json:"reply"`
	until    *int64
}
