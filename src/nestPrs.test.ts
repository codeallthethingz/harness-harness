import { expect, test } from "vitest";
import { nestPrs } from "./project";

const pr = (name: string, head: string, base: string, cwd = "/a") => ({ name, cwd, headRefName: head, baseRefName: base });

test("a pull request into another's branch comes right under it, to any depth", () => {
  const prs = [pr("grandchild", "c", "b"), pr("other", "x", "main"), pr("parent", "a", "main"), pr("child", "b", "a"), pr("elsewhere", "d", "a", "/b")];
  expect(nestPrs(prs, () => true).map((n) => `${n.depth} ${n.pr.name}`)).toEqual(["0 other", "0 parent", "1 child", "2 grandchild", "0 elsewhere"]);
});

test("one that may not nest keeps its place, and a loop stays flat", () => {
  const prs = [pr("child", "b", "a"), pr("parent", "a", "main")];
  expect(nestPrs(prs, (p) => p.name !== "child").map((n) => `${n.depth} ${n.pr.name}`)).toEqual(["0 child", "0 parent"]);
  const loop = [pr("one", "a", "b"), pr("two", "b", "a")];
  expect(nestPrs(loop, () => true).map((n) => n.pr.name).sort()).toEqual(["one", "two"]);
});

// The panel's `nests` scans the whole list, and the panel nests on every render: asking it per pair of pull requests
// took about 500 ms for 107 of them and kept the window's CPU at 100%.
test("asks nests once per pull request, not once per pair", () => {
  const prs = Array.from({ length: 107 }, (_, i) => pr(`${i}`, `b${i}`, i % 3 ? `b${i - 1}` : "main"));
  let asked = 0;
  const nested = nestPrs(prs, () => (asked++, true));
  expect(asked).toBeLessThanOrEqual(prs.length);
  expect(nested.slice(0, 4).map((n) => `${n.depth} ${n.pr.name}`)).toEqual(["0 0", "1 1", "2 2", "0 3"]);
});
