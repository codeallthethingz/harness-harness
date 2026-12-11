import { useState } from "react";
import { invoke } from "./transport";
import { type Asked } from "./util";
import { Markdown } from "./markdown";

// An agent's unanswered question at the end of its log: a button per choice and, for a single choice, a field for
// another answer. Answering presses the keys in its terminal (`answer_question`); a lone single choice answers on click.
export function AskCard({ asked, pane }: { asked: Asked; pane: string | null | undefined }) {
  const questions = asked.questions;
  const [picks, setPicks] = useState<number[][]>(() => questions.map(() => []));
  const [other, setOther] = useState<string[]>(() => questions.map(() => ""));
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const sendAnswers = (chosen: number[][], typed: string[]) => {
    if (!pane) return;
    setSending(true);
    setError(null);
    // Stays disabled once answered, until the card goes with the next poll: a second answer could land on a later prompt.
    invoke("answer_question", { pane, answers: buildAnswers(questions, chosen, typed, asked.screen) }).catch((e) => {
      setError(String(e));
      setSending(false);
    });
  };
  const lone = questions.length === 1 && !questions[0].multiSelect;
  const pick = (i: number, n: number) => {
    const nextPicks = replaceAt(picks, i, pickChoice(picks[i], n, questions[i].multiSelect));
    const nextOther = questions[i].multiSelect ? other : replaceAt(other, i, "");
    setPicks(nextPicks);
    setOther(nextOther);
    if (lone) sendAnswers(nextPicks, nextOther);
  };
  const typeOther = (i: number, text: string) => {
    setOther(replaceAt(other, i, text));
    setPicks(replaceAt(picks, i, []));
  };
  const ready = isAllAnswered(questions, picks, other);
  const locked = sending || !pane;
  return (
    <div className="log-message ask">
      {questions.map((q, i) => (
        <AskFieldset
          key={i}
          question={q}
          picked={picks[i]}
          other={other[i]}
          disabled={locked}
          screen={asked.screen}
          onPick={(n) => pick(i, n)}
          onOther={(text) => typeOther(i, text)}
          onEnter={() => ready && sendAnswers(picks, other)}
        />
      ))}
      <AskAnswerButton lone={lone} typed={other[0]} ready={ready} sending={sending} locked={locked} onClick={() => sendAnswers(picks, other)} />
      {!pane && <p className="muted">This agent has no terminal of its own, so the question cannot be answered here.</p>}
      {error && <p className="error" role="alert">{error}</p>}
    </div>
  );
}

type AskQuestion = Asked["questions"][number];

// What `answer_question` presses for each question. An answer typed in the field is the choice after the listed ones,
// Claude Code's "Type something." line.
function buildAnswers(questions: AskQuestion[], picks: number[][], other: string[], screen: boolean | undefined) {
  return questions.map((q, i) => (!q.multiSelect && other[i].trim() ? { picks: [q.options.length + 1], text: other[i] } : { picks: picks[i], multi: q.multiSelect, screen }));
}

// `xs` with item `i` replaced by `x`.
function replaceAt<T>(xs: T[], i: number, x: T) {
  return xs.map((y, j) => (j === i ? x : y));
}

// Whether every question has a choice or, for a single choice, an answer typed in the field.
function isAllAnswered(questions: AskQuestion[], picks: number[][], other: string[]) {
  return questions.every((q, i) => picks[i].length > 0 || (!q.multiSelect && other[i].trim()));
}

// The card's Answer button. A lone single choice answers on click, so it has the button only for an answer typed in
// the field (`typed`, the first question's).
function AskAnswerButton({ lone, typed, ready, sending, locked, onClick }: {
  lone: boolean;
  typed: string;
  ready: boolean;
  sending: boolean;
  locked: boolean;
  onClick: () => void;
}) {
  if (lone && !typed.trim()) return null;
  return (
    <button className="close" disabled={(!lone && !ready) || locked} onClick={onClick}>
      {sending ? "Answering…" : "Answer"}
    </button>
  );
}

// A question's choices after choice `n` is clicked: toggled in a multiple choice question, the only one in a single one.
function pickChoice(picked: number[], n: number, multi: boolean) {
  if (!multi) return [n];
  return picked.includes(n) ? picked.filter((c) => c !== n) : [...picked, n];
}

// One question of an AskCard: its choices and, for a single choice not shown on screen, the field for another answer.
function AskFieldset({ question, picked, other, disabled, screen, onPick, onOther, onEnter }: {
  question: AskQuestion;
  picked: number[];
  other: string;
  disabled: boolean;
  screen: boolean | undefined;
  onPick: (n: number) => void;
  onOther: (text: string) => void;
  onEnter: () => void;
}) {
  return (
    <fieldset disabled={disabled}>
      <legend className="log-from">{question.header || "Question"}</legend>
      <Markdown text={question.question} />
      <div className="ask-choices">
        {question.options.map((c, n) => (
          <AskChoice key={n} choice={c} multi={question.multiSelect} pressed={picked.includes(n + 1)} onClick={() => onPick(n + 1)} />
        ))}
      </div>
      {!question.multiSelect && !screen && (
        <input
          aria-label={`Other answer to: ${question.question}`}
          placeholder="Other"
          value={other}
          onChange={(e) => onOther(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) onEnter();
          }}
        />
      )}
    </fieldset>
  );
}

// A choice's button: a box to tick in a multiple choice question, its description after the label and as its tooltip.
function AskChoice({ choice, multi, pressed, onClick }: { choice: AskQuestion["options"][number]; multi: boolean; pressed: boolean; onClick: () => void }) {
  return (
    <button className="close" aria-pressed={pressed} title={choice.description || undefined} onClick={onClick}>
      {multi && (pressed ? "☑ " : "☐ ")}
      {choice.label}
      {choice.description && <span className="muted"> — {choice.description}</span>}
    </button>
  );
}
