import assert from "node:assert/strict";
import { test } from "node:test";
import { askQuestions, emptyPick, questionAnswer, questionAnswers, togglePick, typeOther } from "../src/questions";

const input = {
  questions: [
    { question: "Which database?", header: "DB", multiSelect: false, options: [{ label: "Postgres", description: "relational" }, { label: "SQLite", description: "embedded" }] },
    { question: "Which features?", header: "Features", multiSelect: true, options: [{ label: "Auth", description: "" }, { label: "Logs", description: "" }] },
    { nope: true },
  ],
};

test("reads the questions of an AskUserQuestion input", () => {
  const qs = askQuestions(input);
  assert.equal(qs.length, 2);
  assert.equal(qs[0].header, "DB");
  assert.deepEqual(qs[0].options.map((o) => o.label), ["Postgres", "SQLite"]);
  assert.equal(qs[1].multiSelect, true);
  assert.deepEqual(askQuestions(null), []);
  assert.deepEqual(askQuestions({ questions: "x" }), []);
});

test("single choice: one label, Other replaces it", () => {
  const [q] = askQuestions(input);
  let p = togglePick(q, emptyPick(), "Postgres");
  assert.equal(questionAnswer(q, p), "Postgres");
  p = togglePick(q, p, "SQLite");
  assert.equal(questionAnswer(q, p), "SQLite");
  p = typeOther(q, p, "MySQL");
  assert.deepEqual(p.labels, []);
  assert.equal(questionAnswer(q, p), "MySQL");
  p = togglePick(q, p, "Postgres");
  assert.equal(p.other, "");
  assert.equal(questionAnswer(q, togglePick(q, p, "Postgres")), "");
});

test("multi-select joins labels in offered order, plus Other", () => {
  const q = askQuestions(input)[1];
  let p = togglePick(q, emptyPick(), "Logs");
  p = togglePick(q, p, "Auth");
  assert.equal(questionAnswer(q, p), "Auth, Logs");
  p = typeOther(q, p, " Metrics ");
  assert.equal(questionAnswer(q, p), "Auth, Logs, Metrics");
  p = togglePick(q, p, "Auth");
  assert.equal(questionAnswer(q, p), "Logs, Metrics");
});

test("answers are keyed by question text and need every question", () => {
  const qs = askQuestions(input);
  const picks = [togglePick(qs[0], emptyPick(), "SQLite"), emptyPick()];
  assert.equal(questionAnswers(qs, picks), null);
  picks[1] = togglePick(qs[1], picks[1], "Auth");
  assert.deepEqual(questionAnswers(qs, picks), { "Which database?": "SQLite", "Which features?": "Auth" });
  assert.equal(questionAnswers([], []), null);
});
