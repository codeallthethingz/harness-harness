import { expect, it } from "vitest";
import { byMinor } from "./settings";

it("folds patches into their minor, newest first, keeping group order", () => {
  const out = byMinor([
    { version: "0.5.2", items: ["c"], published: "2026-03-03" },
    { version: "0.5.1", items: ["b"], published: "2026-03-02" },
    { version: "0.5.0", items: ["a"], published: "2026-03-01" },
    { version: "0.4.1", items: ["y"], published: "2026-02-02" },
  ]);
  expect(out).toEqual([
    { version: "0.5.0", items: ["c", "b", "a"], published: "2026-03-01", latest: "0.5.2" },
    { version: "0.4.0", items: ["y"], published: "2026-02-02", latest: "0.4.1" },
  ]);
});
