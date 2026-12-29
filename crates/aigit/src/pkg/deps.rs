//! 带版本约束的插件依赖图求解：传递依赖补齐、拓扑排序、循环依赖检测、
//! 单升保护既有依赖方、以及卸载时的反向依赖拦截与级联求解。

use super::manifest::{KERNEL_PROTOCOL, version_matches};
use aigit_core::error::{Result, err};
use semver::Version;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct UnitSpec {
    pub id: String,
    pub version: Version,
    pub requires: BTreeMap<String, String>,
    pub kernel_request: Option<i64>,
}

// 读清单时还不知道会选哪版核心。只在选定整套目标后核对，包括未换版的插件。
pub fn check_interfaces(units: &BTreeMap<String, UnitSpec>) -> Result<()> {
    let protocol = units
        .get("core")
        .and_then(|core| core.kernel_request)
        .unwrap_or(KERNEL_PROTOCOL);
    for unit in units.values() {
        check_interface(&unit.id, &unit.version, unit.kernel_request, protocol)?;
    }
    Ok(())
}

pub fn check_interface(
    id: &str,
    version: &Version,
    required: Option<i64>,
    protocol: i64,
) -> Result<()> {
    if let Some(required) = required
        && required != protocol
    {
        return err(
            "plugin_interface",
            format!("插件 {id} {version} 要求 kernel_request={required}，目标核心支持 {protocol}"),
        );
    }
    Ok(())
}

#[derive(Debug)]
pub struct InstallPlan {
    pub order: Vec<String>,
    // 已经装好的依赖也要检查入口和仓库登记。
    pub targets: Vec<String>,
}

