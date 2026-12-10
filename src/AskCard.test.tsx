import { act, fireEvent, render, screen } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { expect, test, vi } from "vitest";
import { AskCard } from "./App";

type Question = { question: string; header: string; options: { label: string; description: string }[]; multiSelect: boolean };

const q = (over: Partial<Question> = {}): Question => ({
  question: "Which colour?",
  header: "Colour",
  options: [
    { label: "Red", description: "" },
    { label: "Blue", description: "the sky" },
  ],
  multiSelect: false,
  ...over,
});

// `pane` given as undefined stays undefined; left out, the card has the terminal %7.
const card = (questions: Question[], ...rest: [(string | null | undefined)?, boolean?]) => {
  const [pane, screenDialog] = rest;
  return render(
    <AskCard
      asked={{ time: "2026-12-09T10:00:00Z", questions, ...(screenDialog === undefined ? {} : { screen: screenDialog }) }}
      pane={rest.length > 0 ? pane : "%7"}
    />,
  );
};

const choice = (name: RegExp | string) => screen.getByRole("button", { name });
const answerButton = () => screen.getByRole("button", { name: /^(Answer|Answering…)$/ });
// App.tsx also reports keys and clicks to the Mac (`mac_in_use`); only answers count here.
const sent = () => vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd !== "mac_in_use");
// Lets a rejected invoke settle and React re-render.
const settle = () => act(async () => {});

test("shows the header, the question and each choice with its description", () => {
  card([q()]);
  expect(screen.getByText("Colour").tagName).toBe("LEGEND");
  expect(screen.getByText("Which colour?")).toBeTruthy();
  const red = choice("Red");
  expect(red.textContent).toBe("Red");
  expect(red.getAttribute("title")).toBeNull();
  const blue = choice(/Blue/);
  expect(blue.textContent).toBe("Blue — the sky");
  expect(blue.getAttribute("title")).toBe("the sky");
  expect(blue.querySelector("span.muted")?.textContent).toBe(" — the sky");
  expect(red.getAttribute("aria-pressed")).toBe("false");
});

test("a question with no header is headed Question", () => {
  card([q({ header: "" })]);
  expect(screen.getByText("Question").tagName).toBe("LEGEND");
});

test("a lone single choice answers on click and then stays disabled", async () => {
  card([q()]);
  expect(screen.queryByRole("button", { name: "Answer" })).toBeNull();
  fireEvent.click(choice(/Blue/));
  expect(sent()).toEqual([["answer_question", { pane: "%7", answers: [{ picks: [2], multi: false, screen: undefined }] }]]);
  expect(choice(/Blue/).getAttribute("aria-pressed")).toBe("true");
  expect(choice("Red").getAttribute("aria-pressed")).toBe("false");
  await settle();
  expect(screen.getByRole("group").hasAttribute("disabled")).toBe(true);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a lone question shown on screen has no Other field and passes screen on", () => {
  card([q()], "%7", true);
  expect(screen.queryByRole("textbox")).toBeNull();
  fireEvent.click(choice("Red"));
  expect(sent()).toEqual([["answer_question", { pane: "%7", answers: [{ picks: [1], multi: false, screen: true }] }]]);
});

test("a lone question answered in the Other field shows an Answer button that sends the text", async () => {
  card([q()]);
  const other = screen.getByRole("textbox", { name: "Other answer to: Which colour?" });
  expect(other.getAttribute("placeholder")).toBe("Other");
  fireEvent.change(other, { target: { value: "  " } });
  expect(screen.queryByRole("button", { name: "Answer" })).toBeNull();
  fireEvent.change(other, { target: { value: "Green" } });
  expect((other as HTMLInputElement).value).toBe("Green");
  fireEvent.click(answerButton());
  expect(sent()).toEqual([["answer_question", { pane: "%7", answers: [{ picks: [3], text: "Green" }] }]]);
  expect(answerButton().textContent).toBe("Answering…");
  expect(answerButton().hasAttribute("disabled")).toBe(true);
});

test("Enter in the Other field answers once the answer is ready, except while composing", () => {
  card([q()]);
  const other = screen.getByRole("textbox");
  fireEvent.keyDown(other, { key: "Enter" });
  expect(sent()).toEqual([]);
  fireEvent.change(other, { target: { value: "Green" } });
  fireEvent.keyDown(other, { key: "a" });
  fireEvent.keyDown(other, { key: "Enter", isComposing: true });
  expect(sent()).toEqual([]);
  fireEvent.keyDown(other, { key: "Enter" });
  expect(sent()).toEqual([["answer_question", { pane: "%7", answers: [{ picks: [3], text: "Green" }] }]]);
});

test("typing in the Other field clears that question's choice, and a choice clears its Other field", () => {
  card([q(), q({ question: "Which size?", header: "Size", options: [{ label: "Small", description: "" }] })]);
  const [colourOther, sizeOther] = screen.getAllByRole("textbox") as HTMLInputElement[];
  fireEvent.click(choice("Red"));
  fireEvent.click(choice("Small"));
  fireEvent.change(sizeOther, { target: { value: "Huge" } });
  expect(choice("Small").getAttribute("aria-pressed")).toBe("false");
  expect(choice("Red").getAttribute("aria-pressed")).toBe("true");
  fireEvent.change(colourOther, { target: { value: "Green" } });
  expect(choice("Red").getAttribute("aria-pressed")).toBe("false");
  fireEvent.click(choice(/Blue/));
  expect(colourOther.value).toBe("");
  expect(sizeOther.value).toBe("Huge");
  expect(choice(/Blue/).getAttribute("aria-pressed")).toBe("true");
  fireEvent.click(choice("Red"));
  expect(choice(/Blue/).getAttribute("aria-pressed")).toBe("false");
  expect(sent()).toEqual([]);
  fireEvent.click(answerButton());
  expect(sent()).toEqual([
    ["answer_question", { pane: "%7", answers: [{ picks: [1], multi: false, screen: undefined }, { picks: [2], text: "Huge" }] }],
  ]);
});

