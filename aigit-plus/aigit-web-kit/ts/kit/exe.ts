// 供 Windows 上的 git 定位和执行环境使用。
import fs from "node:fs";
import path from "node:path";

export const LOCATION_VARS: readonly string[] = [
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_INDEX_FILE",
  "GIT_COMMON_DIR",
  "GIT_OBJECT_DIRECTORY",
  "GIT_ALTERNATE_OBJECT_DIRECTORIES",
  "GIT_PREFIX",
];

export function canExecute(filePath: string): boolean {
  try {
    const st = fs.statSync(filePath);
    if (!st.isFile()) return false;
    if (Deno.build.os === "windows") return true;
    return (st.mode & 0o111) !== 0;
  } catch {
    return false;
  }
}

export function findInDir(dir: string, name: string): string | null {
  if (!name || !path.isAbsolute(dir)) return null;
  if (Deno.build.os === "windows") {
    const raw = Deno.env.get("PATHEXT") ?? ".COM;.EXE;.BAT;.CMD";
    const exts = raw.split(";").map((s) => s.trim()).filter((s) =>
      s.startsWith(".") && s.length > 1
    );
    const hasExt = path.extname(name) !== "";
    if (hasExt) {
      const exact = path.join(dir, name);
      if (canExecute(exact)) return exact;
    }
    for (const ext of exts) {
      const cand = path.join(dir, `${name}${ext}`);
      if (canExecute(cand)) return cand;
    }
    if (!hasExt) {
      const plain = path.join(dir, name);
      if (canExecute(plain)) return plain;
    }
    return null;
  }
  const cand = path.join(dir, name);
  return canExecute(cand) ? cand : null;
}

export function onPath(name: string, pathVar?: string): string | null {
  if (!name) return null;
  const raw = pathVar ?? Deno.env.get("PATH");
  if (!raw) return null;
  const sep = Deno.build.os === "windows" ? ";" : ":";
  for (const dir of raw.split(sep)) {
    if (!dir || !path.isAbsolute(dir)) continue;
    const hit = findInDir(dir, name);
    if (hit) return hit;
  }
  return null;
}
