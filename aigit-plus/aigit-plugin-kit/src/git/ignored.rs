/// 过滤 `git ls-files --others --ignored --directory -z` 的输出，去掉仅因“其下全是被忽略内容”
/// 而被 git 顺带列出的父目录折叠项：真正直接匹配规则的目录不会在同一次输出中再出现子项。
pub fn filter_leaf_entries<T: AsRef<[u8]> + Ord + Clone>(mut records: Vec<T>) -> Vec<T> {
    records.sort();
    records.dedup();
    let mut out = Vec::with_capacity(records.len());
    for i in 0..records.len() {
        let cur = &records[i];
        if cur.as_ref().ends_with(b"/")
            && let Some(next) = records.get(i + 1)
            && next.as_ref().starts_with(cur.as_ref())
        {
            continue;
        }
        out.push(records[i].clone());
    }
    out
}
