//! 只等已落盘的事件。on-event 可能不投递，中心在等待中复查。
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

fn receive(ctx: &mut DaemonCtx, due: Instant, exiting: bool) -> Result<Option<i64>> {
    let now = Instant::now();
    let wake = due.min(now + MIN_WAKE_STEP);
    if now < ctx.next_center_check && (!exiting || !ctx.stream_backoff.is_zero()) {
        std::thread::sleep(
            wake.min(ctx.next_center_check)
                .saturating_duration_since(now),
        );
        return Ok(None);
    }
    if exiting {
        return last_event(&mut ctx.poll_center).map(Some);
    }
    // 等待流最多留到业务轮询或闲退，主循环仍按原步长检查配置和远端订阅。
    let recovering = ctx.last_center_error.is_some() || !ctx.stream_backoff.is_zero();
    let wait = if recovering {
        Duration::ZERO
    } else {
        due.saturating_duration_since(now)
            .min(Duration::from_secs(ctx.cfg.poll_interval).max(MIN_WAKE_STEP))
    };
    let Some(next) = ctx.poll_center.wait_event(ctx.cursor, wait, wake)? else {
        return Ok(None);
    };
    if recovering {
        // 等待和主干查询都恢复才撤掉警报。
        return ctx
            .poll_center
            .main_info(true)
            .map(|info| Some(info.last_event));
    }
    if next > ctx.cursor && !ctx.last_round_ok {
        // 一次等待只取一条。同步失败时轮首没有交回最新序号，合并积压，避免逐条重试。
        return last_event(&mut ctx.poll_center).map(Some);
    }
    Ok(Some(next))
}

pub(super) fn wait_for_local_event(
    repo: &Repo,
    ctx: &mut DaemonCtx,
    due: Instant,
    exiting: bool,
) -> bool {
    match receive(ctx, due, exiting) {
        Ok(None) => false,
        Ok(Some(seq)) => {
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
            ctx.next_center_check = Instant::now() + next_wait;
            false
        }
    }
}

pub(super) fn has_unseen_event(ctx: &mut DaemonCtx) -> bool {
    ctx.poll_center
        .main_info(true)
        .is_ok_and(|info| info.last_event > ctx.cursor)
}
