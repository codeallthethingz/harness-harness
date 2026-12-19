import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { GlobalMetricsPane } from "./globalMetrics";
import { backend, calls } from "./chat/chat.helpers";
import { makeProject } from "./mock/fixtures";
import { globalMetrics } from "./mock/globalMetrics";
import { scenarioFrom } from "./mock/scenarios";
import { Timeline } from "./dayCharts";
import { ShownPaneContext } from "./chat";

// The real charts, with Timeline watched for the series each chart is drawn in.
vi.mock("./dayCharts", async (real) => {
  const charts = await real<typeof import("./dayCharts")>();
  return { ...charts, Timeline: vi.fn(charts.Timeline) };
});

const projects = [makeProject("p1", "Widgets"), makeProject("p2", "Gadgets")];
const busy = scenarioFrom("");

test("the pane charts every project's days, and the dropdown asks again for one project", async () => {
  backend({ global_metrics: (a) => globalMetrics(busy, a.project) });
  const onClose = vi.fn();
  render(<GlobalMetricsPane projects={projects} onClose={onClose} />);
  for (const title of ["Pull requests merged per day", "Lines of code changed per day", "Tickets finished per day", "Average first prompt size per day"])
    expect(within((await screen.findByRole("heading", { name: title })).parentElement!).getAllByLabelText(/^2026-11-30: /)).toHaveLength(1);
  expect(calls("global_metrics")).toEqual([{ project: null }]);
  const prompts = screen.getByRole("heading", { name: "Average first prompt size per day" }).parentElement!;
  expect(within(prompts).getByText("before trimming")).toBeTruthy();
  expect(within(prompts).getByText("after trimming")).toBeTruthy();
  expect(prompts.querySelectorAll("polyline").length).toBeGreaterThanOrEqual(2);
  expect(within(prompts).getByLabelText(/^2026-11-30: [\d,]+ bytes before trimming, [\d,]+ bytes after trimming$/)).toBeTruthy();
  fireEvent.change(screen.getByRole("combobox", { name: "Project" }), { target: { value: "p2" } });
  expect(calls("global_metrics")).toEqual([{ project: null }, { project: "p2" }]);
  fireEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(onClose).toHaveBeenCalled();
});

test("a pane with no days says none were recorded, and names the repositories whose copy failed", async () => {
  backend({ global_metrics: () => ({ days: [], unread: ["o/r: gh failed"], importing: [] }) });
  render(<GlobalMetricsPane projects={projects} onClose={() => {}} />);
  expect(await screen.findByText("The last copy of merged pull requests from GitHub failed for o/r: gh failed.")).toBeTruthy();
  expect(screen.getAllByText("None recorded.")).toHaveLength(4);
});

test("while a repository's first copy runs, the pane says so and asks again until it has finished", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  let importing = ["o/new"];
  backend({ global_metrics: () => ({ days: [], unread: [], importing }) });
  render(<GlobalMetricsPane projects={projects} onClose={() => {}} />);
  expect(await screen.findByText("Copying the last year of merged pull requests from GitHub for o/new.")).toBeTruthy();
  importing = [];
  await act(() => vi.advanceTimersByTimeAsync(30_000));
  expect(screen.queryByText(/^Copying/)).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(calls("global_metrics")).toHaveLength(2);
  vi.useRealTimers();
});

test("the mock answers nothing with no projects, and the same prompt sizes for any project", () => {
  expect(globalMetrics(scenarioFrom("?scenario=empty"), null)).toEqual({ days: [], unread: [], importing: [] });
  const all = globalMetrics(busy, null).days;
  const one = globalMetrics(busy, busy.projects[0].id).days;
  expect(all).toHaveLength(21);
  expect(one.map((d) => d.avg_prompt_bytes)).toEqual(all.map((d) => d.avg_prompt_bytes));
  expect(one.reduce((a, d) => a + d.prs, 0)).toBeLessThan(all.reduce((a, d) => a + d.prs, 0));
});

test("a failed answer shows its error, and the next answer for another project clears it", async () => {
  backend({ global_metrics: (a) => (a.project ? { days: [], unread: [], importing: [] } : Promise.reject("no database")) });
  render(<GlobalMetricsPane projects={projects} onClose={() => {}} />);
  expect((await screen.findByRole("alert")).textContent).toBe("no database");
  fireEvent.change(screen.getByRole("combobox", { name: "Project" }), { target: { value: "p2" } });
  expect(await screen.findAllByText("None recorded.")).toHaveLength(4);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("an answer or failure for the project picked before arrives too late to change the pane", async () => {
  const late: { answer: (v: unknown) => void; fail: (e: unknown) => void }[] = [];
  const held = () => new Promise((answer, fail) => late.push({ answer, fail }));
  backend({ global_metrics: (a) => (a.project === "p2" ? { days: [], unread: [], importing: [] } : held()) });
  render(<GlobalMetricsPane projects={projects} onClose={() => {}} />);
  const select = screen.getByRole("combobox", { name: "Project" });
  fireEvent.change(select, { target: { value: "p1" } });
  fireEvent.change(select, { target: { value: "p2" } });
  expect(await screen.findAllByText("None recorded.")).toHaveLength(4);
  await act(async () => {
    late[0].answer(globalMetrics(busy, null));
    late[1].fail("too late");
  });
  expect(screen.getAllByText("None recorded.")).toHaveLength(4);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a chart is drawn from a day with a count of one, a count of nought says none, and no failed copy is named", async () => {
  const day = (prs: number, prompts: number) => ({ day: "2026-11-30", prs, lines: 0, tickets: 0, prompts, avg_prompt_bytes: 10, avg_trimmed_prompt_bytes: 8 });
  for (const [prs, prompts, none] of [[1, 0, 3], [0, 1, 3]]) {
    backend({ global_metrics: () => ({ days: [day(prs, prompts)], unread: [], importing: [] }) });
    const { unmount } = render(<GlobalMetricsPane projects={projects} onClose={() => {}} />);
    expect(await screen.findAllByText("None recorded.")).toHaveLength(none);
    expect(screen.queryByText(/failed for/)).toBeNull();
    unmount();
  }
});

test("the three bar charts are drawn in the first three series colours", async () => {
  backend({ global_metrics: (a) => globalMetrics(busy, a.project) });
  render(<GlobalMetricsPane projects={projects} onClose={() => {}} />);
  await screen.findByRole("heading", { name: "Pull requests merged per day" });
  expect(vi.mocked(Timeline).mock.calls.slice(-3).map(([p]) => p.series)).toEqual([1, 2, 3]);
});

test("a picked project is told to the chat by its own name, even an empty one", () => {
  backend({ global_metrics: () => ({ days: [], unread: [], importing: [] }) });
  const set = vi.fn();
  render(
    <ShownPaneContext.Provider value={[null, set]}>
      <GlobalMetricsPane projects={[makeProject("p3", "")]} onClose={() => {}} />
    </ShownPaneContext.Provider>,
  );
  fireEvent.change(screen.getByRole("combobox", { name: "Project" }), { target: { value: "p3" } });
  expect(set).toHaveBeenLastCalledWith({ kind: "global-metrics", key: "p3", name: "", pane: null });
});
