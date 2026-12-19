// The mock answer to `global_metrics`: three weeks of work up to the fixtures' today, smaller for one project than for
// all, and nothing in a scenario with no projects. First prompt sizes are the same for any project, as the proxy
// records them for all; some days have no prompts.
import type { GlobalMetrics } from "../globalMetrics";
import type { Scenario } from "./scenarios";
import { NOW } from "./scenarios";

const DAYS = 21;

export function globalMetrics(s: Scenario, project: unknown): GlobalMetrics {
  if (s.projects.length === 0) return { days: [], unread: [], importing: [] };
  const share = typeof project === "string" ? 1 + (s.projects.findIndex((p) => p.id === project) % 3) : 0;
  // A repeating pattern, so the charts have shape without randomness that would change the screenshots.
  const wave = (i: number, n: number) => ((i * 7 + n) % 11) + (i % 7 === 5 || i % 7 === 6 ? 0 : 3);
  const days = Array.from({ length: DAYS }, (_, i) => {
    const day = new Date(NOW - (DAYS - 1 - i) * 86_400_000).toISOString().slice(0, 10);
    const prs = share ? Math.floor(wave(i, share) / 3) : wave(i, 0);
    const prompts = i % 9 === 4 ? 0 : 40 + wave(i, 2) * 6;
    const avg_prompt_bytes = prompts ? 180_000 + i * 2_400 + wave(i, 1) * 3_100 : 0;
    // Trimming takes off between a fifth and a third.
    const avg_trimmed_prompt_bytes = Math.round(avg_prompt_bytes * (0.67 + wave(i, 4) / 80));
    return { day, prs, lines: prs * (90 + wave(i, 5) * 23), tickets: prs + (i % 3), prompts, avg_prompt_bytes, avg_trimmed_prompt_bytes };
  });
  return { days, unread: [], importing: [] };
}