/// 求解本次 `apply` / `install` 最终要安装/升级的单元顺序（被依赖者在前）。
///
/// - `requested`：用户本次请求安装/升级的单元 ID 列表（可含 `"core"`）。
/// - `available`：本次来源（大包/单包/源码）中提供的候选单元。
/// - `installed`：本机当前已激活的单元。
/// - `force`：为 `false` 时已装更高版本默认不降级，同版本默认跳过。
pub fn resolve_install(
    requested: &[String],
    available: &BTreeMap<String, UnitSpec>,
    installed: &BTreeMap<String, UnitSpec>,
    force: bool,
) -> Result<InstallPlan> {
    // 1. 递归扩展传递依赖，确定最终目标版本表 `final_state`。
    let mut final_state: BTreeMap<String, UnitSpec> = installed.clone();
    let mut to_install: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = requested.to_vec();
    let mut expanded: BTreeSet<String> = BTreeSet::new();

    while let Some(id) = queue.pop() {
        if !expanded.insert(id.clone()) {
            continue;
        }
        let chosen = select_unit(&id, available, installed, force, requested.contains(&id))?;
        let needs_write = match installed.get(&id) {
            None => true,
            Some(_cur) if force => available.contains_key(&id),
            Some(cur) => chosen.version.cmp_precedence(&cur.version).is_gt(),
        };
        if needs_write && available.contains_key(&id) {
            to_install.insert(id.clone());
        }
        for dep in chosen.requires.keys() {
            if !expanded.contains(dep) {
                queue.push(dep.clone());
            }
        }
        final_state.insert(id, chosen);
    }

    // 2. 在最终状态上验证全部依赖：
    //    - 被本次升级/安装涉及到的单元、以及所有保留的已装单元，其 `requires` 必须全部满足；
    //    - 若已装单元的依赖在本次被单升到不兼容版本，直接拦截并指明冲突方！
    //    - 若某个依赖尚未满足、但本次来源里有满足约束的新版，则一并拉入升级。
    let mut changed = true;
    while changed {
        changed = false;
        let snapshot: Vec<UnitSpec> = final_state.values().cloned().collect();
        for unit in snapshot {
            for (dep, req) in &unit.requires {
                match final_state.get(dep) {
                    Some(actual) if version_matches(&actual.version, req)? => {}
                    Some(actual) => {
                        if let Some(cand) = available.get(dep)
                            && version_matches(&cand.version, req)?
                            && (force || cand.version.cmp_precedence(&actual.version).is_ge())
                        {
                            final_state.insert(dep.clone(), cand.clone());
                            to_install.insert(dep.clone());
                            for sub in cand.requires.keys() {
                                if !final_state.contains_key(sub)
                                    && let Some(sub_cand) = available.get(sub)
                                {
                                    final_state.insert(sub.clone(), sub_cand.clone());
                                    to_install.insert(sub.clone());
                                }
                            }
                            changed = true;
                        } else {
                            return err(
                                "dependency_conflict",
                                format!(
                                    "插件 {} ({}) 要求 {} 满足 {}，但目标版本为 {}；请一并升级 {} 或先卸载 {}",
                                    unit.id,
                                    unit.version,
                                    dep,
                                    req,
                                    actual.version,
                                    unit.id,
                                    unit.id
                                ),
                            );
                        }
                    }
                    None => {
                        if let Some(cand) = available.get(dep)
                            && version_matches(&cand.version, req)?
                        {
                            final_state.insert(dep.clone(), cand.clone());
                            to_install.insert(dep.clone());
                            changed = true;
                        } else {
                            return err(
                                "missing_dependency",
                                format!(
                                    "插件 {} ({}) 依赖 {} ({})，但本机与当前安装包中均未找到满足条件的版本",
                                    unit.id, unit.version, dep, req
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    check_interfaces(&final_state)?;

    // 3. 环检测与拓扑排序（被依赖者排前面，先装底层再装上层）。
    expanded.extend(to_install.iter().cloned());
    let targets = topo_sort(&final_state, &expanded)?;
    let order = targets
        .iter()
        .filter(|id| to_install.contains(*id))
        .cloned()
        .collect();
    Ok(InstallPlan { order, targets })
}

fn select_unit(
    id: &str,
    available: &BTreeMap<String, UnitSpec>,
    installed: &BTreeMap<String, UnitSpec>,
    force: bool,
    explicit: bool,
) -> Result<UnitSpec> {
    match (available.get(id), installed.get(id)) {
        (Some(cand), Some(cur)) => {
            if force || cand.version.cmp_precedence(&cur.version).is_gt() {
                Ok(cand.clone())
            } else {
                // 已装同版或更高版本：默认不降级。
                Ok(cur.clone())
            }
        }
        (Some(cand), None) => Ok(cand.clone()),
        (None, Some(cur)) => Ok(cur.clone()),
        (None, None) => {
            if explicit {
                err("not_found", format!("当前来源中找不到插件 {id}"))
            } else {
                err(
                    "missing_dependency",
                    format!("缺少依赖插件 {id}，且当前安装包中未包含它"),
                )
            }
        }
    }
}

fn topo_sort(graph: &BTreeMap<String, UnitSpec>, wanted: &BTreeSet<String>) -> Result<Vec<String>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        Visiting,
        Visited,
    }
    fn visit(
        id: &str,
        graph: &BTreeMap<String, UnitSpec>,
        marks: &mut BTreeMap<String, Mark>,
        order: &mut Vec<String>,
        stack: &mut Vec<String>,
    ) -> Result<()> {
        match marks.get(id).copied() {
            Some(Mark::Visited) => return Ok(()),
            Some(Mark::Visiting) => {
                stack.push(id.to_owned());
                return err(
                    "dependency_cycle",
                    format!("检测到循环依赖：{}", stack.join(" -> ")),
                );
            }
            None => {}
        }
        marks.insert(id.to_owned(), Mark::Visiting);
        stack.push(id.to_owned());
        if let Some(spec) = graph.get(id) {
            for dep in spec.requires.keys() {
                visit(dep, graph, marks, order, stack)?;
            }
        }
        stack.pop();
        marks.insert(id.to_owned(), Mark::Visited);
        order.push(id.to_owned());
        Ok(())
    }

    let mut marks = BTreeMap::new();
    let mut full_order = Vec::new();
    let mut stack = Vec::new();
    for id in graph.keys() {
        visit(id, graph, &mut marks, &mut full_order, &mut stack)?;
    }
    // `core` 总是排在最前，其余按拓扑顺序（被依赖的先安装）。
    let mut ordered: Vec<String> = full_order
        .into_iter()
        .filter(|id| wanted.contains(id))
        .collect();
    if let Some(pos) = ordered.iter().position(|id| id == "core") {
        let core = ordered.remove(pos);
        ordered.insert(0, core);
    }
    Ok(ordered)
}

/// 求解卸载顺序：若存在反向依赖且未指定 `cascade`，明确报错列出依赖方；
/// `cascade = true` 时按逆拓扑序返回（依赖方先卸载、被依赖者后卸载）。
pub fn resolve_remove(
    requested: &[String],
    installed: &BTreeMap<String, UnitSpec>,
    cascade: bool,
) -> Result<Vec<String>> {
    for id in requested {
        if id == "core" {
            return err("usage", "不能卸载核心底座 core");
        }
        if !installed.contains_key(id) {
            return err("not_found", format!("插件 {id} 未安装"));
        }
    }
    let mut victims: BTreeSet<String> = requested.iter().cloned().collect();
    loop {
        let mut dependents = Vec::new();
        for (id, spec) in installed {
            if victims.contains(id) {
                continue;
            }
            if let Some(dep) = spec.requires.keys().find(|d| victims.contains(*d)) {
                dependents.push((id.clone(), dep.clone()));
            }
        }
        if dependents.is_empty() {
            break;
        }
        if !cascade {
            let desc = dependents
                .iter()
                .map(|(u, d)| format!("{u} 依赖 {d}"))
                .collect::<Vec<_>>()
                .join("；");
            return err(
                "dependency_conflict",
                format!("无法卸载：{desc}（如需一并卸载请加 --cascade）"),
            );
        }
        for (u, _) in dependents {
            victims.insert(u);
        }
    }
    let mut order = topo_sort(installed, &victims)?;
    order.reverse();
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(id: &str, v: &str, reqs: &[(&str, &str)]) -> (String, UnitSpec) {
        (
            id.into(),
            UnitSpec {
                id: id.into(),
                version: Version::parse(v).unwrap(),
                kernel_request: None,
                requires: reqs
                    .iter()
                    .map(|(k, r)| ((*k).into(), (*r).into()))
                    .collect(),
            },
        )
    }

    #[test]
    fn resolves_transitive_deps_in_topo_order_and_blocks_incompatible_upgrade() {
        let avail = BTreeMap::from([
            unit("card", "0.4.1-dev.10+aaaaaaaa", &[]),
            unit("web", "0.4.1-dev.10+aaaaaaaa", &[("card", "^0.4.0")]),
        ]);
        let installed = BTreeMap::new();
        let order = resolve_install(&["web".into()], &avail, &installed, false).unwrap();
        assert_eq!(order.order, vec!["card", "web"]);

        // 单独把 card 升到不兼容的 0.5.0：被已装 web 拦住。
        let cur = avail.clone();
        let breaking = BTreeMap::from([unit("card", "0.5.0", &[])]);
        let err = resolve_install(&["card".into()], &breaking, &cur, false).unwrap_err();
        assert_eq!(err.code, "dependency_conflict", "{err}");
    }

    #[test]
    fn does_not_downgrade_unless_forced_and_detects_cycles() {
        let installed = BTreeMap::from([unit("card", "0.4.2", &[])]);
        let rebuild = BTreeMap::from([unit("card", "0.4.2+abc", &[])]);
        assert!(
            resolve_install(&["card".into()], &rebuild, &installed, false)
                .unwrap()
                .order
                .is_empty()
        );
        let older = BTreeMap::from([unit("card", "0.4.1", &[])]);
        assert!(
            resolve_install(&["card".into()], &older, &installed, false)
                .unwrap()
                .order
                .is_empty()
        );
        assert_eq!(
            resolve_install(&["card".into()], &older, &installed, true)
                .unwrap()
                .order,
            vec!["card"]
        );

        let cyclic = BTreeMap::from([
            unit("a", "0.4.0", &[("b", "^0.4.0")]),
            unit("b", "0.4.0", &[("a", "^0.4.0")]),
        ]);
        let err = resolve_install(&["a".into()], &cyclic, &BTreeMap::new(), false).unwrap_err();
        assert_eq!(err.code, "dependency_cycle", "{err}");
    }

    #[test]
    fn remove_blocks_dependents_unless_cascade() {
        let installed = BTreeMap::from([
            unit("card", "0.4.0", &[]),
            unit("web", "0.4.0", &[("card", "^0.4.0")]),
        ]);
        let err = resolve_remove(&["card".into()], &installed, false).unwrap_err();
        assert_eq!(err.code, "dependency_conflict", "{err}");
        let cascade = resolve_remove(&["card".into()], &installed, true).unwrap();
        assert_eq!(cascade, vec!["web", "card"]);
    }
}
