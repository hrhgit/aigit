// 和 aigit-web/work_test.go 共用输入和完整预期输出。
import assert from "node:assert/strict";
import type { JsonObject, JsonValue } from "../kit/error.ts";
import {
  buildWork,
  type Change,
  Changes,
  Commits,
  type WorkInput,
} from "./mod.ts";

type Input =
  & Omit<WorkInput, "changes" | "commits" | "machineNames" | "distance">
  & {
    changes: Record<
      string,
      Omit<Change, "versions"> & { versions: Record<string, number> }
    >;
    commits: Record<string, JsonObject>;
    machineNames: Record<string, JsonValue>;
    distance: Record<string, JsonValue>;
  };

const samples: Array<{ name: string; input: Input; expected: JsonObject }> =
  JSON.parse(
    Deno.readTextFileSync(new URL("../../samples/work.json", import.meta.url)),
  );
for (const { name, input, expected } of samples) {
  Deno.test(name, () => {
    const changes = new Changes();
    for (const [id, c] of Object.entries(input.changes)) {
      changes.all.set(id, {
        ...c,
        versions: new Map(Object.entries(c.versions)),
      });
    }
    const commits = new Commits();
    for (const [id, c] of Object.entries(input.commits)) {
      commits.setForTest(id, c);
    }
    assert.deepEqual(
      buildWork({
        ...input,
        changes,
        commits,
        machineNames: new Map(Object.entries(input.machineNames)),
        distance: new Map(Object.entries(input.distance)),
      }),
      expected,
    );
  });
}
