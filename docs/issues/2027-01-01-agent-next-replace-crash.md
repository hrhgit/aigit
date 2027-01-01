---
status: fixed
area: aigit-plus/aigit-agent-next
seen: 2027-01-01 ruihuas-MacBook-Air.local 88454269
---

# 同键消息替换中断后重试成功，下一次附话仍带上旧消息

**现象：** 同一发送者向同一会话发两条同键的 next 消息，旧消息尚未开始送。新消息保存后、撤掉旧消息前退出，重启重试新请求仍返回新消息原编号 22222222。真实 Go 消息模块生成的附话含两条（11111111 旧的进度、22222222 新的进度），正常完成替换再重启只有新的一条。验证到生成正文，未连接真实宿主。

**重现：** 从旧消息等待中开始，Lean 枚举至三步得到保存新版、退出、重试。用临时消息表打开 message.Open，Book.Start 的回调在新消息第一次变为 waiting 时调用 os.Exit(42)。依次 Accept 旧、新两条消息，From=board、To=claude/fixture、Key=card:7、When=next、Need=read，Request 分别为 req1 和 req2。另起进程重开同一张表，用 req2 再 Accept，然后 Ripen、Take（Text）、Send、Compose。对照组取消回调退出，正常关闭后同样重开、重试。

**影响：** 发送者已经得到替换成功的结果，收件会话仍可能同时看到已经过时的指令和最新指令。

**已知原因：** message/book.go 的 Accept 先 Save 新消息，再 announce，最后 withdraw 旧消息。重启时没有补完替换。serve/say.go 和 Accept 看到相同请求号会直接返回已保存的结果。现有 say.before 和 say.saved 两个中断点在整个 Accept 调用的外面。

**处理：** 收下新话和替换旧话同一行落盘，多收件人也一次生效。Lean 枚举保存、退出、重试，Go 在首次报告时退出子进程再重开，核对只剩新版可发，旧话若发送中也不会在拒收后重新排队。
