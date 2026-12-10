import { expect, test } from "vitest";
import "./App";

test("App.tsx imports without calling Tauri", () => {
  expect(true).toBe(true);
});
