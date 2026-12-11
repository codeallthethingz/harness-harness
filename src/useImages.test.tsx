import { act, renderHook } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import type { ClipboardEvent } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { MAX_IMAGES, useImages } from "./images";

// jsdom has no object URLs; each blob gets blob:1, blob:2… in the order it is shown.
let urls = 0;
const revoked: string[] = [];
beforeEach(() => {
  urls = 0;
  revoked.length = 0;
  URL.createObjectURL = vi.fn(() => `blob:${++urls}`);
  URL.revokeObjectURL = vi.fn((u: string) => void revoked.push(u));
  vi.mocked(invoke).mockImplementation(async (cmd: string) => (cmd === "save_attachment" ? `/tmp/saved-${urls}.png` : undefined));
});
afterEach(() => vi.mocked(invoke).mockReset());

const png = (name = "a.png") => new File([new Uint8Array([1, 2, 3])], name, { type: "image/png" });
const text = (name = "notes.txt") => new File(["hi"], name, { type: "text/plain" });

const hook = (box: HTMLTextAreaElement | null = null) => renderHook(() => useImages({ current: box }));
// Lets the save and its state updates settle.
const settle = () => act(async () => {});

const paste = (files: File[]) => {
  const preventDefault = vi.fn();
  const e = { clipboardData: { files }, preventDefault } as unknown as ClipboardEvent;
  return { e, preventDefault };
};

test("starts empty and not uploading", () => {
  const { result } = hook();
  expect(result.current.images).toEqual([]);
  expect(result.current.note).toBeNull();
  expect(result.current.uploading).toBe(false);
  expect(result.current.ready).toBe(false);
});

test("adding an image shows it uploading, then saves it and shows it ready", async () => {
  const { result } = hook();
  act(() => result.current.add([png("cat.png")]));
  expect(result.current.images).toHaveLength(1);
  expect(result.current.images[0]).toEqual({ id: expect.any(Number), name: "cat.png" });
  expect(result.current.uploading).toBe(true);
  expect(result.current.ready).toBe(false);
  await settle();
  expect(result.current.images[0]).toEqual({ id: expect.any(Number), name: "cat.png", url: "blob:1", path: "/tmp/saved-1.png" });
  expect(result.current.uploading).toBe(false);
  expect(result.current.ready).toBe(true);
  expect(result.current.note).toBeNull();
  expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);
  expect(vi.mocked(invoke)).toHaveBeenCalledWith("save_attachment", new Uint8Array([1, 2, 3]));
});

test("an image without a name is called Pasted image", () => {
  const { result } = hook();
  act(() => result.current.add([png("")]));
  expect(result.current.images[0].name).toBe("Pasted image");
});

test("each image gets its own id, and updates go to that image only", async () => {
  const { result } = hook();
  act(() => result.current.add([png("a.png"), text("b.txt")]));
  await settle();
  const [a, b] = result.current.images;
  expect(a.id).not.toBe(b.id);
  expect(a).toMatchObject({ name: "a.png", url: "blob:1", path: "/tmp/saved-1.png" });
  expect(a.error).toBeUndefined();
  expect(b).toEqual({ id: b.id, name: "b.txt", error: "This file is not an image. Add a PNG, JPEG, GIF, WebP or HEIC image." });
  expect(result.current.uploading).toBe(false);
  expect(result.current.ready).toBe(true);
});

test("a file that is not an image is shown with its error, not ready and not uploading", async () => {
  const { result } = hook();
  act(() => result.current.add([text()]));
  await settle();
  expect(result.current.images[0].error).toBe("This file is not an image. Add a PNG, JPEG, GIF, WebP or HEIC image.");
  expect(result.current.uploading).toBe(false);
  expect(result.current.ready).toBe(false);
  expect(vi.mocked(invoke)).not.toHaveBeenCalled();
});

test("a failed save is shown as the image's error", async () => {
  vi.mocked(invoke).mockRejectedValue("disk full");
  const { result } = hook();
  act(() => result.current.add([png()]));
  await settle();
  expect(result.current.images[0]).toMatchObject({ url: "blob:1", error: "disk full" });
  expect(result.current.images[0].path).toBeUndefined();
});

