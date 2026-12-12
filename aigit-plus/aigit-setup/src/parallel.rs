//! 复用 `aigit-plugin-kit` 按工作量分派的并行原语，保序收集批量检查结果。

use aigit_plugin_kit::util::for_each_parallel;
use std::sync::Mutex;

/// 对 `items` 中每项并发执行 `f` 并严格按输入顺序返回结果；
/// 并发上限复用 `aigit_plugin_kit::util::MAX_WORKERS`（8），0 或 1 项不建线程。
pub(crate) fn map_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.len() <= 1 {
        return items.iter().map(f).collect();
    }
    let slots: Vec<Mutex<Option<R>>> = (0..items.len()).map(|_| Mutex::new(None)).collect();
    let indices: Vec<usize> = (0..items.len()).collect();
    for_each_parallel(&indices, |&idx| {
        let out = f(&items[idx]);
        *slots[idx].lock().expect("parallel slot lock") = Some(out);
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .expect("parallel slot unlock")
                .expect("parallel slot filled")
        })
        .collect()
}
