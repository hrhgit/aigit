package kit

// Wake 合并“再检查一次”的信号，调用者负责保留每一项实际工作。
// 等待方先接收信号，再读取当前待办，处理期间的新信号留给下一轮。
type Wake chan struct{}

func NewWake() Wake { return make(Wake, 1) }

func (w Wake) Signal() {
	select {
	case w <- struct{}{}:
	default:
	}
}
