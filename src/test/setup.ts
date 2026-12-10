// Runs before every test file: the app imports as in the desktop app, with Tauri's back end replaced by mocks.
import { vi } from "vitest";

// src/transport.ts picks Tauri's invoke over the phone's HTTP transport when this is present.
(window as unknown as { __TAURI_INTERNALS__: object }).__TAURI_INTERNALS__ = {};

// Each test sets what a command returns with vi.mocked(invoke); by default every command resolves to undefined.
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined), Channel: class { onmessage = () => {}; } }));

// jsdom has no matchMedia; App.tsx asks it at import whether the screen is touch.
window.matchMedia ??= ((query: string) => ({ matches: false, media: query, onchange: null, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, dispatchEvent: () => false })) as typeof window.matchMedia;

// Testing Library unmounts after each test only when vitest's globals are on; they are off here.
import { afterEach } from "vitest";
import { cleanup } from "@testing-library/react";
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});
