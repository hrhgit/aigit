// 多机引用命名规则：与 `aigit-pro/aigit-multi-kit/src/refs.rs` 对齐。

export const SITE_REF_ROOTS: readonly string[] = [
  "refs/heads/",
  "refs/aigit/machines/",
  "refs/aigit/v/",
];

const MACHINES_PREFIX = "refs/aigit/machines/";

/** 远端主干分支引用名：`refs/heads/<branch>`。 */
export function remoteMainRef(branch: string): string {
  return `refs/heads/${branch}`;
}

/** 从 `refs/aigit/machines/<machine>` 解析出 `<machine>`（非空且不含 `/`）。 */
export function parseMachineRef(refname: string): string | null {
  if (!refname.startsWith(MACHINES_PREFIX)) return null;
  const rest = refname.slice(MACHINES_PREFIX.length);
  if (rest.length === 0 || rest.includes("/")) return null;
  return rest;
}