test("several questions wait for every answer before Answer is enabled", () => {
  card([q(), q({ question: "Which size?", header: "Size", options: [{ label: "Small", description: "" }] })]);
  expect(answerButton().textContent).toBe("Answer");
  expect(answerButton().hasAttribute("disabled")).toBe(true);
  fireEvent.click(choice("Red"));
  expect(answerButton().hasAttribute("disabled")).toBe(true);
  fireEvent.change(screen.getAllByRole("textbox")[1], { target: { value: " " } });
  expect(answerButton().hasAttribute("disabled")).toBe(true);
  fireEvent.keyDown(screen.getAllByRole("textbox")[1], { key: "Enter" });
  expect(sent()).toEqual([]);
  fireEvent.click(choice("Small"));
  expect(answerButton().hasAttribute("disabled")).toBe(false);
});

test("a multiple choice question toggles its boxes and has no Other field", () => {
  card([q({ multiSelect: true })]);
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(choice("☐ Red")).toBeTruthy();
  expect(answerButton().hasAttribute("disabled")).toBe(true);
  fireEvent.click(choice("☐ Red"));
  fireEvent.click(choice(/☐ Blue/));
  expect(choice("☑ Red").getAttribute("aria-pressed")).toBe("true");
  expect(sent()).toEqual([]);
  fireEvent.click(choice("☑ Red"));
  expect(choice("☐ Red").getAttribute("aria-pressed")).toBe("false");
  expect(choice(/☑ Blue/).textContent).toBe("☑ Blue — the sky");
  fireEvent.click(answerButton());
  expect(sent()).toEqual([["answer_question", { pane: "%7", answers: [{ picks: [2], multi: true, screen: undefined }] }]]);
});

test("a multiple choice question keeps the Other text of another question", () => {
  card([q(), q({ question: "Which sizes?", header: "Sizes", options: [{ label: "Small", description: "" }], multiSelect: true })]);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Green" } });
  fireEvent.click(choice("☐ Small"));
  expect((screen.getByRole("textbox") as HTMLInputElement).value).toBe("Green");
  fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
  expect(sent()).toEqual([
    ["answer_question", { pane: "%7", answers: [{ picks: [3], text: "Green" }, { picks: [1], multi: true, screen: undefined }] }],
  ]);
});

test("a failed answer shows the error and enables the card again", async () => {
  vi.mocked(invoke).mockRejectedValueOnce("The pane is gone.");
  card([q(), q({ question: "Which size?", header: "Size", options: [{ label: "Small", description: "" }] })]);
  fireEvent.click(choice("Red"));
  fireEvent.click(choice("Small"));
  fireEvent.click(answerButton());
  await settle();
  expect(screen.getByRole("alert").textContent).toBe("The pane is gone.");
  expect(screen.getByRole("alert").className).toBe("error");
  expect(answerButton().textContent).toBe("Answer");
  expect(answerButton().hasAttribute("disabled")).toBe(false);
  for (const g of screen.getAllByRole("group")) expect(g.hasAttribute("disabled")).toBe(false);
  fireEvent.click(answerButton());
  expect(screen.queryByRole("alert")).toBeNull();
  expect(sent().length).toBe(2);
});

test("a failed lone answer re-enables the choices", async () => {
  vi.mocked(invoke).mockRejectedValueOnce(new Error("no"));
  card([q()]);
  fireEvent.click(choice("Red"));
  await settle();
  expect(screen.getByRole("alert").textContent).toBe("Error: no");
  expect(screen.getByRole("group").hasAttribute("disabled")).toBe(false);
});

test("a lone question with Other text keeps its Answer button enabled until sent", async () => {
  vi.mocked(invoke).mockRejectedValueOnce("x");
  card([q()]);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Green" } });
  expect(answerButton().hasAttribute("disabled")).toBe(false);
  fireEvent.click(answerButton());
  await settle();
  expect(answerButton().textContent).toBe("Answer");
  expect(answerButton().hasAttribute("disabled")).toBe(false);
});

test.each([null, undefined])("an agent with no terminal (%s) shows why and sends nothing", (pane) => {
  card([q()], pane);
  expect(screen.getByText("This agent has no terminal of its own, so the question cannot be answered here.").className).toBe("muted");
  expect(screen.getByRole("group").hasAttribute("disabled")).toBe(true);
  // A disabled fieldset stops a real click; the event is sent anyway to reach answer's own guard.
  fireEvent.click(choice("Red"));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Green" } });
  expect(answerButton().hasAttribute("disabled")).toBe(true);
  fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
  expect(sent()).toEqual([]);
  expect(answerButton().textContent).toBe("Answer");
});

test("several questions with no terminal keep Answer disabled once ready", () => {
  card([q({ multiSelect: true })], null);
  fireEvent.click(choice("☐ Red"));
  expect(answerButton().hasAttribute("disabled")).toBe(true);
});