test("adding focuses the message box", () => {
  const box = document.createElement("textarea");
  document.body.append(box);
  const { result } = hook(box);
  act(() => result.current.add([]));
  expect(document.activeElement).toBe(box);
  box.remove();
});

test("adding up to the limit leaves no note", () => {
  const { result } = hook();
  act(() => result.current.add(Array.from({ length: MAX_IMAGES }, (_, n) => png(`${n}.png`))));
  expect(result.current.images).toHaveLength(MAX_IMAGES);
  expect(result.current.note).toBeNull();
});

test("adding past the limit keeps the first images that fit and says so", () => {
  const { result } = hook();
  act(() => result.current.add([png("1.png"), png("2.png")]));
  act(() => result.current.add(Array.from({ length: 6 }, (_, n) => png(`x${n}.png`))));
  expect(result.current.images.map((i) => i.name)).toEqual(["1.png", "2.png", "x0.png", "x1.png", "x2.png", "x3.png"]);
  expect(result.current.note).toBe("A message can carry at most 6 images; only the first 4 were added.");
});

test("adding to a full message adds nothing and says so without a count", () => {
  const { result } = hook();
  act(() => result.current.add(Array.from({ length: MAX_IMAGES }, (_, n) => png(`${n}.png`))));
  act(() => result.current.add([png("more.png")]));
  expect(result.current.images).toHaveLength(MAX_IMAGES);
  expect(result.current.images.some((i) => i.name === "more.png")).toBe(false);
  expect(result.current.note).toBe("A message can carry at most 6 images.");
});

test("a later add within the limit clears the note", () => {
  const { result } = hook();
  act(() => result.current.add(Array.from({ length: 7 }, (_, n) => png(`${n}.png`))));
  expect(result.current.note).not.toBeNull();
  act(() => result.current.remove(result.current.images[0].id));
  act(() => result.current.add([]));
  expect(result.current.note).toBeNull();
});

test("removing an image drops it, frees its preview and clears the note", async () => {
  const { result } = hook();
  act(() => result.current.add(Array.from({ length: 7 }, (_, n) => png(`${n}.png`))));
  await settle();
  const [first, second] = result.current.images;
  act(() => result.current.remove(first.id));
  expect(result.current.images.map((i) => i.id)).not.toContain(first.id);
  expect(result.current.images[0].id).toBe(second.id);
  expect(result.current.images).toHaveLength(5);
  expect(result.current.note).toBeNull();
  expect(revoked).toEqual([first.url]);
});

test("removing an image that has no preview frees nothing", () => {
  const { result } = hook();
  act(() => result.current.add([png()]));
  act(() => result.current.remove(result.current.images[0].id));
  expect(result.current.images).toEqual([]);
  expect(URL.revokeObjectURL).not.toHaveBeenCalled();
});

test("removing an id that is not there changes nothing and frees nothing", async () => {
  const { result } = hook();
  act(() => result.current.add([png()]));
  await settle();
  act(() => result.current.remove(-1));
  expect(result.current.images).toHaveLength(1);
  expect(URL.revokeObjectURL).not.toHaveBeenCalled();
});

test("clear drops every image, frees the previews it has and clears the note", async () => {
  const { result } = hook();
  act(() => result.current.add([png("a.png"), text()]));
  await settle();
  act(() => result.current.add(Array.from({ length: 6 }, (_, n) => png(`${n}.png`))));
  expect(result.current.note).not.toBeNull();
  await settle();
  act(() => result.current.clear());
  expect(result.current.images).toEqual([]);
  expect(result.current.note).toBeNull();
  expect(revoked).toEqual(["blob:1", "blob:2", "blob:3", "blob:4", "blob:5"]);
});

test("pasting images adds only the images and stops the paste", () => {
  const { result } = hook();
  const { e, preventDefault } = paste([png("p.png"), text()]);
  act(() => result.current.onPaste(e));
  expect(preventDefault).toHaveBeenCalledTimes(1);
  expect(result.current.images.map((i) => i.name)).toEqual(["p.png"]);
});

test("pasting text with no images pastes as usual", () => {
  const { result } = hook();
  const { e, preventDefault } = paste([text()]);
  act(() => result.current.onPaste(e));
  expect(preventDefault).not.toHaveBeenCalled();
  expect(result.current.images).toEqual([]);
});
