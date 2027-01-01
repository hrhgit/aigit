//! 等待期间只查已落盘的事件序号。on-event 可能不投递，故仍按原间隔复查。
use super::{CenterConn, DaemonCtx, Error, MIN_WAKE_STEP, Repo, Result, err};
use serde_json::json;
use std::time::{Duration, Instant};

// 空 ids 仍核对主干并返回同一快照的 last_event，不读取改动明细，
// 也省去 main 请求额外计算的分支对齐状态。同步本身仍读取完整的 main。
fn last_event(center: &mut CenterConn) -> Result<i64> {
    let reply = center.ask(&json!({"op": "changes", "ids": [], "on_disk": true}))?;
    if reply["main"].as_str().is_none_or(str::is_empty) {
        return err("no_main", "本机中心还没有主干提交");
    }
    reply["last_event"]
        .as_i64()
        .ok_or_else(|| Error::new("aigit", "中心回答里缺少 last_event"))
}

// 轮首先读，轮尾才知道读到了哪里。按读之前的时刻计时，长轮结束即复查。
// 轮内用的是另一条连接，不能据此撤掉等待流的重连退避。
pub(super) fn recheck_at(before_read: Instant, ctx: &DaemonCtx) -> Instant {
    if ctx.stream_backoff.is_zero() {
        before_read + MIN_WAKE_STEP
    } else {
        ctx.next_center_check
    }
}

pub(super) fn poll_center_for_events(repo: &Repo, ctx: &mut DaemonCtx, exiting: bool) -> bool {
    let now_inst = Instant::now();
    if now_inst < ctx.next_center_check && (!exiting || !ctx.stream_backoff.is_zero()) {
        return false;
    }
    let result = if ctx.last_center_error.is_some() {
        // 出错后先确认主干和机器号都能正常读取，再撤掉警报。
        ctx.poll_center.main_info(true).map(|info| info.last_event)
    } else {
        last_event(&mut ctx.poll_center)
    };
    match result {
        Ok(seq) => {
            ctx.next_center_check = now_inst + MIN_WAKE_STEP;
            let recovered = ctx.last_center_error.take().is_some();
            ctx.stream_backoff = Duration::ZERO;
            if seq > ctx.cursor {
                ctx.cursor = seq;
                true
            } else {
                recovered
            }
        }
        Err(e) => {
            ctx.note_center_error(repo, &e.message, true);
            // 中心流断了退避着重开（200ms -> 400ms -> ... -> 30s），不每 100ms 狂刷。
            let next_wait = if ctx.stream_backoff.is_zero() {
                Duration::from_millis(200)
            } else {
                (ctx.stream_backoff * 2).min(Duration::from_secs(30))
            };
            ctx.stream_backoff = next_wait;
            ctx.next_center_check = now_inst + next_wait;
            false
        }
    }
}

pub(super) fn has_unseen_event(ctx: &mut DaemonCtx) -> bool {
    ctx.poll_center
        .main_info(true)
        .is_ok_and(|info| info.last_event > ctx.cursor)
}
