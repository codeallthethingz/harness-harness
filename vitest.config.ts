import { defineConfig } from "vitest/config";

// Separate from vite.config.ts so the tests do not load the React plugin. crapper reads coverage/lcov.info.
export default defineConfig({
  test: {
    environment: "jsdom",
    setupFiles: ["src/test/setup.ts"],
    coverage: { provider: "v8", reporter: ["lcov", "text-summary"], include: ["src/**/*.ts"] },
  },
});
