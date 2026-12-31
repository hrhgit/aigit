// 只用文件戳决定要不要再问 Git。引用值仍由 Git 解释，兼顾松散引用、打包与 reftable。

import fs from "node:fs";
import path from "node:path";

export interface FileStamp {
  dev: bigint;
  ino: bigint;
  size: bigint;
  mtimeNs: bigint;
}

export function fileStamp(filePath: string): FileStamp | null {
  try {
    const st = fs.statSync(filePath, { bigint: true });
    return {
      dev: st.dev,
      ino: st.ino,
      size: st.size,
      mtimeNs: st.mtimeNs,
    };
  } catch {
    return null;
  }
}

function sameStamp(a: FileStamp | null, b: FileStamp | null): boolean {
  if (a === null && b === null) return true;
  if (a === null || b === null) return false;
  return a.dev === b.dev &&
    a.ino === b.ino &&
    a.size === b.size &&
    a.mtimeNs === b.mtimeNs;
}

export class RefWatch {
  private readonly files: Map<string, FileStamp | null> = new Map();

  constructor(dir?: string, roots: readonly string[] = []) {
    if (dir !== undefined) {
      for (const file of ["packed-refs", "reftable/tables.list"]) {
        this.add(path.join(dir, file));
      }
      for (const root of roots) {
        this.add(path.join(dir, root));
      }
    }
  }

  private add(filePath: string): void {
    this.files.set(filePath, fileStamp(filePath));
  }

  /** 名字带目录的主分支在自己的目录里换引用，根目录的戳可能不变。 */
  addParents(dir: string, refs: Iterable<string>): void {
    const stop = path.resolve(dir);
    for (const name of refs) {
      let cur = path.dirname(path.join(stop, name));
      while (cur !== stop && !this.files.has(cur)) {
        this.add(cur);
        const parent = path.dirname(cur);
        if (parent === cur) break;
        cur = parent;
      }
    }
  }

  changed(): boolean {
    let dirty = false;
    for (const [filePath, previous] of this.files) {
      const current = fileStamp(filePath);
      if (!sameStamp(current, previous)) {
        dirty = true;
        this.files.set(filePath, current);
      }
    }
    return dirty;
  }
}
